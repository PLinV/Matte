//! `dev.mattetv.appd.v1` (decision 0039): one thread per connection, root
//! peers only (the shell, the App Store, `matte-appctl`).

use crate::keys::Keys;
use crate::runner::{self, Runner};
use crate::worker::Worker;
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use matte_api::appd::*;
use matte_api::rpc::{self, Fault, Request};
use matte_api::{idl, service, Connection, Empty};
use matte_app_manifest::Api;
use matte_appstore::store::{Installed, Store};

pub struct Appd {
    pub store: Mutex<Store>,
    pub keys: Mutex<Keys>,
    /// Sign-ins for private repositories and registries (issue #103).
    pub credentials: Mutex<crate::credentials::Credentials>,
    pub runner: Arc<Runner>,
    pub worker: Worker,
    /// Peers allowed: root, and appd's own uid (tests run unprivileged).
    pub allowed_uid: u32,
    /// Connections waiting on `Exits`.
    pub exit_watchers: Mutex<Vec<Connection>>,
    /// Connections waiting on `Changes`.
    pub change_watchers: Mutex<Vec<Connection>>,
    /// Ids of system apps (decision 0037: listed, not containerized).
    pub system_apps: Vec<(String, String, String)>,
    /// Where services listen for `dev.mattetv.service.v1`.
    pub service_dir: std::path::PathBuf,
    pub as_root: bool,
    /// Every install, queued and run here (decision 0060).
    pub jobs: crate::jobs::Jobs,
    /// The `apps` sockets of sandboxed apps running, by id: shut down when
    /// the app exits.
    pub app_listeners: Mutex<std::collections::HashMap<String, OwnedFd>>,
    /// Registries reached over plain HTTP (`--insecure`, tests).
    pub insecure: Vec<String>,
}

fn fault(name: &str, key: &str, value: &str) -> Fault {
    Fault::new(name, serde_json::json!({ key: value }))
}

pub fn store_fault(e: matte_appstore::Error) -> Fault {
    use matte_appstore::Error as E;
    match e {
        E::Trust(t) => fault(ERROR_NOT_VERIFIED, "reason", &t.to_string()),
        E::Arch(_) | E::Oci(matte_oci::Error::OtherBox(_)) => {
            fault(ERROR_NOT_FOR_THIS_BOX, "reason", &e.to_string())
        }
        e => fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()),
    }
}

impl Appd {
    /// The keys `installer` registered for the app `reference` turns out
    /// to be.
    pub fn keys_for_install(
        &self,
        installer: &str,
        reference: &str,
    ) -> impl Fn(&str) -> Result<Vec<matte_app_trust::PublicKey>, matte_app_trust::Error> + '_ {
        let reference = reference.to_string();
        let installer = installer.to_string();
        move |id: &str| {
            let keys = self
                .keys
                .lock()
                .map_err(|_| matte_app_trust::Error::NoKey(id.into()))?;
            let repo = self.repository_of(&keys, &installer, id, &reference);
            keys.usable(&installer, repo.as_deref(), id)
        }
    }

    fn repository_of(&self, keys: &Keys, installer: &str, id: &str, reference: &str) -> Option<String> {
        if reference.starts_with("oci:") {
            keys.any_listing(installer, id)
        } else {
            keys.repository_for(installer, id, reference)
        }
    }

    pub fn app_info(&self, store: &Store, id: &str) -> Option<App> {
        let rec = store.db.apps.get(id)?;
        let dir = store.app_dir(id).join("versions").join(&rec.current);
        let m = std::fs::read(dir.join(matte_appstore::store::MANIFEST))
            .ok()
            .and_then(|b| matte_app_manifest::parse(&b).ok())?;
        let mut versions: Vec<String> = rec.versions.keys().cloned().collect();
        versions.sort_by_key(|v| std::cmp::Reverse(matte_app_manifest::parse_version(v)));
        let frozen = self.runner.is_running(id);
        Some(App {
            id: id.to_string(),
            version: rec.current.clone(),
            name: m.name.clone(),
            class: Class::Sandboxed,
            permissions: m
                .permissions
                .iter()
                .filter(|p| !p.implicit())
                .map(|p| p.name().to_string())
                .collect(),
            source: Some(rec.source.clone()),
            versions,
            current: Some(rec.current.clone()),
            running: frozen.is_some(),
            frozen: frozen.unwrap_or(false),
        })
    }

    fn list(&self) -> Result<ListReply, Fault> {
        let store = self.store.lock().map_err(|_| Fault::permission_denied())?;
        let mut apps: Vec<App> = self
            .system_apps
            .iter()
            .map(|(id, name, version)| App {
                id: id.clone(),
                version: version.clone(),
                name: name.clone(),
                class: Class::System,
                permissions: vec![],
                source: None,
                versions: vec![version.clone()],
                current: Some(version.clone()),
                running: false,
                frozen: false,
            })
            .collect();
        for id in store.db.apps.keys() {
            if let Some(a) = self.app_info(&store, id) {
                apps.push(a);
            }
        }
        Ok(ListReply { apps })
    }

    /// The artifact `reference` points to, signed in to its registry when
    /// a sign-in was given for it.
    pub fn open_source(&self, reference: &str) -> Result<Box<dyn matte_oci::Source>, Fault> {
        let login = self
            .credentials
            .lock()
            .map_err(|_| Fault::permission_denied())?
            .login_for(reference);
        matte_oci::open_with(reference, &self.insecure, login.as_ref())
            .map_err(|e| fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()))
    }

    pub fn inspect(&self, installer: &str, reference: &str) -> Result<InspectReply, Fault> {
        let mut src = self.open_source(reference)?;
        let keys = self.keys_for_install(installer, reference);
        let h = matte_appstore::head::fetch(src.as_mut(), &keys).map_err(store_fault)?;
        matte_appstore::head::check_arch(&h.manifest).map_err(store_fault)?;
        Ok(InspectReply {
            app: Inspected {
                manifest: h.manifest.to_json(),
                digest: h.oci_manifest.digest,
                payload_size: h.payload.size as i64,
                key_id: h.verified.key_id,
            },
        })
    }

    /// The admin interface's Install (matte-appctl): queued for the system
    /// like any other, followed here to its end.
    fn install(
        &self,
        c: &mut Connection,
        req: &Request,
        reference: &str,
    ) -> Result<InstallReply, Fault> {
        let job = self.jobs.add(crate::jobs::SYSTEM, reference);
        let more = req.more;
        let end = self
            .jobs
            .follow(job, |j| {
                if more && j.total > 0 {
                    let _ = rpc::reply(
                        c,
                        &InstallReply {
                            app: None,
                            downloaded: Some(j.downloaded),
                            total: Some(j.total),
                        },
                        true,
                        &[],
                    );
                }
            })
            .ok_or_else(|| fault(ERROR_INSTALL_FAILED, "reason", "the job is gone"))?;
        let (end, name) = end;
        if end.state != matte_api::apps::State::Done {
            let name = name.as_deref().unwrap_or(ERROR_INSTALL_FAILED);
            return Err(fault(name, "reason", &end.error.unwrap_or_default()));
        }
        let store = self.store.lock().map_err(|_| Fault::permission_denied())?;
        Ok(InstallReply {
            app: end.id.and_then(|id| self.app_info(&store, &id)),
            downloaded: None,
            total: None,
        })
    }

    /// Run the queue, one job after the other (its own thread).
    pub fn run_jobs(self: Arc<Self>) {
        loop {
            let j = self.jobs.next_queued();
            let n = j.job;
            match self.run_job(&j) {
                Ok(version) => {
                    log::info!("job {n}: done");
                    self.jobs.update(n, |x| {
                        x.state = matte_api::apps::State::Done;
                        x.version = Some(version);
                        x.downloaded = x.total;
                    });
                }
                Err(f) => {
                    let reason = f
                        .parameters
                        .get("reason")
                        .and_then(|r| r.as_str())
                        .unwrap_or(&f.error)
                        .to_string();
                    log::warn!("job {n}: {reason}");
                    self.jobs.fail(n, &f.error, reason);
                }
            }
        }
    }

    /// One install: the manifest first (Home shows the app from then on),
    /// then the payload. The version installed, or why not.
    fn run_job(&self, j: &matte_api::appd::Job) -> Result<String, Fault> {
        use matte_api::apps::State;
        let (n, installer) = (j.job, j.installer.as_str());
        self.jobs.update(n, |x| x.state = State::Downloading);
        let broken = || fault(ERROR_INSTALL_FAILED, "reason", "appd is broken");
        let mut src = self.open_source(&j.reference)?;
        let keys = self.keys_for_install(installer, &j.reference);
        let head = matte_appstore::head::fetch(src.as_mut(), &keys).map_err(store_fault)?;
        let m = &head.manifest;
        let banner = head.banner.as_ref().and_then(|b| {
            let bytes = src
                .blob(&b.digest, b.size, matte_app_manifest::MAX_PICTURE_BYTES)
                .ok()
                .filter(|b| matte_app_manifest::check_banner(b).is_ok())?;
            let p = self.jobs.banner_path(n);
            std::fs::create_dir_all(p.parent()?).ok()?;
            std::fs::write(&p, bytes).ok()?;
            Some(p.to_string_lossy().into_owned())
        });
        self.jobs.update(n, |x| {
            x.id = Some(m.id.clone());
            x.name = Some(m.name.clone());
            x.version = Some(m.version.clone());
            x.color = m.color.clone();
            x.mono = m.mono.clone();
            x.banner = banner;
            x.launcher = Some(m.has_launcher());
            x.total = head.payload.size as i64;
        });
        // A few news a second at most.
        let mut last: Option<std::time::Instant> = None;
        let mut progress = |done: u64, total: u64| {
            let end = done >= total;
            if !end && last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)) {
                return;
            }
            last = Some(std::time::Instant::now());
            self.jobs.update(n, |x| {
                x.downloaded = done as i64;
                x.total = total as i64;
                if end {
                    x.state = State::Installing;
                }
            });
        };
        // One install at a time: the store's lock is held throughout.
        let mut store = self.store.lock().map_err(|_| broken())?;
        let r = store
            .install(installer, src.as_mut(), &keys, &self.worker, &mut progress)
            .map_err(|e| match e {
                matte_appstore::Error::Owner(..) => {
                    fault(ERROR_INSTALL_FAILED, "reason", "another app store installed it")
                }
                e => store_fault(e),
            })?;
        let id = match &r {
            Installed::New { id, .. }
            | Installed::Updated { id, .. }
            | Installed::Unchanged { id, .. } => id.clone(),
        };
        let repo = {
            let k = self.keys.lock().map_err(|_| broken())?;
            self.repository_of(&k, installer, &id, &j.reference)
        };
        if let Some(repo) = repo {
            store
                .set_repository(&id, &repo)
                .map_err(|e| fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()))?;
        }
        log::info!("{r:?} for {installer}");
        let version = store
            .db
            .apps
            .get(&id)
            .map(|a| a.current.clone())
            .unwrap_or_default();
        drop(store);
        if !matches!(r, Installed::Unchanged { .. }) {
            self.notify_change(&id);
        }
        Ok(version)
    }

    /// Uninstall a sandboxed app with its data, stopping it first if it
    /// runs.
    pub fn uninstall(&self, id: &str) -> Result<(), Fault> {
        if self.runner.is_running(id).is_some() {
            let _ = self.runner.stop(id);
            let until = std::time::Instant::now() + runner::STOP_TIMEOUT * 2;
            while self.runner.is_running(id).is_some() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if self.runner.is_running(id).is_some() {
                return Err(fault(ERROR_RUNNING, "id", id));
            }
        }
        let mut store = self.store.lock().map_err(|_| Fault::permission_denied())?;
        store.remove(id).map_err(|e| match e {
            matte_appstore::Error::State(_) => fault(ERROR_NO_SUCH_APP, "id", id),
            e => fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()),
        })?;
        drop(store);
        log::info!("{id} uninstalled");
        self.notify_change(id);
        Ok(())
    }

    /// Hand a listening socket to the service of its API.
    fn attach(
        &self,
        id: &str,
        uid: u32,
        api: Api,
        fd: &OwnedFd,
        media: service::Media,
    ) -> Result<(), String> {
        let path = self
            .service_dir
            .join(format!("{}.varlink", service_of(api)));
        let mut c = Connection::connect(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        rpc::call::<_, Empty>(
            &mut c,
            service::ATTACH,
            &service::Attach {
                app: id.into(),
                uid: uid as i64,
                api: api.name().into(),
                media,
            },
            &[fd.as_fd()],
        )
        .map(|_| ())
        .map_err(|e| e.to_string())
    }

    fn launch(self: &Arc<Self>, id: &str) -> Result<(LaunchReply, Vec<OwnedFd>), Fault> {
        let launchable = {
            let mut store = self.store.lock().map_err(|_| Fault::permission_denied())?;
            let rec = store.db.apps.get(id);
            let repo = rec.and_then(|a| a.repository.clone());
            let installer = rec.map(|a| a.installer().to_string()).unwrap_or_default();
            let keys = self.keys.lock().map_err(|_| Fault::permission_denied())?;
            store
                .prepare_launch(id, &|i| keys.usable(&installer, repo.as_deref(), i))
                .map_err(|e| match e {
                    matte_appstore::Error::State(_) => fault(ERROR_NO_SUCH_APP, "id", id),
                    e => fault(ERROR_NOT_VERIFIED, "reason", &e.to_string()),
                })?
        };
        let media = match launchable.manifest.media_access() {
            matte_app_manifest::Access::None => service::Media::None,
            matte_app_manifest::Access::Read => service::Media::Read,
            matte_app_manifest::Access::ReadWrite => service::Media::Readwrite,
        };
        let oom_before = runner::oom_kills();
        let (launched, mut child) = self
            .runner
            .launch(&launchable, self.as_root)
            .map_err(|e| fault(ERROR_UNSUPPORTED, "reason", &e))?;
        // The caller (the shell) serves ui and lifecycle; others go to
        // their services.
        let mut mine = Vec::new();
        let mut apis = Vec::new();
        for (api, fd) in launched.sockets {
            match api {
                a if a.shells() => {
                    apis.push(api.name().to_string());
                    mine.push(fd);
                }
                Api::Apps => self.serve_apps(id, launchable.uid, fd),
                other => {
                    if let Err(e) = self.attach(id, launchable.uid, other, &fd, media) {
                        log::error!("{id}: {} service: {e}", other.name());
                        let _ = self.runner.stop(id);
                    }
                }
            }
        }
        // The waiter: cleanup, rollback of an update that never said
        // Ready, news for Exits.
        let me = self.clone();
        let wid = id.to_string();
        std::thread::spawn(move || {
            let status = child.wait();
            let unproven = me.runner.still_unproven(&wid);
            me.runner.cleanup(&wid);
            let exit = match status {
                Ok(s) => runner::exit_of(&wid, s, oom_before),
                Err(_) => runner::Exit {
                    id: wid.clone(),
                    code: None,
                    signal: None,
                    oom: false,
                },
            };
            log::info!("{wid} exited: {exit:?}");
            me.detach_services(&wid);
            me.stop_serving_apps(&wid);
            if unproven {
                me.roll_back(&wid, "it stopped before it was ready");
            }
            me.notify_exit(&exit);
        });
        if launchable.unproven {
            let me = self.clone();
            let wid = id.to_string();
            std::thread::spawn(move || {
                std::thread::sleep(runner::READY_TIMEOUT);
                if me.runner.still_unproven(&wid) {
                    log::warn!(
                        "{wid}: no Ready within {:?}, stopping it",
                        runner::READY_TIMEOUT
                    );
                    // The waiter rolls back when it exits.
                    let _ = me.runner.stop(&wid);
                }
            });
        }
        Ok((
            LaunchReply {
                pid: launched.pid as i64,
                apis,
            },
            mine,
        ))
    }

    fn roll_back(&self, id: &str, why: &str) {
        let done = match self.store.lock() {
            Ok(mut store) => match store.rollback(id) {
                Ok(v) => {
                    log::warn!("{id}: rolled back to {v}: {why}");
                    true
                }
                Err(e) => {
                    log::error!("{id}: can't roll back: {e}");
                    false
                }
            },
            Err(_) => false,
        };
        if done {
            self.notify_change(id);
        }
    }

    /// An app was installed, updated, rolled back or uninstalled.
    pub fn notify_change(&self, id: &str) {
        let reply = Id { id: id.into() };
        if let Ok(mut w) = self.change_watchers.lock() {
            w.retain_mut(|c| rpc::reply(c, &reply, true, &[]).is_ok());
        }
    }

    fn detach_services(&self, id: &str) {
        let path = self
            .service_dir
            .join(format!("{}.varlink", service_of(Api::Storage)));
        if let Ok(mut c) = Connection::connect(&path) {
            let _ = rpc::call::<_, Empty>(
                &mut c,
                service::DETACH,
                &service::Detach { app: id.into() },
                &[],
            );
        }
    }

    fn notify_exit(&self, e: &runner::Exit) {
        let reply = ExitReply {
            id: e.id.clone(),
            code: e.code,
            signal: e.signal,
            oom: e.oom,
        };
        if let Ok(mut w) = self.exit_watchers.lock() {
            w.retain_mut(|c| rpc::reply(c, &reply, true, &[]).is_ok());
        }
    }

    fn ready(&self, id: &str) -> Result<(), Fault> {
        if self.runner.mark_proven(id) {
            let mut store = self.store.lock().map_err(|_| Fault::permission_denied())?;
            store
                .mark_ready(id)
                .map_err(|e| fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()))?;
        }
        Ok(())
    }
}

/// Which service serves an API other than the shell's.
pub fn service_of(api: Api) -> &'static str {
    match api {
        Api::Storage => "storaged",
        _ => "shell",
    }
}

fn id_param(req: &Request) -> Result<String, Fault> {
    let p: Id = req.params()?;
    if !matte_app_manifest::valid_id(&p.id) {
        return Err(fault(ERROR_NO_SUCH_APP, "id", &p.id));
    }
    Ok(p.id)
}

/// Serve one connection until it closes.
pub fn serve(appd: Arc<Appd>, stream: UnixStream) {
    let mut c = Connection::new(stream);
    match c.peer() {
        Ok((uid, _)) if uid == 0 || uid == appd.allowed_uid => {}
        _ => {
            let _ = rpc::reply_error(&mut c, &Fault::permission_denied());
            return;
        }
    }
    loop {
        let req = match rpc::recv_request(&mut c) {
            Ok(r) => r,
            Err(matte_api::Error::Closed) => return,
            Err(e) => {
                log::warn!("appd client: {e}");
                return;
            }
        };
        if rpc::builtin(&mut c, &req, "appd", &[(INTERFACE, idl::APPD)]).unwrap_or(true) {
            continue;
        }
        if let Err(f) = call(&appd, &mut c, &req) {
            if rpc::reply_error(&mut c, &f).is_err() {
                return;
            }
        }
        if (req.method == EXITS || req.method == CHANGES || req.method == JOBS) && req.more {
            // Kept by the watchers; this thread is done with it.
            return;
        }
    }
}

/// Answer one request; a fault is the caller's to send.
fn call(appd: &Arc<Appd>, c: &mut Connection, req: &Request) -> Result<(), Fault> {
    match req.method.as_str() {
        LIST => rpc::reply(c, &appd.list()?, false, &[]),
        INSPECT => {
            let p: Reference = req.params()?;
            rpc::reply(c, &appd.inspect(crate::jobs::SYSTEM, &p.reference)?, false, &[])
        }
        INSTALL => {
            let p: Reference = req.params()?;
            let r = appd.install(c, req, &p.reference)?;
            rpc::reply(c, &r, false, &[])
        }
        UNINSTALL => {
            let id = id_param(req)?;
            appd.uninstall(&id)?;
            rpc::reply(c, &Empty {}, false, &[])
        }
        JOBS if req.more => {
            let s = c
                .stream()
                .try_clone()
                .map_err(|_| Fault::permission_denied())?;
            appd.jobs.watch(Connection::new(s), None);
            Ok(())
        }
        JOBS => rpc::reply(
            c,
            &JobsReply {
                jobs: appd.jobs.list(None),
            },
            false,
            &[],
        ),
        CLEAR_DATA | ROLLBACK => {
            let id = id_param(req)?;
            if appd.runner.is_running(&id).is_some() {
                return Err(fault(ERROR_RUNNING, "id", &id));
            }
            let mut store = appd.store.lock().map_err(|_| Fault::permission_denied())?;
            let err = |e: matte_appstore::Error| match e {
                matte_appstore::Error::State(_) if req.method == ROLLBACK => {
                    fault(ERROR_NOTHING_TO_ROLL_BACK, "id", &id)
                }
                matte_appstore::Error::State(_) => fault(ERROR_NO_SUCH_APP, "id", &id),
                e => fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()),
            };
            match req.method.as_str() {
                CLEAR_DATA => {
                    store.clear_data(&id).map_err(err)?;
                    rpc::reply(c, &Empty {}, false, &[])
                }
                _ => {
                    let v = store.rollback(&id).map_err(err)?;
                    drop(store);
                    appd.notify_change(&id);
                    rpc::reply(c, &VersionReply { version: v }, false, &[])
                }
            }
        }
        LAUNCH => {
            let id = id_param(req)?;
            let (reply, fds) = appd.launch(&id)?;
            let borrowed: Vec<_> = fds.iter().map(|f| f.as_fd()).collect();
            rpc::reply(c, &reply, false, &borrowed)
        }
        READY => {
            let id = id_param(req)?;
            appd.ready(&id)?;
            rpc::reply(c, &Empty {}, false, &[])
        }
        STOP | SUSPEND | RESUME => {
            let id = id_param(req)?;
            let r = match req.method.as_str() {
                STOP => appd.runner.stop(&id),
                SUSPEND => appd.runner.suspend(&id),
                _ => appd.runner.resume(&id),
            };
            r.map_err(|_| fault(ERROR_NOT_RUNNING, "id", &id))?;
            rpc::reply(c, &Empty {}, false, &[])
        }
        EXITS | CHANGES => {
            if !req.more {
                return Err(Fault::expected_more());
            }
            // The connection now belongs to the watchers.
            let s = c
                .stream()
                .try_clone()
                .map_err(|_| Fault::permission_denied())?;
            let watchers = if req.method == EXITS {
                &appd.exit_watchers
            } else {
                &appd.change_watchers
            };
            if let Ok(mut w) = watchers.lock() {
                w.push(Connection::new(s));
            }
            Ok(())
        }
        SET_REPOSITORY_KEYS => {
            let p: SetRepositoryKeys = req.params()?;
            let mut keys = appd.keys.lock().map_err(|_| Fault::permission_denied())?;
            keys.set(crate::jobs::SYSTEM, &p.repository, &p.text)
                .map_err(|e| fault(ERROR_NOT_VERIFIED, "reason", &e))?;
            rpc::reply(c, &Empty {}, false, &[])
        }
        SET_CREDENTIAL => {
            let p: SetCredential = req.params()?;
            let mut cr = appd
                .credentials
                .lock()
                .map_err(|_| Fault::permission_denied())?;
            cr.set(&p.host, &p.username, &p.secret)
                .map_err(|e| fault(ERROR_UNSUPPORTED, "reason", &e))?;
            log::info!("signed in to {} (as {:?})", p.host, p.username);
            rpc::reply(c, &Empty {}, false, &[])
        }
        REMOVE_CREDENTIAL => {
            let p: Host = req.params()?;
            let mut cr = appd
                .credentials
                .lock()
                .map_err(|_| Fault::permission_denied())?;
            cr.remove(&p.host)
                .map_err(|e| fault(ERROR_UNSUPPORTED, "reason", &e))?;
            log::info!("signed out of {}", p.host);
            rpc::reply(c, &Empty {}, false, &[])
        }
        CREDENTIALS => {
            let cr = appd
                .credentials
                .lock()
                .map_err(|_| Fault::permission_denied())?;
            let hosts = cr
                .list()
                .into_iter()
                .map(|(host, username)| Credential { host, username })
                .collect();
            rpc::reply(c, &CredentialsReply { hosts }, false, &[])
        }
        AUTHORIZATION => {
            let p: Url = req.params()?;
            let cr = appd
                .credentials
                .lock()
                .map_err(|_| Fault::permission_denied())?;
            let header = cr.authorization(&p.url);
            rpc::reply(c, &AuthorizationReply { header }, false, &[])
        }
        m => return Err(Fault::method_not_found(m)),
    }
    .map_err(|e| match e {
        matte_api::Error::Io(e) => fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()),
        e => fault(ERROR_INSTALL_FAILED, "reason", &e.to_string()),
    })
}
