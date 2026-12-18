//! Connections to the services Settings shows and changes: netd, btd,
//! audiod, init, cecd, devd and bridged. Each gets a thread that reconnects on its own;
//! their news reaches the UI thread through `later`.

use crate::Update;
use matte_ipc::*;
use std::time::Duration;

pub fn start() {
    follow(
        "netd",
        NetRequest::Subscribe,
        |r: NetResponse| match r {
            NetResponse::Status(s) => Some(Update::Net(Some(s))),
            _ => None,
        },
        || Update::Net(None),
    );
    follow(
        "btd",
        BtRequest::Subscribe,
        |r: BtResponse| match r {
            BtResponse::Status(s) => Some(Update::Bt(Some(s))),
            _ => None,
        },
        || Update::Bt(None),
    );
    follow(
        "audiod",
        AudioRequest::Subscribe,
        |r: AudioResponse| match r {
            AudioResponse::Status(s) => Some(Update::Audio(Some(s))),
            _ => None,
        },
        || Update::Audio(None),
    );
    follow(
        "init",
        InitRequest::Subscribe,
        |r: InitResponse| match r {
            InitResponse::Services { services } => Some(Update::Services(Some(services))),
            _ => None,
        },
        || Update::Services(None),
    );
    follow(
        "cecd",
        CecRequest::Subscribe,
        |r: CecResponse| match r {
            CecResponse::Status(s) => Some(Update::Cec(Some(s))),
            _ => None,
        },
        || Update::Cec(None),
    );
    follow(
        "devd",
        DevRequest::Subscribe,
        |e: DevEvent| match e {
            DevEvent::Volumes { volumes } => Some(Update::Volumes(volumes)),
            DevEvent::Batteries { batteries } => Some(Update::Batteries(batteries)),
            _ => None,
        },
        || Update::DevLost,
    );
    follow(
        "bridged",
        BridgeRequest::Subscribe,
        |r: BridgeResponse| match r {
            BridgeResponse::Status(s) => Some(Update::Bridge(Some(s))),
            _ => None,
        },
        || Update::Bridge(None),
    );
    follow_updates();
    // The shell writes settings too (volume, audio output, the menus' mode).
    let path = matte_settings::data_dir().join("settings.toml");
    if let Err(e) =
        matte_watch::on_change(&path, || crate::later(|s| s.update(Update::SettingsFile)))
    {
        log::warn!("{}: can't watch ({e})", path.display());
    }
}

/// Follow a service that pushes its status: subscribe, forward every
/// message, and when the connection drops say so (`lost`) and reconnect.
fn follow<Req, Msg>(
    service: &'static str,
    subscribe: Req,
    forward: impl Fn(Msg) -> Option<Update> + Send + 'static,
    lost: impl Fn() -> Update + Send + 'static,
) where
    Req: serde::Serialize + Send + 'static,
    Msg: serde::de::DeserializeOwned,
{
    std::thread::Builder::new()
        .name(service.into())
        .spawn(move || {
            let mut connected = true;
            loop {
                if let Ok(mut c) = Connection::connect_wait(service, None) {
                    connected = true;
                    let mut got = false;
                    if c.send(&subscribe).is_ok() {
                        while let Ok(Some(msg)) = c.recv::<Msg>() {
                            got = true;
                            if let Some(u) = forward(msg) {
                                crate::later(move |s| s.update(u));
                            }
                        }
                    }
                    if !got {
                        log::warn!("{service}: subscription refused; trying again in a second");
                        std::thread::sleep(Duration::from_secs(1));
                    }
                }
                if connected {
                    connected = false;
                    let u = lost();
                    crate::later(move |s| s.update(u));
                }
            }
        })
        .expect("spawn");
}

/// Fire-and-forget request; the reply (or error) goes to `done`.
pub fn request<Req, Resp>(
    service: &'static str,
    req: Req,
    done: impl FnOnce(Result<Resp, String>) + Send + 'static,
) where
    Req: serde::Serialize + Send + 'static,
    Resp: serde::de::DeserializeOwned + Send + 'static,
{
    std::thread::spawn(move || {
        let r = (|| {
            let mut c = Connection::connect(service).map_err(|e| format!("{service}: {e}"))?;
            c.set_read_timeout(Some(Duration::from_secs(3)))
                .map_err(|e| e.to_string())?;
            c.call::<Req, Resp>(&req)
                .map_err(|e| format!("{service}: {e}"))
        })();
        done(r);
    });
}

/// matte-updated's status, through its Monitor (varlink, decision 0054).
fn follow_updates() {
    use matte_api::{rpc, update as api, Empty};
    std::thread::Builder::new()
        .name("updated".into())
        .spawn(|| loop {
            matte_watch::wait_for(api::SOCKET.as_ref(), None);
            if let Ok(mut c) = matte_api::Connection::connect(api::SOCKET.as_ref()) {
                if rpc::send_call(&mut c, api::MONITOR, &Empty {}, true, &[]).is_ok() {
                    while let Ok(r) = rpc::recv_reply::<api::StatusReply>(&mut c) {
                        let s = r.parameters.status;
                        crate::later(move |st| st.update(Update::Updater(Some(s))));
                    }
                }
            }
            crate::later(|st| st.update(Update::Updater(None)));
            std::thread::sleep(Duration::from_secs(2));
        })
        .expect("spawn");
}

/// A call to matte-updated, on its own thread; a failure is only logged
/// (the status it follows shows what happened).
pub fn update_call<P: serde::Serialize + Send + 'static>(method: &'static str, p: P) {
    use matte_api::rpc;
    std::thread::spawn(move || {
        let r = matte_api::Connection::connect(matte_api::update::SOCKET.as_ref())
            .map_err(|e| e.to_string())
            .and_then(|mut c| {
                rpc::call::<_, matte_api::Empty>(&mut c, method, &p, &[]).map_err(|e| e.to_string())
            });
        if let Err(e) = r {
            log::warn!("{method}: {e}");
        }
    });
}
