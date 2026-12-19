//! The OCI runtime spec of an app (decision 0037): a pure function of the
//! manifest and what appd decided (uid, paths), golden-tested.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use matte_app_manifest::{Api, Manifest};

/// The user inside the container. Two uids are mapped: this one, the
/// app's, and root, which the runtime needs to set the container up and
/// which owns nothing outside.
pub const CONTAINER_UID: u32 = 1000;

/// What the spec is made from, besides the manifest.
#[derive(Debug, Clone)]
pub struct Input<'a> {
    pub manifest: &'a Manifest,
    /// The app's host uid (and gid): 1000 inside.
    pub uid: u32,
    /// Host board identifier for GPU apps, if available.
    pub board: Option<&'a str>,
    /// The host uid (and gid) of root inside: mapped so the runtime can set
    /// the container up, owning nothing, never with a capability.
    pub root_uid: u32,
    /// Where appd mounted the payload's erofs.
    pub rootfs: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    /// Host folder of this launch's API sockets, `<api>.sock` each.
    pub sockets: PathBuf,
    /// On screen: higher CPU weight, normal OOM score.
    pub foreground: bool,
    /// What the viewer named the box ("Living room TV", issue #183), as
    /// `MATTE_DEVICE_NAME`: what a cast receiver or a media server client
    /// shows.
    pub device_name: &'a str,
    /// The box's hostname, made from that name: the container's too.
    pub hostname: &'a str,
    /// The box's fonts folder, where it has one: what the design system's
    /// fonts lack (Japanese, Korean, Chinese...) is taken from it.
    pub fonts: Option<PathBuf>,
}

/// Where in the container (decision 0037).
pub const SOCKET_DIR: &str = "/run/matte";
/// The host's DNS servers: netd's folder, nothing else in it, mounted
/// read-only (same path inside) with the `network` permission. Every
/// payload's `/etc/resolv.conf` links to `resolv.conf` in it.
pub const DNS_DIR: &str = "/run/dns";
/// Host GPU userspace runtime (EGL, GLES, GBM, DRI, VA-API), mounted
/// read-only with exec when the app has the `gpu` permission.
pub const GPU_LIB_DIR: &str = "/run/matte/gpu/lib";
/// The box's fonts, read-only for every app, as `MATTE_FONT_DIR`: the
/// payload's own folders can't be mounted on (its erofs is read-only).
pub const FONT_DIR: &str = "/run/matte/fonts";
pub const RENDER_NODE: &str = "/dev/dri/renderD128";
pub const TMP_BYTES: u64 = 64 * 1024 * 1024;

pub fn cgroup_path(id: &str) -> String {
    format!("/matte/apps/{id}")
}

/// The OOM score: frozen apps are killed first.
pub fn oom_score(foreground: bool) -> i64 {
    if foreground {
        500
    } else {
        1000
    }
}

fn path(p: &Path) -> String {
    p.display().to_string()
}

fn bind(source: &Path, dest: &str, extra: &[&str]) -> Value {
    let mut options = vec!["rbind", "nosuid", "nodev", "noexec"];
    options.extend_from_slice(extra);
    json!({ "destination": dest, "type": "bind", "source": path(source), "options": options })
}

/// The spec: `config.json` of the bundle.
pub fn generate(i: &Input) -> Value {
    let m = i.manifest;
    let mut env: Vec<String> = vec![
        "PATH=/usr/local/bin:/usr/bin:/bin".into(),
        "HOME=/data".into(),
        format!("MATTE_APP_ID={}", m.id),
        format!("MATTE_APP_VERSION={}", m.version),
        format!("MATTE_API_DIR={SOCKET_DIR}"),
        format!("MATTE_DEVICE_NAME={}", i.device_name),
        "XDG_RUNTIME_DIR=/run".into(),
        "XDG_CACHE_HOME=/cache".into(),
        "TMPDIR=/tmp".into(),
    ];
    if i.fonts.is_some() {
        env.push(format!("MATTE_FONT_DIR={FONT_DIR}"));
    }
    if m.gpu() {
        if let Some(board) = i.board.map(str::trim).filter(|b| {
            !b.is_empty() && b.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c))
        }) {
            env.push(format!("MATTE_BOARD={board}"));
        }
        env.push(format!("LD_LIBRARY_PATH={GPU_LIB_DIR}"));
        env.push(format!("GBM_BACKENDS_PATH={GPU_LIB_DIR}/gbm"));
        env.push(format!("LIBGL_DRIVERS_PATH={GPU_LIB_DIR}/dri"));
        env.push(format!("LIBVA_DRIVERS_PATH={GPU_LIB_DIR}/dri"));
    }
    // The manifest's own, after: its names can't be ours (manifest rules).
    env.extend(m.env.iter().map(|(k, v)| format!("{k}={v}")));

    let mut mounts = vec![
        json!({ "destination": "/proc", "type": "proc", "source": "proc",
                "options": ["nosuid", "noexec", "nodev"] }),
        json!({ "destination": "/dev", "type": "tmpfs", "source": "tmpfs",
                "options": ["nosuid", "noexec", "strictatime", "mode=755", "size=64k"] }),
        json!({ "destination": "/tmp", "type": "tmpfs", "source": "tmpfs",
                "options": ["nosuid", "nodev", "noexec", "mode=1777",
                            format!("size={TMP_BYTES}")] }),
        json!({ "destination": "/run", "type": "tmpfs", "source": "tmpfs",
                "options": ["nosuid", "nodev", "noexec", "mode=755", "size=1m"] }),
        bind(&i.data, "/data", &["rw"]),
        bind(&i.cache, "/cache", &["rw"]),
    ];
    if m.network() {
        mounts.push(bind(Path::new(DNS_DIR), DNS_DIR, &["ro"]));
    }
    if let Some(fonts) = &i.fonts {
        mounts.push(bind(fonts, FONT_DIR, &["ro"]));
    }
    if m.gpu() {
        mounts.push(json!({
            "destination": GPU_LIB_DIR,
            "type": "bind",
            "source": "/usr/lib",
            "options": ["rbind", "nosuid", "nodev", "ro"]
        }));
        mounts.push(json!({
            "destination": "/sys",
            "type": "bind",
            "source": "/sys",
            "options": ["rbind", "nosuid", "noexec", "nodev", "ro"]
        }));
    }
    for api in m.apis() {
        let name = api.name();
        mounts.push(bind(
            &i.sockets.join(format!("{name}.sock")),
            &format!("{SOCKET_DIR}/{name}.sock"),
            &["rw"],
        ));
    }

    let device = |p: &str, minor: i64| {
        json!({ "path": p, "type": "c", "major": 1, "minor": minor,
                "fileMode": 0o666, "uid": 0, "gid": 0 })
    };
    let mut devices = vec![
        device("/dev/null", 3),
        device("/dev/zero", 5),
        device("/dev/random", 8),
        device("/dev/urandom", 9),
    ];
    let allow_dev = |minor: i64| json!({ "allow": true, "type": "c", "major": 1, "minor": minor, "access": "rwm" });
    let mut allowed_devices = vec![
        json!({ "allow": false, "access": "rwm" }),
        allow_dev(3),
        allow_dev(5),
        allow_dev(8),
        allow_dev(9),
    ];
    if m.gpu() {
        devices.push(json!({
            "path": RENDER_NODE, "type": "c", "major": 226, "minor": 128,
            "fileMode": 0o666, "uid": 0, "gid": 0
        }));
        allowed_devices.push(json!({
            "allow": true, "type": "c", "major": 226, "minor": 128, "access": "rwm"
        }));
    }

    let mem = u64::from(m.limits.memory_mib) * 1024 * 1024;
    let mut args = m.entrypoint.clone();
    if args.is_empty() {
        args.push("/".into());
    }

    json!({
        "ociVersion": "1.0.2",
        "process": {
            "terminal": false,
            "user": { "uid": CONTAINER_UID, "gid": CONTAINER_UID },
            "args": args,
            "env": env,
            "cwd": "/",
            "capabilities": {
                "bounding": [], "effective": [], "inheritable": [], "permitted": [], "ambient": []
            },
            "rlimits": [
                { "type": "RLIMIT_NOFILE", "hard": 4096u64, "soft": 1024u64 },
                { "type": "RLIMIT_CORE", "hard": 0u64, "soft": 0u64 },
                { "type": "RLIMIT_NPROC", "hard": u64::from(m.limits.pids), "soft": u64::from(m.limits.pids) },
            ],
            "noNewPrivileges": true,
            "oomScoreAdj": oom_score(i.foreground),
        },
        "root": { "path": path(&i.rootfs), "readonly": true },
        "hostname": i.hostname,
        "mounts": mounts,
        "linux": {
            "namespaces": [
                { "type": "pid" }, { "type": "ipc" }, { "type": "uts" },
                { "type": "mount" }, { "type": "user" }, { "type": "cgroup" },
            ],
            "uidMappings": [
                { "containerID": 0, "hostID": i.root_uid, "size": 1 },
                { "containerID": CONTAINER_UID, "hostID": i.uid, "size": 1 },
            ],
            "gidMappings": [
                { "containerID": 0, "hostID": i.root_uid, "size": 1 },
                { "containerID": CONTAINER_UID, "hostID": i.uid, "size": 1 },
            ],
            "cgroupsPath": cgroup_path(&m.id),
            "resources": {
                "devices": allowed_devices,
                "memory": { "limit": mem, "swap": mem },
                "pids": { "limit": m.limits.pids },
                "unified": {
                    "memory.swap.max": "0",
                    "memory.oom.group": "1",
                    "cpu.weight": if i.foreground { "100" } else { "20" },
                },
            },
            "devices": devices,
            "rootfsPropagation": "private",
            "maskedPaths": [
                "/proc/acpi", "/proc/asound", "/proc/interrupts", "/proc/kcore",
                "/proc/keys", "/proc/latency_stats", "/proc/sched_debug", "/proc/scsi",
                "/proc/timer_list", "/proc/timer_stats", "/proc/net", "/proc/sys/net",
                "/sys/class/net", "/sys/firmware", "/proc/config.gz", "/proc/kallsyms",
                "/proc/modules",
            ],
            "readonlyPaths": [
                "/proc/bus", "/proc/fs", "/proc/irq", "/proc/sys", "/proc/sysrq-trigger",
            ],
            "seccomp": crate::seccomp::profile(m.arch, m.network()),
        },
    })
}

/// The APIs whose sockets the spec mounts, for appd to create.
pub fn apis(m: &Manifest) -> Vec<Api> {
    m.apis()
}
