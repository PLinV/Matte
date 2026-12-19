//! Running sandboxed apps (decision 0037): the payload mounted, a socket
//! per API (decision 0039), crun started and waited for, freezing, and the
//! first-launch check of an update (decision 0038).

use std::collections::BTreeMap;
use std::os::fd::OwnedFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use matte_app_manifest::Api;
use matte_appstore::store::Launchable;
use matte_sandbox::crun::{self, Container};
use matte_sandbox::spec;

/// An update that doesn't say Ready within this is rolled back.
pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
/// After `crun kill TERM`, then KILL.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(1);
/// The image's fonts (`matte_app::fonts`), lent to every app.
const FONTS: &str = "/usr/share/matte/fonts";

pub struct Running {
    pub container: Container,
    pub frozen: bool,
    pub run_dir: PathBuf,
    pub unproven: bool,
}

/// How an app ended.
#[derive(Debug, Clone)]
pub struct Exit {
    pub id: String,
    pub code: Option<i64>,
    pub signal: Option<i64>,
    pub oom: bool,
}

pub struct Runner {
    pub crun: PathBuf,
    /// `/run/appd`
    pub run_root: PathBuf,
    pub log_dir: PathBuf,
    pub running: Mutex<BTreeMap<String, Running>>,
}

/// What a launch hands back: listening sockets per API.
pub struct Launched {
    pub pid: i32,
    pub sockets: Vec<(Api, OwnedFd)>,
}

impl Runner {
    pub fn run_dir(&self, id: &str) -> PathBuf {
        self.run_root.join("apps").join(id)
    }

    fn make_socket(dir: &Path, api: Api, uid: u32) -> std::io::Result<OwnedFd> {
        let path = dir.join(format!("{}.sock", api.name()));
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path)?;
        // Only the app's uid may connect (it is 1000 inside).
        std::os::unix::fs::chown(&path, Some(uid), Some(uid))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        Ok(l.into())
    }

    /// Mount, make sockets, write the spec, start crun. The caller gets
    /// the listening sockets and gives each to the service of its API.
    pub fn launch(
        &self,
        l: &Launchable,
        as_root: bool,
    ) -> Result<(Launched, std::process::Child), String> {
        if self
            .running
            .lock()
            .map_err(|_| "poisoned")?
            .contains_key(&l.id)
        {
            return Err(format!("{} is running", l.id));
        }
        let dir = self.run_dir(&l.id);
        let _ = crun::unmount(&dir.join("rootfs"));
        let _ = std::fs::remove_dir_all(&dir);
        let sockets_dir = dir.join("sockets");
        std::fs::create_dir_all(&sockets_dir).map_err(|e| e.to_string())?;
        let rootfs = dir.join("rootfs");
        if as_root {
            crun::mount_erofs(&l.image, &rootfs)
                .map_err(|e| format!("mounting the payload: {e}"))?;
        }
        let mut sockets = Vec::new();
        for api in l.manifest.apis() {
            let fd = Self::make_socket(&sockets_dir, api, l.uid).map_err(|e| e.to_string())?;
            sockets.push((api, fd));
        }
        let settings = matte_settings::Store::open();
        let spec = spec::generate(&spec::Input {
            manifest: &l.manifest,
            board: std::fs::read_to_string("/etc/matte/board").ok().as_deref(),
            uid: l.uid,
            root_uid: l.root_uid,
            rootfs: rootfs.clone(),
            data: l.data.clone(),
            cache: l.cache.clone(),
            sockets: sockets_dir,
            foreground: true,
            device_name: settings.get().device_name(),
            hostname: &settings.get().hostname(),
            fonts: Some(PathBuf::from(FONTS)).filter(|p| p.is_dir()),
        });
        let container = Container {
            crun: self.crun.clone(),
            id: l.id.clone(),
            bundle: dir.join("bundle"),
        };
        container.write_spec(&spec).map_err(|e| e.to_string())?;
        let _ = container.delete(); // a leftover of a crash
        std::fs::create_dir_all(&self.log_dir).map_err(|e| e.to_string())?;
        let log_path = self.log_dir.join(format!("app-{}.log", l.id));
        rotate_log(&log_path);
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| e.to_string())?;
        let child = container.run(log).map_err(|e| format!("crun: {e}"))?;
        let pid = child.id() as i32;
        self.running.lock().map_err(|_| "poisoned")?.insert(
            l.id.clone(),
            Running {
                container,
                frozen: false,
                run_dir: dir,
                unproven: l.unproven,
            },
        );
        Ok((Launched { pid, sockets }, child))
    }

    /// After the app's crun exited: unmount, delete, forget.
    pub fn cleanup(&self, id: &str) {
        let r = self.running.lock().ok().and_then(|mut m| m.remove(id));
        if let Some(r) = r {
            let _ = r.container.delete();
            let _ = crun::unmount(&r.run_dir.join("rootfs"));
            let _ = std::fs::remove_dir_all(&r.run_dir);
        }
    }

    fn with<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut Running) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut m = self.running.lock().map_err(|_| "poisoned")?;
        let r = m.get_mut(id).ok_or_else(|| format!("{id} isn't running"))?;
        f(r)
    }

    /// TERM, then KILL if still there after the timeout.
    pub fn stop(self: &Arc<Self>, id: &str) -> Result<(), String> {
        self.with(id, |r| {
            if r.frozen {
                let _ = r.container.resume();
                r.frozen = false;
            }
            r.container.kill("TERM").map_err(|e| e.to_string())
        })?;
        let me = self.clone();
        let id = id.to_string();
        std::thread::spawn(move || {
            std::thread::sleep(STOP_TIMEOUT);
            let _ = me.with(&id, |r| r.container.kill("KILL").map_err(|e| e.to_string()));
        });
        Ok(())
    }

    /// Freeze (cgroup freezer): the app's CPU weight down, its OOM score
    /// up, so a frozen app is the first the kernel kills.
    pub fn suspend(&self, id: &str) -> Result<(), String> {
        self.with(id, |r| {
            r.container.pause().map_err(|e| e.to_string())?;
            r.frozen = true;
            tune_cgroup(id, false);
            Ok(())
        })
    }

    pub fn resume(&self, id: &str) -> Result<(), String> {
        self.with(id, |r| {
            tune_cgroup(id, true);
            r.container.resume().map_err(|e| e.to_string())?;
            r.frozen = false;
            Ok(())
        })
    }

    pub fn is_running(&self, id: &str) -> Option<bool> {
        self.running.lock().ok()?.get(id).map(|r| r.frozen)
    }

    pub fn mark_proven(&self, id: &str) -> bool {
        self.with(id, |r| {
            let was = r.unproven;
            r.unproven = false;
            Ok(was)
        })
        .unwrap_or(false)
    }

    pub fn still_unproven(&self, id: &str) -> bool {
        self.with(id, |r| Ok(r.unproven)).unwrap_or(false)
    }
}

/// An app's log grows past this, then moves to `app-<id>.log.1` at its next
/// launch (one older generation kept, as init does for the services): the
/// log directory may be the data partition (development builds) or the
/// small /run tmpfs.
pub const LOG_MAX_BYTES: u64 = 1 << 20;

fn rotate_log(path: &Path) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() >= LOG_MAX_BYTES) {
        let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
}

/// cpu.weight and the processes' oom_score_adj (decision 0037).
fn tune_cgroup(id: &str, foreground: bool) {
    let cg = PathBuf::from("/sys/fs/cgroup").join(spec::cgroup_path(id).trim_start_matches('/'));
    let _ = std::fs::write(cg.join("cpu.weight"), if foreground { "100" } else { "20" });
    if let Ok(procs) = std::fs::read_to_string(cg.join("cgroup.procs")) {
        for pid in procs.lines() {
            let _ = std::fs::write(
                format!("/proc/{pid}/oom_score_adj"),
                spec::oom_score(foreground).to_string(),
            );
        }
    }
}

/// How a crun child ended. `crun run` deletes the app's cgroup as it
/// exits, so OOM kills are counted on the parent (`/matte/apps`, whose
/// memory.events counts its children's): a kill between launch and exit
/// with the app killed by SIGKILL is taken as the app's.
pub fn exit_of(id: &str, status: std::process::ExitStatus, oom_kills_before: u64) -> Exit {
    use std::os::unix::process::ExitStatusExt;
    let killed = status.signal() == Some(libc::SIGKILL) || status.code() == Some(137);
    Exit {
        id: id.to_string(),
        code: status.code().map(i64::from),
        signal: status.signal().map(i64::from),
        oom: killed && oom_kills() > oom_kills_before,
    }
}

pub fn oom_kills() -> u64 {
    let p = PathBuf::from("/sys/fs/cgroup/matte/apps/memory.events");
    std::fs::read_to_string(p)
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("oom_kill ")
                    .and_then(|n| n.trim().parse().ok())
            })
        })
        .unwrap_or(0)
}
