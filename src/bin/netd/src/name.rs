//! The box's hostname, made from the name chosen in Settings (decision
//! 0064). init sets the one in services.toml at boot; netd sets the chosen
//! one before any link asks for a lease, then again whenever it changes:
//! every link holding a lease then renews it at once, so its DHCP server
//! (the router) learns the new name without waiting for the next renewal.

use matte_ipc::Wake;
use std::sync::OnceLock;

static WAKE: OnceLock<Wake> = OnceLock::new();

fn wake() {
    if let Some(w) = WAKE.get() {
        w.wake();
    }
}

fn set(name: &str) -> std::io::Result<()> {
    let r = unsafe { libc::sethostname(name.as_ptr().cast(), name.len()) };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Set the hostname to `want` if it isn't already; whether it changed.
fn apply(want: &str) -> bool {
    if crate::lease::hostname() == want {
        return false;
    }
    match set(want) {
        Ok(()) => {
            log::info!("hostname: {want}");
            true
        }
        Err(e) => {
            log::error!("hostname: can't set {want}: {e}");
            false
        }
    }
}

/// The chosen name's hostname, before the links are managed.
pub fn start() {
    apply(&matte_settings::Reader::new().get().hostname());
}

/// Follow the name, forever (in its own thread).
pub fn run() {
    let wake = WAKE.get_or_init(Wake::new);
    let mut settings = matte_settings::Reader::watched(self::wake);
    loop {
        if apply(&settings.get().hostname()) {
            crate::links::renamed();
        }
        wake.wait(None);
    }
}
