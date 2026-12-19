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

mod app_page;
mod choice;
mod decoders;
mod demo;
mod diagnostics;
mod nav;
mod net;
mod rows;
mod search;
mod services;
mod setup;
mod storage;
mod storage_page;
mod tailscale;
mod vpn;

slint::include_modules!();

use choice::*;
use matte_app::{App, AppInfo, DisplayInfo, Event, SystemEvent, SystemRequest, TextRequest, Tone};
use matte_display::Mode;
use matte_ipc::*;
use matte_policy::DisplayPolicy;
use matte_settings::{
    FrameRateMatching, HdrMode, KeyboardLayout, PowerButton, SoftwareDecoding, Store,
    SubtitleBackground, SubtitleColour, SubtitleHdrBrightness, SubtitleSize, SurroundMode,
    ToneMapping,
};
use nav::*;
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

/// A Bluetooth sub-page of Remotes & devices.
#[derive(Debug, Clone, PartialEq)]
pub enum BtPage {
    /// A paired device's page, by address.
    Device(String),
    /// Pair a new device: what the scan finds.
    Pair,
}

/// A sub-page of System.
#[derive(Debug, Clone, PartialEq)]
pub enum SystemPage {
    /// The box's name (issue #183).
    Name,
    Advanced,
    /// System updates (decision 0054).
    Updates,
    /// Time zone: the regions.
    Zones,
    /// One region's cities.
    Region(String),
    /// What the devices report, and the developers' switches.
    Diagnostics,
    /// One of Diagnostics' pages.
    Diag(DiagPage),
}

/// A page of System > Diagnostics.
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
    /// Audio device whose settings page is open (Settings > Sound > device).
    audio_page: Option<String>,
    /// Sound > Disabled devices is open (under `audio_page`, if that is
    /// open too).
    disabled_page: bool,
    /// Bluetooth sub-page open in Remotes & devices.
    bt_page: Option<BtPage>,
    /// System's sub-pages, outermost first; the open ones are as many as
    /// `nav` says.
    system_pages: Vec<SystemPage>,
    /// The time zones, read when first needed.
    zones: std::cell::OnceCell<Vec<matte_settings::zones::Zone>>,
    /// Network & internet > VPN: its pages, and the one being added.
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
    /// The app whose page is open (Settings > Apps > an app).
    app_page: Option<String>,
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
        format!("Linux {}", rel.to_string_lossy())
    } else {
        "Linux".into()
    }
}

/// The category a `settings:` URI names ("settings:network"); the
/// default one for anything else.
fn category_of(uri: &str) -> usize {
    match uri
        .strip_prefix("settings:")
        .unwrap_or("")
        .trim_start_matches('/')
    {
        "network" => CAT_NETWORK,
        "sound" => CAT_SOUND,
        "devices" => CAT_DEVICES,
        "accessibility" => CAT_ACCESSIBILITY,
        "apps" => CAT_APPS,
        "storage" => CAT_STORAGE,
        "system" => CAT_SYSTEM,
        "diagnostics" => CAT_SYSTEM,
        _ => CAT_DISPLAY,
    }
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
    let cats: Vec<NavEntry> = CATEGORIES
        .iter()
        .map(|(l, i)| NavEntry {
            label: (*l).into(),
            icon: icon(i, &ui),
        })
        .collect();
    ui.set_categories(ModelRc::new(VecModel::from(cats)));
    let build = if matte_ipc::logger::development() {
        " · development build"
    } else {
        ""
    };
    ui.set_version(format!("Matte {}{build}", env!("CARGO_PKG_VERSION")).into());
    let settings = Settings {
        app: app.clone(),
        ui: ui.as_weak(),
        nav: Nav::new(),
        store: Store::open(),
        display_policy: DisplayPolicy::load().map_err(|e| log::error!("{e}")).ok(),
        display: None,
        net: None,
        audio: None,
        audio_page: None,
        disabled_page: false,
        bt_page: None,
        system_pages: vec![],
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
        app_page: None,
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
    fn event(&mut self, e: Event) {
        match e {
            Event::Open(uri) if uri.as_deref() == Some(setup::URI) => {
                self.setup_go(setup::Step::Welcome)
            }
            Event::Open(uri) => {
                self.setup = None;
                self.nav.setup = false;
                let category = uri.as_deref().map_or(CAT_DISPLAY, category_of);
                self.nav.open_settings(category);
                // Diagnostics is a page of System.
                if uri.as_deref() == Some("settings:diagnostics") {
                    self.system_pages = vec![SystemPage::Diagnostics];
                    self.nav.open_sub_page();
                }
                if category == CAT_STORAGE {
                    self.refresh_storage();
                }
                self.audio_page = None;
                self.bt_page = None;
                self.vpn.reset();
                self.disabled_page = false;
                let c = self.counts();
                self.nav.clamp(&c);
            }
            Event::Action { action, .. } => self.action(action),
            Event::Preferences(p) => {
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_reduce_motion(p.reduce_motion);
                }
            }
            Event::TextEntered { id, text } => self.text_entered(id, text),
            Event::Visible(true) if self.nav.settings_cat == CAT_STORAGE => {
                self.refresh_storage();
            }
            Event::System(e) => self.keep_focus(|s| match e {
                SystemEvent::Display { display } => {
                    s.display = display.map(|d| Rc::new(DisplayState::from_info(d)))
                }
                SystemEvent::InputDevices { devices } => {
                    use matte_input::{Bus, DeviceKind, InputDevice};
                    s.input_devices = devices.map(|list| {
                        list.into_iter()
                            .map(|d| InputDevice {
                                key: d.key,
                                id: 0,
                                kind: match d.kind.as_str() {
                                    "keyboard" => DeviceKind::Keyboard,
                                    "gamepad" => DeviceKind::Gamepad,
                                    _ => DeviceKind::Remote,
                                },
                                bus: match d.bus.as_str() {
                                    "usb" => Bus::Usb,
                                    "bluetooth" => Bus::Bluetooth,
                                    "built-in" => Bus::BuiltIn,
                                    "virtual" => Bus::Virtual,
                                    _ => Bus::Other,
                                },
                                name: d.name,
                            })
                            .collect()
                    })
                }
                SystemEvent::Apps { apps } => {
                    s.apps = apps;
                    if s.nav.settings_cat == CAT_STORAGE && s.storage_sizes_complete().is_none() {
                        s.measure_storage_apps();
                    }
                }
                // The shell said how it went (a toast).
                SystemEvent::ModeResult { .. } | SystemEvent::LiveTv { .. } => {}
            }),
            Event::Stop => {
                if self.bt_scan.take().is_some() {
                    self.bt_request(BtRequest::Scan { on: false });
                }
                if let Err(e) = self.store.flush() {
                    log::error!("settings: can't save: {e}");
                }
            }
            Event::Visible(_)
            | Event::PlaybackProgress(_)
            | Event::PlaybackEnded(_)
            | Event::Audio(_)
            | Event::Music(_)
            | Event::ResolveChannel { .. }
            | Event::RefreshLineup { .. } => {}
        }
        self.clamp_rows();
    }

    fn counts(&self) -> Counts {
        Counts {
            setting_rows: self.page_rows().2.len(),
            choice_enabled: match self.choice.clone() {
                Some(k) if self.nav.screen == Screen::Choice => self
                    .choice_page(k)
                    .options
                    .iter()
                    .map(|o| o.unavailable.is_none())
                    .collect(),
                _ => vec![],
            },
        }
    }

    fn action(&mut self, action: Action) {
        let previous_category = self.nav.settings_cat;
        let c = self.counts();
        // Clear local storage and Uninstall ask for a second OK, right
        // after the first.
        let armed = self.armed.take();
        for e in self.nav.handle(action, &c) {
            match e {
                nav::Effect::Moved => {}
                nav::Effect::ActivateSetting { row }
                    if armed.as_ref().is_some_and(|(r, app)| {
                        self.rows.get(row) == Some(r) && self.app_sub_page().as_ref() == Some(app)
                    }) =>
                {
                    match self.rows.get(row) {
                        Some(RowId::AppUninstall) => self.uninstall_app(),
                        _ => self.clear_app(app_page::Clear::Local),
                    }
                }
                nav::Effect::ActivateSetting { row } => self.activate_row(row),
                nav::Effect::CloseSubPage if self.nav.settings_cat == CAT_NETWORK => {
                    self.vpn_page_closed()
                }
                nav::Effect::CloseSubPage => {
                    // The innermost page closes: a device's, else the
                    // disabled devices.
                    self.bt_page = None;
                    if self.app_page.take().is_some() {
                        self.app_usage = None;
                        // Cleared or uninstalled from Storage: its list is
                        // measured again.
                        if self.nav.settings_cat == CAT_STORAGE {
                            self.measure_storage_apps();
                        }
                        continue;
                    }
                    match self.audio_page.take() {
                        Some(id) => self.focus_device_row(&id),
                        None => self.disabled_page = false,
                    }
                }
                nav::Effect::Choose(i) => self.choose(i),
                nav::Effect::Close => self.app.close(),
                nav::Effect::SetupBack => self.setup_back(),
                nav::Effect::Search => self.ask_search(),
            }
        }
        let c = self.counts();
        self.nav.clamp(&c);
        if self.nav.settings_cat == CAT_STORAGE && previous_category != CAT_STORAGE {
            self.refresh_storage();
        }
    }

    /// New state from a service. Rows above the focused one may appear or
    /// vanish (a network joins, an interface gets an address): focus stays
    /// on the same item.
    pub fn update(&mut self, u: Update) {
        self.keep_focus(|s| match u {
            Update::Net(n) => {
                s.net = n;
                s.tailscale_status_changed();
            }
            Update::Bt(b) => s.bt = b,
            Update::Audio(a) => s.audio = a,
            Update::Services(list) => s.init_services = list,
            Update::Cec(c) => s.cec = c,
            Update::Bridge(b) => s.bridge = b,
            Update::Volumes(v) => {
                s.vpn_volumes(v);
                if s.nav.settings_cat == CAT_STORAGE {
                    // The names of the drives now, then read them again.
                    s.show_storage();
                    s.refresh_storage();
                }
            }
            Update::Batteries(b) => s.batteries = b,
            Update::Decoders(d) => s.decoders = Some(d),
            Update::DevLost => {
                s.vpn_volumes(vec![]);
                s.batteries.clear();
            }
            Update::SettingsFile => {
                s.store.refresh();
            }
            Update::Updater(u) => s.updater = u,
        });
    }

    /// Change what the rows show with `f`, focus staying on the same row
    /// where rows above it came or went (a device plugged in, a network
    /// found).
    fn keep_focus(&mut self, f: impl FnOnce(&mut Self)) {
        let focused = self
            .rows
            .get(self.nav.settings_row)
            .cloned()
            .filter(|id| *id != RowId::Info);
        f(self);
        if let Some(id) = focused {
            let ids = self.page_rows().2;
            if let Some(i) = ids.iter().position(|x| *x == id) {
                self.nav.settings_row = i;
            }
        }
        self.clamp_rows();
    }

    fn clamp_rows(&mut self) {
        let c = self.counts();
        self.nav.clamp(&c);
    }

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
        self.toast("Couldn't save the change. Try again.", 2);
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
            InitRequest::Restart { .. } => "restart that service",
            _ => "do that",
        };
        self.request("init", req, move |r| match r {
            Ok(InitResponse::Error { message }) => {
                log::error!("init: can't {what}: {message}");
                Some((format!("The box couldn't {what}. Try again."), 2))
            }
            Ok(_) => None,
            Err(e) => {
                log::error!("init: unreachable, can't {what}: {e}");
                Some((format!("The box couldn't {what}. Try again."), 2))
            }
        });
    }

    /// Ask for text with the system keyboard.
    fn ask_text(&mut self, request: TextRequest, purpose: TextFor) {
        let id = self.app.text_input(request);
        self.text = Some((id, purpose));
    }

    /// The system keyboard closed.
    fn text_entered(&mut self, id: u32, text: Option<String>) {
        let Some((asked, purpose)) = self.text.take() else {
            return;
        };
        let Some(text) = text.filter(|_| asked == id) else {
            return;
        };
        match purpose {
            TextFor::WifiPassword { ssid } => {
                self.net_request(NetRequest::WifiConnect {
                    ssid: ssid.clone(),
                    passphrase: Some(text),
                });
                self.flash(format!("Connecting to {ssid}…"), 1);
            }
            TextFor::Vpn(f) => self.vpn_typed(f, text),
            TextFor::Search => self.search_typed(text),
            TextFor::DeviceName => {
                let Some(name) = matte_settings::clean_device_name(&text) else {
                    return self.flash("A name has 1 to 40 letters", 2);
                };
                self.name_chosen(name);
            }
            TextFor::TimeServer => {
                let server = text.trim().to_string();
                if !server.is_empty() && matte_settings::parse_time_server(&server).is_none() {
                    return self.flash(format!("{server} isn't a server's name or address"), 2);
                }
                let server = (!server.is_empty()).then_some(server);
                if let Err(e) = self.store.update(move |s| s.time_server = server.clone()) {
                    self.save_failed(e);
                }
            }
            TextFor::Dns(link) => {
                let servers: Vec<String> = match matte_settings::parse_dns_servers(text.trim()) {
                    Ok(s) => s.iter().map(|a| a.to_string()).collect(),
                    Err(e) => return self.flash(e, 2),
                };
                let r = self.store.update(move |s| {
                    if servers.is_empty() {
                        s.dns_servers.remove(&link);
                    } else {
                        s.dns_servers.insert(link.clone(), servers.clone());
                    }
                });
                if let Err(e) = r {
                    self.save_failed(e);
                }
            }
            TextFor::AudioName { id, reported } => {
                let name = text.trim().to_string();
                // Its own name typed again is no name of the user's.
                let given = (!name.is_empty() && name != reported).then_some(name);
                let r = self.store.update(move |s| {
                    let mut d = s.audio_device(&id);
                    if d.name.is_empty() {
                        d.name = reported.clone();
                    }
                    d.display_name = given.clone();
                    s.audio_devices.insert(id.clone(), d);
                });
                if let Err(e) = r {
                    self.save_failed(e);
                }
            }
        }
    }

    /// Look for devices to pair while Pair a new device is on screen (and
    /// Bluetooth is on; nowhere else: scanning slows connections down),
    /// renewing the scan's lease.
    fn bt_scan_check(&mut self, now: Instant) {
        let want_scan = self.nav.screen == Screen::Settings
            && self.bt_sub_page() == Some(BtPage::Pair)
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

    /// Read the drives and measure the apps again, off the UI thread;
    /// the page follows.
    fn refresh_storage(&mut self) {
        self.measure_storage_apps();
        if self.storage_scanning {
            self.storage_again = true;
            return;
        }
        self.storage_scanning = true;
        std::thread::Builder::new()
            .name("storage".into())
            .spawn(|| {
                let inventory = storage::scan();
                later(move |s| s.storage_scanned(inventory));
            })
            .expect("spawn");
    }

    fn storage_scanned(&mut self, inventory: storage::Inventory) {
        self.storage_scanning = false;
        self.storage = inventory;
        self.show_storage();
        if std::mem::take(&mut self.storage_again) {
            self.refresh_storage();
        }
    }

    /// The summary from the drives last read and the apps measured, and
    /// the rows below it.
    fn show_storage(&mut self) {
        let apps = self.storage_sizes_complete().map(|sizes| {
            sizes
                .values()
                .fold(0u64, |total, size| total.saturating_add(*size))
        });
        let summary = storage::internal_summary(&self.storage, self.volumes(), apps);
        if let Some(ui) = self.ui.upgrade() {
            ui.set_storage_summary(storage::summary_data(&summary));
        }
        let c = self.counts();
        self.nav.clamp(&c);
    }

    /// Push the state to the window.
    fn sync(&mut self) {
        self.setup_wifi_check();
        self.refresh_search();
        self.bt_scan_check(Instant::now());
        self.want_app_icons();
        self.vpn_stats_check();
        let Some(ui) = self.ui.upgrade() else { return };
        let n = &self.nav;
        ui.set_screen(if n.screen == Screen::Choice { 1 } else { 0 });
        ui.set_setup(self.setup.is_some());
        ui.set_settings_category(n.settings_cat as i32);
        ui.set_show_storage(
            n.settings_cat == CAT_STORAGE && self.setup.is_none() && self.app_sub_page().is_none(),
        );
        ui.set_settings_in_detail(n.settings_in_detail);
        ui.set_settings_row(n.settings_row as i32);
        let (title, mut rows, ids) = self.page_rows();
        if let Some(step) = self.setup {
            self.sync_setup(&ui, step, &mut rows);
        }
        ui.set_detail_title(title.into());
        ui.set_search_query(self.search.query.clone().into());
        ui.set_empty_text(if n.settings_cat == CAT_SEARCH {
            self.search_empty().into()
        } else {
            SharedString::new()
        });
        update_model(&self.m_rows, rows);
        // The subtitles' sample, above their first row (Accessibility).
        let s = self.store.get();
        ui.set_preview_row(
            ids.iter()
                .position(|id| *id == RowId::Choice(ChoiceKind::SubtitleSize))
                .map_or(-1, |i| i as i32),
        );
        ui.set_preview_scale(s.subtitle_size.scale());
        let [r, g, b] = s.subtitle_colour.rgb();
        ui.set_preview_colour(slint::Color::from_rgb_u8(r, g, b));
        ui.set_preview_background(match s.subtitle_background {
            SubtitleBackground::Outline => 0,
            SubtitleBackground::Shadow => 1,
            SubtitleBackground::SemiTransparent => 2,
            SubtitleBackground::Black => 3,
        });
        // Tailscale's sign-in code, above its row.
        match self.tailscale_code(&ids) {
            Some((row, code)) => {
                ui.set_code_row(row as i32);
                ui.set_code(code);
            }
            None => ui.set_code_row(-1),
        }
        self.rows = ids;
        if self.nav.screen == Screen::Choice {
            self.sync_choice(&ui);
        }
    }

    /// The Choice screen's title, options and scroll.
    fn sync_choice(&mut self, ui: &SettingsWindow) {
        let Some(kind) = self.choice.clone() else {
            return;
        };
        let page = self.choice_page(kind);
        // Keep the focused option in view (fixed row heights, 8px apart).
        let focus = self
            .nav
            .choice_focus
            .min(page.options.len().saturating_sub(1));
        let mut top = 0.0;
        let mut tops = Vec::new();
        for o in &page.options {
            tops.push(top);
            top += choice_row_height(o) + 8.0;
        }
        let content = top + 48.0;
        let bottom = tops.get(focus).copied().unwrap_or(0.0)
            + page.options.get(focus).map_or(0.0, choice_row_height);
        let scroll =
            (bottom + 120.0 - CHOICE_VIEWPORT).clamp(0.0, (content - CHOICE_VIEWPORT).max(0.0));
        let parent = match (self.sub_page_device(), self.setup) {
            (Some(id), _) => self.store.get().audio_name(&id, ""),
            (None, Some(step)) => step.label().to_string(),
            (None, None) => CATEGORIES[self.nav.settings_cat].0.to_string(),
        };
        ui.set_choice_parent(parent.into());
        ui.set_choice_focus(focus as i32);
        ui.set_choice_scroll(scroll);
        update_model(&self.m_choice, choice_rows(&page, true));
        ui.set_choice_title(page.title.into());
        ui.set_choice_intro(page.intro.into());
    }
}

fn tone_of(t: i32) -> Tone {
    match t {
        0 => Tone::Success,
        2 => Tone::Warning,
        _ => Tone::Info,
    }
}
