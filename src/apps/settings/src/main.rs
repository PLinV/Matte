//! Settings: a system app (decision 0022). Every setting of the box, by
//! what the viewer wants to do (decision 0019), and the apps installed.
//!
//! It talks to the services itself (netd, btd, audiod, init, cecd), writes
//! settings.toml itself (under its lock, as the shell does), and asks the
//! shell, through the system API, for what only the shell has: the display
//! (and trying a new mode on it), the input devices it reads, the apps,
//! and power. Text comes from the system keyboard.
//!
//! Split by area: `rows` (each category's rows and what OK does on them),
//! `choice` (the Choice screen: one setting's options), `net` (Wi-Fi and
//! Bluetooth), `vpn` (WireGuard), `diagnostics` (what the devices report),
//! `services` (the connections), `demo` (made-up data for headless screenshots).

#[macro_use]
extern crate matte_i18n;

mod app_page;
mod choice;
mod decoders;
mod demo;
mod diagnostics;
mod event;
mod nav;
mod net;
mod pages;
mod rows;
mod search;
mod services;
mod setup;
mod storage;
mod storage_page;
mod sync;
mod tailscale;
mod text;
mod vpn;

slint::include_modules!();

use choice::*;
use matte_app::{App, AppInfo, DisplayInfo, Event, Intent, SystemEvent, SystemRequest, TextRequest, Tone};
use matte_display::Mode;
use matte_ipc::*;
use matte_policy::DisplayPolicy;
use matte_settings::{
    FrameRateMatching, HdrMode, KeyboardLayout, MenuSharpness, PowerButton, SoftwareDecoding, Store,
    SubtitleBackground, SubtitleColour, SubtitleHdrBrightness, SubtitleSize, SurroundMode,
    ToneMapping,
};
use nav::*;
use pages::Page;
use net::*;
use rows::*;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// The Bluetooth scan's lease (btd stops it after two minutes) is renewed
/// this often while the pairing page is open.
const BT_SCAN_RENEW: Duration = Duration::from_secs(60);

/// WPA2/WPA3 Personal passwords: 8 to 63 characters.
pub const MIN_PASSPHRASE: u32 = 8;
pub const MAX_PASSPHRASE: u32 = 63;
/// Longest name a user can give a device.
pub const MAX_NAME: u32 = 40;

/// The output the shell drives, as the system API reports it.
#[derive(Debug, Clone)]
pub struct DisplayState {
    pub connector: String,
    pub tv_name: Option<String>,
    pub mode: Mode,
    pub ui_mode: Mode,
    /// What the policy picks on its own ("Auto").
    pub auto_mode: Mode,
    pub offered: Vec<Mode>,
    /// The TV's native resolution (the mode its EDID marks preferred).
    pub native: Option<(u32, u32)>,
    pub hdr_pq: bool,
    pub hdr_hlg: bool,
    /// VRR range the TV declares in its EDID, (min, max) Hz.
    pub tv_vrr: Option<(f64, f64)>,
    /// Whether the GPU driver can drive this output with VRR.
    pub vrr_capable: bool,
    pub edid: Option<matte_display::edid::Edid>,
    pub driver: String,
    pub max_bpc: Option<(u64, u64)>,
    pub hdr_metadata: bool,
    pub video_planes: bool,
    /// What draws the UI: "GPU · ..." or "CPU · why".
    pub ui_renderer: String,
    /// The size the menus are drawn at, before they are scaled to the mode's.
    pub ui_size: Option<(u32, u32)>,
}

impl DisplayState {
    fn from_info(d: DisplayInfo) -> Self {
        let m = |w: matte_app::WireMode| Mode::new(w.width, w.height, w.refresh);
        Self {
            connector: d.connector,
            tv_name: d.tv_name,
            mode: m(d.mode),
            ui_mode: m(d.ui_mode),
            auto_mode: m(d.auto_mode),
            offered: d.offered.into_iter().map(m).collect(),
            native: d.native,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            tv_vrr: d.tv_vrr,
            vrr_capable: d.vrr_capable,
            edid: d.edid.and_then(|raw| matte_display::edid::parse(&raw).ok()),
            driver: d.driver,
            max_bpc: d.max_bpc,
            hdr_metadata: d.hdr_metadata,
            video_planes: d.video_planes,
            ui_renderer: d.ui_renderer,
            ui_size: d.ui_size,
        }
    }

    /// VRR range usable right now: declared by the TV and supported by the driver.
    pub fn vrr(&self) -> Option<(f64, f64)> {
        self.tv_vrr.filter(|_| self.vrr_capable)
    }

    pub fn caps(&self) -> matte_display::caps::Caps<'_> {
        matte_display::caps::Caps {
            offered: &self.offered,
            ui_mode: self.ui_mode,
            hdr_pq: self.hdr_pq,
            hdr_hlg: self.hdr_hlg,
            hdr_metadata: self.hdr_metadata,
            driver: &self.driver,
            max_bpc: self.max_bpc,
            tv_vrr: self.tv_vrr,
            vrr_capable: self.vrr_capable,
        }
    }
}

/// A page of System > Developer (`Page::Diag`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagPage {
    /// The debug bridge (decision 0065): its switch and the computers.
    Bridge,
    /// The TV: who it is, the mode it runs, the sound it declares.
    Display,
    /// Every mode the TV offers (under Display).
    Resolutions,
    /// What the box sends and what the TV takes.
    Signal,
    Decoders,
    Audio,
    Bluetooth,
    Batteries,
    /// init's services, each restartable.
    Services,
}

/// What text asked from the system keyboard is for.
#[derive(Debug, Clone, PartialEq)]
enum TextFor {
    /// The password of Wi-Fi network `ssid`.
    WifiPassword { ssid: String },
    /// A name for audio device `id` (empty: its own name again), shown
    /// instead of `reported`, the one it gives itself.
    AudioName { id: String, reported: String },
    /// A field of the VPN being typed.
    Vpn(vpn::Field),
    /// The box's name, one of the viewer's.
    DeviceName,
    /// The time server (empty: Auto).
    TimeServer,
    /// A link's DNS servers (empty: Automatic).
    Dns(String),
    /// What to look for in every setting.
    Search,
}

/// Updates from the services, for the UI thread.
#[derive(Debug, Clone)]
pub enum Update {
    Net(Option<NetStatus>),
    Bt(Option<BtStatus>),
    Audio(Option<AudioStatus>),
    Services(Option<Vec<ServiceStatus>>),
    Cec(Option<CecStatus>),
    /// The debug bridge (decision 0065); `None`: bridged isn't running
    /// (it is only in development builds).
    Bridge(Option<BridgeStatus>),
    /// The drives plugged in.
    Volumes(Vec<Volume>),
    /// The batteries devd reads (decision 0036).
    Batteries(Vec<Battery>),
    /// The hardware decoders, once looked for.
    Decoders(Vec<decoders::Device>),
    /// devd stopped.
    DevLost,
    /// settings.toml changed (another process wrote it).
    SettingsFile,
    /// matte-updated's status; None: it isn't running.
    Updater(Option<matte_api::update::Status>),
}

pub struct Settings {
    app: App,
    ui: slint::Weak<SettingsWindow>,
    pub nav: Nav,
    store: Store,
    display_policy: Option<DisplayPolicy>,
    display: Option<Rc<DisplayState>>,
    net: Option<NetStatus>,
    audio: Option<AudioStatus>,
    /// The pages open over the category's own rows (`pages`), innermost
    /// last; the open ones are as many as `nav` says.
    pages: Vec<Page>,
    /// The time zones, read when first needed.
    zones: std::cell::OnceCell<Vec<matte_settings::zones::Zone>>,
    /// Network > VPN: its pages, and the one being added.
    vpn: vpn::VpnUi,
    init_services: Option<Vec<ServiceStatus>>,
    cec: Option<CecStatus>,
    /// The debug bridge, where there is one (decision 0065).
    bridge: Option<BridgeStatus>,
    /// System updates (decision 0054).
    updater: Option<matte_api::update::Status>,
    /// Remotes, keyboards and controllers the shell reads; `None` where
    /// keys come from a desktop window or a script instead.
    input_devices: Option<Vec<matte_input::InputDevice>>,
    batteries: Vec<Battery>,
    /// Storage: the drives last read from sysfs, whether a read is
    /// running (off the UI thread: a slow drive can't stall the UI), and
    /// whether another is wanted after it.
    storage: storage::Inventory,
    storage_scanning: bool,
    storage_again: bool,
    /// What each app takes (Storage), `None` until first measured, and
    /// whether a measure is running and another wanted after it.
    storage_sizes: Option<std::collections::HashMap<String, u64>>,
    storage_measuring: bool,
    storage_measure_again: bool,
    /// The hardware video decoders (Diagnostics); `None` until looked for.
    decoders: Option<Vec<decoders::Device>>,
    /// Every app, from the shell.
    apps: Vec<AppInfo>,
    /// What it takes on the disk, once measured (its id with it).
    app_usage: Option<(String, app_page::Usage)>,
    /// The open page's app as appd describes it (a sandboxed app).
    app_appd: Option<matte_api::appd::App>,
    /// Clear local storage or Uninstall was pressed once on this app's
    /// page (the row, the app): the next OK on it does it. Any other key
    /// disarms it.
    armed: Option<(RowId, String)>,
    /// Apps' icons, by file and size in physical pixels (`None`: being
    /// decoded, or it didn't load).
    app_icons: std::collections::HashMap<(String, (u32, u32)), Option<slint::Image>>,
    /// Setting shown on the Choice screen.
    choice: Option<ChoiceKind>,
    /// btd's view; `None` while btd isn't reachable.
    bt: Option<BtStatus>,
    /// When btd was last asked to scan (while the pairing page is open;
    /// renewed every minute, stopped when it closes).
    bt_scan: Option<Instant>,
    /// The ids of the rows on screen.
    rows: Vec<RowId>,
    /// "Linux 7.1.13" (System), read once.
    kernel: String,
    /// Text asked of the system keyboard: its id and what it is for.
    text: Option<(u32, TextFor)>,
    /// The setup step on screen, while setup is (decision 0045).
    setup: Option<setup::Step>,
    /// Setup decided Wi-Fi's switch already (off on Ethernet), or the
    /// viewer did: it isn't touched again.
    setup_wifi_decided: bool,
    /// The search bar's query and its results.
    search: search::Search,
    m_rows: Rc<VecModel<SettingRow>>,
    m_choice: Rc<VecModel<ChoiceRow>>,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
}

/// Run `f` on the app's state, then push it to the window.
fn with(f: impl FnOnce(&mut Settings)) {
    SETTINGS.with(|s| {
        if let Some(s) = s.borrow_mut().as_mut() {
            f(s);
            s.sync();
        }
    });
}

/// Run `f` on the app's state from any thread (on the UI thread, later).
pub fn later(f: impl FnOnce(&mut Settings) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with(f));
}

pub use matte_app::update_model;

pub fn icon(name: &str, ui: &SettingsWindow) -> SharedString {
    let i = ui.global::<Icons>();
    match name {
        "wifi" => i.get_wifi(),
        "monitor" => i.get_monitor(),
        "remote" => i.get_remote(),
        "accessibility" => i.get_accessibility(),
        "info" => i.get_info(),
        "globe" => i.get_globe(),
        "map-pin" => i.get_map_pin(),
        "activity" => i.get_activity(),
        "bluetooth" => i.get_bluetooth(),
        "gamepad" => i.get_gamepad(),
        "mouse" => i.get_mouse(),
        "battery" => i.get_battery(),
        "headphones" => i.get_headphones(),
        "keyboard" => i.get_keyboard(),
        "ethernet" => i.get_ethernet(),
        "volume" => i.get_volume(),
        "tv" => i.get_tv(),
        "alert" => i.get_alert(),
        "gear" => i.get_gear(),
        "folder" => i.get_folder(),
        "search" => i.get_search(),
        "grid" => i.get_grid(),
        "storage" => i.get_storage(),
        "lock" => i.get_lock(),
        "plus" => i.get_plus(),
        "download" => i.get_download(),
        "phone" => i.get_phone(),
        "check-circle" => i.get_check_circle(),
        _ => SharedString::new(),
    }
}

/// "Linux 7.1.13".
fn kernel_version() -> String {
    let mut uts: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut uts) } == 0 {
        let rel = unsafe { std::ffi::CStr::from_ptr(uts.release.as_ptr()) };
        tr!("Linux {}", rel.to_string_lossy())
    } else {
        tr!("Linux")
    }
}

/// The category a `settings:` URI names ("settings:network"), and the
/// page of it to open, if it names one ("settings:storage"); Picture for
/// anything else. The names of the categories before decision 0019's
/// second layout still work ("settings:display", "settings:devices").
fn place_of(uri: &str) -> (usize, Option<Page>) {
    match uri
        .strip_prefix("settings:")
        .unwrap_or("")
        .trim_start_matches('/')
    {
        "sound" => (CAT_SOUND, None),
        "accessibility" => (CAT_ACCESSIBILITY, None),
        "subtitles" => (CAT_ACCESSIBILITY, Some(Page::Subtitles)),
        "network" => (CAT_NETWORK, None),
        "bluetooth" | "devices" => (CAT_BLUETOOTH, None),
        "remotes" => (CAT_BLUETOOTH, Some(Page::Remotes)),
        "general" => (CAT_GENERAL, None),
        "system" => (CAT_SYSTEM, None),
        "apps" => (CAT_SYSTEM, Some(Page::Apps)),
        "storage" => (CAT_SYSTEM, Some(Page::Storage)),
        "developer" | "diagnostics" => (CAT_SYSTEM, Some(Page::Developer)),
        _ => (CAT_PICTURE, None),
    }
}

/// The text the window gets once: the categories and the version line.
fn set_fixed_text(ui: &SettingsWindow) {
    let cats: Vec<NavEntry> = CATEGORIES
        .iter()
        .map(|(l, i)| NavEntry {
            label: matte_i18n::translate("", l, &[]).into(),
            icon: icon(i, ui),
        })
        .collect();
    ui.set_categories(ModelRc::new(VecModel::from(cats)));
    let build = if matte_ipc::logger::development() {
        tr!(" · development build")
    } else {
        String::new()
    };
    ui.set_version(format!("Matte {}{build}", env!("CARGO_PKG_VERSION")).into());
}

fn main() {
    let app = match matte_app::start() {
        Ok(a) => a,
        Err(e) => {
            log::error!("{e}");
            std::process::exit(2);
        }
    };
    let ui = SettingsWindow::new().expect("window");
    ui.set_reduce_motion(app.preferences().reduce_motion);
    let m_rows = Rc::new(VecModel::default());
    let m_choice = Rc::new(VecModel::default());
    ui.set_detail_rows(ModelRc::from(m_rows.clone()));
    ui.set_choice_options(ModelRc::from(m_choice.clone()));
    set_fixed_text(&ui);
    let settings = Settings {
        app: app.clone(),
        ui: ui.as_weak(),
        nav: Nav::new(),
        store: Store::open(),
        display_policy: DisplayPolicy::load().map_err(|e| log::error!("{e}")).ok(),
        display: None,
        net: None,
        audio: None,
        pages: vec![],
        zones: Default::default(),
        vpn: Default::default(),
        init_services: None,
        cec: None,
        bridge: None,
        updater: None,
        input_devices: None,
        batteries: vec![],
        decoders: None,
        storage: storage::Inventory::default(),
        storage_scanning: false,
        storage_again: false,
        storage_sizes: None,
        storage_measuring: false,
        storage_measure_again: false,
        apps: Vec::new(),
        app_usage: None,
        app_appd: None,
        armed: None,
        app_icons: Default::default(),
        choice: None,
        bt: None,
        bt_scan: None,
        rows: Vec::new(),
        kernel: kernel_version(),
        text: None,
        setup: None,
        setup_wifi_decided: false,
        search: Default::default(),
        m_rows,
        m_choice,
    };
    SETTINGS.with(|s| *s.borrow_mut() = Some(settings));
    app.on_event(|e| with(|s| s.event(e)));
    if matte_app::headless() {
        app.on_script_step(|step| {
            let mut known = false;
            with(|s| known = demo::step(s, step));
            known
        });
    } else {
        services::start();
        app.system(SystemRequest::Subscribe);
        // Loading the VA-API drivers takes a moment: off the UI thread.
        std::thread::Builder::new()
            .name("decoders".into())
            .spawn(|| {
                let found = decoders::probe();
                later(move |s| s.update(Update::Decoders(found)));
            })
            .expect("spawn");
    }
    // The scan's lease, renewed while the pairing page is open.
    let renew = slint::Timer::default();
    renew.start(slint::TimerMode::Repeated, BT_SCAN_RENEW, || {
        with(|s| s.bt_scan_check(Instant::now()))
    });
    ui.show().expect("show");
    if let Err(e) = app.run() {
        log::error!("{e}");
    }
}

impl Settings {
    pub fn display(&self) -> Option<Rc<DisplayState>> {
        self.display.clone()
    }

    /// A toast for news the screen already shows, or an answer to the key
    /// just pressed (tone: 0 success, 1 info, 2 warning).
    pub fn flash(&self, text: impl Into<String>, tone: i32) {
        self.app.flash(text, tone_of(tone));
    }

    /// A toast also kept in Quick settings' notifications: failures.
    pub fn toast(&self, text: impl Into<String>, tone: i32) {
        self.app.notify(text, tone_of(tone));
    }

    /// Saving a setting failed: in words for the user, in full in the log.
    pub fn save_failed(&self, e: impl std::fmt::Display) {
        log::error!("settings: can't save: {e}");
        self.toast(tr!("Couldn't save the change. Try again."), 2);
    }

    pub fn keyboard_layout(&self) -> KeyboardLayout {
        self.store.get().keyboard_layout
    }

    /// A request to a service, answered on a worker thread; `toast` turns
    /// the answer into a toast, or none. Warnings (failures) are kept in
    /// the history, other answers only shown.
    pub fn request<Req, Resp>(
        &self,
        service: &'static str,
        req: Req,
        toast: impl FnOnce(Result<Resp, String>) -> Option<(String, i32)> + Send + 'static,
    ) where
        Req: serde::Serialize + Send + 'static,
        Resp: serde::de::DeserializeOwned + Send + 'static,
    {
        services::request::<Req, Resp>(service, req, move |r| {
            if let Some((text, tone)) = toast(r) {
                later(move |s| {
                    if tone == 2 {
                        s.toast(text, tone)
                    } else {
                        s.flash(text, tone)
                    }
                });
            }
        });
    }

    pub fn init_request(&mut self, req: InitRequest) {
        let what = match req {
            InitRequest::Restart { .. } => tr!("restart that service"),
            _ => tr!("do that"),
        };
        self.request("init", req, move |r| match r {
            Ok(InitResponse::Error { message }) => {
                log::error!("init: can't {what}: {message}");
                Some((tr!("The box couldn't {}. Try again.", what), 2))
            }
            Ok(_) => None,
            Err(e) => {
                log::error!("init: unreachable, can't {what}: {e}");
                Some((tr!("The box couldn't {}. Try again.", what), 2))
            }
        });
    }

    /// Look for devices to pair while Pair a new device is on screen (and
    /// Bluetooth is on; nowhere else: scanning slows connections down),
    /// renewing the scan's lease.
    fn bt_scan_check(&mut self, now: Instant) {
        let want_scan = self.nav.screen == Screen::Settings
            && self.page() == Some(Page::BtPair)
            && self.store.get().bluetooth_enabled
            && self
                .bt
                .as_ref()
                .and_then(|b| b.adapter.as_ref())
                .is_some_and(|a| a.powered)
            && !matte_app::headless();
        match (want_scan, self.bt_scan) {
            (true, None) => {
                self.bt_scan = Some(now);
                self.bt_request(BtRequest::Scan { on: true });
            }
            (true, Some(t)) if now.duration_since(t) >= BT_SCAN_RENEW => {
                self.bt_scan = Some(now);
                self.bt_request(BtRequest::Scan { on: true });
            }
            (false, Some(_)) => {
                self.bt_scan = None;
                self.bt_request(BtRequest::Scan { on: false });
            }
            _ => {}
        }
    }

}

fn tone_of(t: i32) -> Tone {
    match t {
        0 => Tone::Success,
        2 => Tone::Warning,
        _ => Tone::Info,
    }
}
