//! `dev.mattetv.apps.v1` (decision 0060): installing apps, for app stores.
//! appd serves it itself, on one socket per app that may use it: the
//! container's `apps` socket for a sandboxed app with `apps.install`, and
//! `<run>/system/<id>/apps.sock` for each system app. The socket says who
//! the caller is: that app is the installer of what it installs.

use crate::server::Appd;
use matte_api::apps::*;
use matte_api::rpc::{self, Fault, Request};
use matte_api::{idl, Connection, Empty};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::Arc;

fn fault(name: &str, key: &str, value: &str) -> Fault {
    Fault::new(name, serde_json::json!({ key: value }))
}

/// An appd fault, in this interface's names.
fn translate(f: Fault) -> Fault {
    use matte_api::appd as a;
    let reason = f
        .parameters
        .get("reason")
        .and_then(|r| r.as_str())
        .unwrap_or(&f.error)
        .to_string();
    match f.error.as_str() {
        a::ERROR_NOT_VERIFIED => fault(ERROR_NOT_VERIFIED, "reason", &reason),
        a::ERROR_NOT_FOR_THIS_BOX => fault(ERROR_NOT_FOR_THIS_BOX, "reason", &reason),
        a::ERROR_NO_SUCH_APP | a::ERROR_RUNNING | a::ERROR_INSTALL_FAILED | a::ERROR_UNSUPPORTED => {
            if let Some(id) = f.parameters.get("id").and_then(|v| v.as_str()) {
                if f.error == a::ERROR_NO_SUCH_APP {
                    return fault(ERROR_NO_SUCH_APP, "id", id);
                }
                return fault(ERROR_FAILED, "reason", &format!("{id} is running"));
            }
            fault(ERROR_FAILED, "reason", &reason)
        }
        _ => f,
    }
}

/// Only registries: a path on the box (`oci:`) is the admin interface's
/// (matte-appctl).
fn registry_reference(reference: &str) -> Result<(), Fault> {
    if reference.starts_with("oci:") || reference.contains("..") || reference.is_empty() {
        return Err(fault(
            ERROR_FAILED,
            "reason",
            "only an artifact of a registry can be installed",
        ));
    }
    Ok(())
}

fn pinned(reference: &str) -> Result<(), Fault> {
    registry_reference(reference)?;
    match reference.split_once("@sha256:") {
        Some((_, d)) if d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(()),
        _ => Err(fault(ERROR_NOT_PINNED, "reference", reference)),
    }
}

impl Appd {
    /// A sandboxed app's `apps` socket, as its launch made it: served until
    /// it exits. Only its uid may call.
    pub fn serve_apps(self: &Arc<Self>, id: &str, uid: u32, fd: OwnedFd) {
        let keep = match fd.try_clone() {
            Ok(k) => k,
            Err(e) => {
                log::error!("{id}: apps socket: {e}");
                return;
            }
        };
        if let Ok(mut l) = self.app_listeners.lock() {
            l.insert(id.to_string(), keep);
        }
        listen(self.clone(), id.to_string(), UnixListener::from(fd), Some(uid));
    }

    /// The app exited: its socket accepts no more.
    pub fn stop_serving_apps(&self, id: &str) {
        if let Some(fd) = self.app_listeners.lock().ok().and_then(|mut l| l.remove(id)) {
            // Wakes the accept with an error: its thread ends.
            unsafe { libc::shutdown(fd.as_raw_fd(), libc::SHUT_RDWR) };
        }
    }

    /// One socket per system app, for as long as appd runs.
    pub fn serve_system_apps(self: &Arc<Self>, run: &Path) {
        for (id, _, _) in &self.system_apps {
            let dir = run.join("system").join(id);
            let path = dir.join("apps.sock");
            let r = std::fs::create_dir_all(&dir).and_then(|_| {
                let _ = std::fs::remove_file(&path);
                let l = UnixListener::bind(&path)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
                Ok(l)
            });
            match r {
                Ok(l) => listen(self.clone(), id.clone(), l, None),
                Err(e) => log::error!("{}: {e}", path.display()),
            }
        }
    }

    fn list_for(&self, installer: &str) -> Result<ListReply, Fault> {
        let store = self.store.lock().map_err(|_| Fault::permission_denied())?;
        let apps = store
            .db
            .apps
            .iter()
            .filter_map(|(id, rec)| {
                let a = self.app_info(&store, id)?;
                Some(App {
                    id: id.clone(),
                    name: a.name,
                    version: a.version,
                    mine: rec.installer() == installer,
                })
            })
            .collect();
        Ok(ListReply { apps })
    }
}

/// Accept on `l` for `installer`. `uid`: the only peer allowed (a
/// sandboxed app's); `None`: root and appd's own uid (system apps).
fn listen(appd: Arc<Appd>, installer: String, l: UnixListener, uid: Option<u32>) {
    let name = format!("apps {installer}");
    let r = std::thread::Builder::new().name(name).spawn(move || {
        for s in l.incoming() {
            let Ok(s) = s else {
                return; // shut down: the app exited
            };
            let (appd, installer) = (appd.clone(), installer.clone());
            std::thread::spawn(move || serve(appd, &installer, uid, s));
        }
    });
    if let Err(e) = r {
        log::error!("apps socket: {e}");
    }
}

fn serve(appd: Arc<Appd>, installer: &str, uid: Option<u32>, stream: UnixStream) {
    let mut c = Connection::new(stream);
    let allowed = match (c.peer(), uid) {
        (Ok((p, _)), Some(u)) => p == u,
        (Ok((p, _)), None) => p == 0 || p == appd.allowed_uid,
        _ => false,
    };
    if !allowed {
        let _ = rpc::reply_error(&mut c, &Fault::permission_denied());
        return;
    }
    loop {
        let req = match rpc::recv_request(&mut c) {
            Ok(r) => r,
            Err(matte_api::Error::Closed) => return,
            Err(e) => {
                log::warn!("apps client {installer}: {e}");
                return;
            }
        };
        if rpc::builtin(&mut c, &req, "appd", &[(INTERFACE, idl::APPS)]).unwrap_or(true) {
            continue;
        }
        if req.method == JOBS && req.more {
            match c.stream().try_clone() {
                Ok(s) => appd.jobs.watch(Connection::new(s), Some(installer.to_string())),
                Err(_) => {
                    let _ = rpc::reply_error(&mut c, &Fault::permission_denied());
                }
            }
            return; // the watchers have it now
        }
        let r = handle(&appd, installer, &mut c, &req);
        if let Err(f) = r {
            if rpc::reply_error(&mut c, &f).is_err() {
                return;
            }
        }
    }
}

fn handle(appd: &Appd, installer: &str, c: &mut Connection, req: &Request) -> Result<(), Fault> {
    let io = |e: matte_api::Error| fault(ERROR_FAILED, "reason", &e.to_string());
    match req.method.as_str() {
        INSPECT => {
            let p: Reference = req.params()?;
            registry_reference(&p.reference)?;
            let r = appd.inspect(installer, &p.reference).map_err(translate)?;
            let reply = InspectReply {
                manifest: r.app.manifest,
                digest: r.app.digest,
                payload_size: r.app.payload_size,
            };
            rpc::reply(c, &reply, false, &[]).map_err(io)
        }
        INSTALL => {
            let p: Reference = req.params()?;
            pinned(&p.reference)?;
            let job = appd.jobs.add(installer, &p.reference);
            rpc::reply(c, &InstallReply { job }, false, &[]).map_err(io)
        }
        UNINSTALL => {
            let p: Id = req.params()?;
            if !matte_app_manifest::valid_id(&p.id) {
                return Err(fault(ERROR_NO_SUCH_APP, "id", &p.id));
            }
            let owner = {
                let store = appd.store.lock().map_err(|_| Fault::permission_denied())?;
                store.db.apps.get(&p.id).map(|r| r.installer().to_string())
            };
            match owner {
                None => return Err(fault(ERROR_NO_SUCH_APP, "id", &p.id)),
                Some(o) if o != installer => return Err(fault(ERROR_NOT_YOURS, "id", &p.id)),
                Some(_) => {}
            }
            appd.uninstall(&p.id).map_err(translate)?;
            rpc::reply(c, &Empty {}, false, &[]).map_err(io)
        }
        LIST => rpc::reply(c, &appd.list_for(installer)?, false, &[]).map_err(io),
        JOBS => {
            let jobs = appd
                .jobs
                .list(Some(installer))
                .iter()
                .map(crate::jobs::for_app)
                .collect();
            rpc::reply(c, &JobsReply { jobs }, false, &[]).map_err(io)
        }
        SET_REPOSITORY_KEYS => {
            let p: SetRepositoryKeys = req.params()?;
            let mut keys = appd.keys.lock().map_err(|_| Fault::permission_denied())?;
            keys.set(installer, &p.repository, &p.text)
                .map_err(|e| fault(ERROR_NOT_VERIFIED, "reason", &e))?;
            rpc::reply(c, &Empty {}, false, &[]).map_err(io)
        }
        m => Err(Fault::method_not_found(m)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::store_fault;

    #[test]
    fn installs_are_pinned_registry_artifacts() {
        let d = "a".repeat(64);
        assert!(pinned(&format!("ghcr.io/o/a@sha256:{d}")).is_ok());
        assert!(pinned("ghcr.io/o/a:latest").is_err());
        assert!(pinned("ghcr.io/o/a@sha256:00").is_err());
        assert!(pinned(&format!("oci:/data/x@sha256:{d}")).is_err());
        // A tag can be looked at, a path on the box can't.
        assert!(registry_reference("ghcr.io/o/a:latest").is_ok());
        assert!(registry_reference("oci:/data/x:1.0.0").is_err());
    }

    #[test]
    fn store_faults_keep_their_meaning() {
        let f = translate(store_fault(matte_appstore::Error::Trust(
            matte_app_trust::Error::NoKey("a".into()),
        )));
        assert_eq!(f.error, ERROR_NOT_VERIFIED);
    }
}
