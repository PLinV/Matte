//! Network & internet > VPN, a page of its own (decision 0032): the
//! WireGuard configurations netd has saved, and adding one, from a file on a USB drive or typed.
//! Tailscale is one of the VPNs too, added from the same place
//! (tailscale.rs, decision 0059).
//! Both ways end on the same page, which says what the VPN does before
//! anything is saved. A saved one is changed field by field; its keys stay
//! in netd, so they can be replaced but not seen.

use super::*;
use matte_app::TextLayout;
use matte_wireguard::{Config, Endpoint, Key, Typed};
use std::io::Read;
use std::path::{Path, PathBuf};

/// A page open over Network & internet, innermost last in `VpnUi::pages`.
#[derive(Debug, Clone, PartialEq)]
pub enum VpnPage {
    /// The saved ones, and adding one. The others open over it.
    List,
    /// A saved one, by id.
    Saved(String),
    /// Add a VPN: how.
    Add,
    /// The files found on USB drives.
    Usb,
    /// Its fields, typed.
    Type,
    /// What was read or typed, before it is saved.
    Review,
    /// A saved one's fields, being changed.
    Edit(String),
    /// What the one in use has carried.
    Stats(String),
    /// Tailscale's: downloading, signing in, the tailnet.
    Tailscale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    PrivateKey,
    Address,
    PublicKey,
    Endpoint,
    AllowedIps,
    Dns,
    PresharedKey,
    Mtu,
    Keepalive,
    ListenPort,
}

impl Field {
    pub const ALL: [Field; 11] = [
        Field::Name,
        Field::PrivateKey,
        Field::Address,
        Field::PublicKey,
        Field::Endpoint,
        Field::AllowedIps,
        Field::Dns,
        Field::PresharedKey,
        Field::Mtu,
        Field::Keepalive,
        Field::ListenPort,
    ];

    fn label(self) -> &'static str {
        match self {
            Field::Name => "Name",
            Field::PrivateKey => "Private key",
            Field::Address => "Address",
            Field::PublicKey => "Server's public key",
            Field::Endpoint => "Server",
            Field::AllowedIps => "Networks",
            Field::Dns => "DNS",
            Field::PresharedKey => "Preshared key",
            Field::Mtu => "MTU",
            Field::Keepalive => "Persistent keepalive",
            Field::ListenPort => "Listen port",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Field::Name => "What to call this VPN.",
            Field::PrivateKey => "PrivateKey in the box's configuration: 44 characters, ending with =.",
            Field::Address => "The box's address in the VPN, like 10.8.0.2/32.",
            Field::PublicKey => "PublicKey of the server: 44 characters, ending with =.",
            Field::Endpoint => "Endpoint: the server's address and port, like vpn.example.org:51820.",
            Field::AllowedIps => "AllowedIPs: what goes through the VPN, like 192.168.1.0/24. 0.0.0.0/0 is everything.",
            Field::Dns => "Empty: the network's own.",
            Field::PresharedKey => "Only if the server asks for one.",
            Field::Mtu => "Auto is 1420. Try 1280 if things hang.",
            Field::Keepalive => "Auto is 25 seconds.",
            Field::ListenPort => "Auto is any free port.",
        }
    }

    fn secret(self) -> bool {
        matches!(self, Field::PrivateKey | Field::PresharedKey)
    }

    fn required(self) -> bool {
        !self.advanced() && !matches!(self, Field::Name | Field::Dns | Field::PresharedKey)
    }

    /// Numbers few need to change: last, under their own header.
    fn advanced(self) -> bool {
        matches!(self, Field::Mtu | Field::Keepalive | Field::ListenPort)
    }

    /// Why `text` can't be this field's value.
    fn check(self, text: &str) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let networks = |t: &str| match matte_wireguard::parse_cidrs(t)? {
            (v4, _) if v4.is_empty() => Err("Needs an IPv4 address".to_string()),
            _ => Ok(()),
        };
        let number = |range: std::ops::RangeInclusive<u16>| match text.parse::<u16>() {
            Ok(n) if range.contains(&n) => Ok(()),
            _ => Err(format!(
                "A number from {} to {}",
                range.start(),
                range.end()
            )),
        };
        match self {
            Field::Name => Ok(()),
            Field::Mtu => number(matte_wireguard::MTU_RANGE),
            Field::Keepalive | Field::ListenPort => number(1..=u16::MAX),
            Field::PrivateKey | Field::PublicKey | Field::PresharedKey => {
                Key::parse(text).map(drop)
            }
            Field::Address | Field::AllowedIps => networks(text),
            Field::Endpoint => Endpoint::parse(text).map(drop),
            Field::Dns => match matte_wireguard::parse_dns(text) {
                (_, 0) => Ok(()),
                _ => Err("DNS servers are IPv4 addresses, like 10.8.0.1".into()),
            },
        }
    }
}

/// VPNs the box doesn't have yet, shown where they will be added.
const NOT_YET: [(&str, &str); 1] = [("OpenVPN", "From a provider's or a company's .ovpn file.")];

/// How often the statistics on screen are read.
const STATS_EVERY: Duration = Duration::from_secs(2);

/// The statistics on screen, and the reading before, for the speed.
#[derive(Default)]
struct Readings {
    last: Option<(VpnStats, Instant)>,
    /// Bytes per second, received and sent.
    speed: Option<(f64, f64)>,
    /// Asked and not answered yet.
    waiting: bool,
    /// Runs while they are on screen.
    timer: Option<slint::Timer>,
}

impl Readings {
    fn add(&mut self, s: VpnStats, now: Instant) {
        self.speed = self.last.as_ref().and_then(|(b, at)| {
            let t = now.duration_since(*at).as_secs_f64();
            // Counters that went back: the tunnel was made again.
            let received = s.received.checked_sub(b.received)?;
            let sent = s.sent.checked_sub(b.sent)?;
            (t > 0.1 && s.id == b.id).then(|| (received as f64 / t, sent as f64 / t))
        });
        self.last = Some((s, now));
    }
}

/// "1.2 GB".
fn bytes_label(n: u64) -> String {
    match n as f64 {
        b if b < 1e3 => format!("{n} B"),
        b if b < 1e6 => format!("{:.1} KB", b / 1e3),
        b if b < 1e9 => format!("{:.1} MB", b / 1e6),
        b => format!("{:.2} GB", b / 1e9),
    }
}

/// "24.5 Mbit/s", from bytes per second.
fn speed_label(bytes: f64) -> String {
    match bytes * 8.0 {
        b if b < 1e6 => format!("{:.0} kbit/s", b / 1e3),
        b => format!("{:.1} Mbit/s", b / 1e6),
    }
}

/// "2 h 05 min".
fn time_label(secs: u64) -> String {
    match (secs / 86_400, secs / 3600 % 24, secs / 60 % 60) {
        (0, 0, 0) => format!("{secs} s"),
        (0, 0, m) => format!("{m} min"),
        (0, h, m) => format!("{h} h {m:02} min"),
        (d, h, _) => format!("{d} d {h} h"),
    }
}

/// A `.conf` file on a drive.
#[derive(Debug, Clone, PartialEq)]
pub struct UsbFile {
    pub path: PathBuf,
    /// The file's name, without `.conf`.
    pub name: String,
    pub drive: String,
}

/// What is about to be saved.
struct Draft {
    name: String,
    text: String,
    config: Config,
}

#[derive(Default)]
pub struct VpnUi {
    pub pages: Vec<VpnPage>,
    /// The drives, as devd last listed them.
    volumes: Vec<Volume>,
    /// `None` while they are being read.
    files: Option<Vec<UsbFile>>,
    typed: Typed,
    typed_name: String,
    draft: Option<Draft>,
    /// While a saved one is changed: what it was when its fields opened.
    before: Option<VpnProfile>,
    /// And its preshared key is to be removed.
    drop_preshared: bool,
    readings: Readings,
    /// Tailscale is being downloaded to be used.
    pub tailscale_connect: bool,
    /// Its sign-in code, and the address it is of.
    pub code: Option<(String, slint::Image)>,
}

impl VpnUi {
    fn field(&self, f: Field) -> &str {
        let t = &self.typed;
        match f {
            Field::Name => &self.typed_name,
            Field::PrivateKey => &t.private_key,
            Field::Address => &t.address,
            Field::PublicKey => &t.public_key,
            Field::Endpoint => &t.endpoint,
            Field::AllowedIps => &t.allowed_ips,
            Field::Dns => &t.dns,
            Field::PresharedKey => &t.preshared_key,
            Field::Mtu => &t.mtu,
            Field::Keepalive => &t.keepalive,
            Field::ListenPort => &t.listen_port,
        }
    }

    fn field_mut(&mut self, f: Field) -> &mut String {
        let t = &mut self.typed;
        match f {
            Field::Name => &mut self.typed_name,
            Field::PrivateKey => &mut t.private_key,
            Field::Address => &mut t.address,
            Field::PublicKey => &mut t.public_key,
            Field::Endpoint => &mut t.endpoint,
            Field::AllowedIps => &mut t.allowed_ips,
            Field::Dns => &mut t.dns,
            Field::PresharedKey => &mut t.preshared_key,
            Field::Mtu => &mut t.mtu,
            Field::Keepalive => &mut t.keepalive,
            Field::ListenPort => &mut t.listen_port,
        }
    }

    /// Every page closed: nothing typed or read is kept.
    pub fn reset(&mut self) {
        self.pages.clear();
        self.forget();
    }

    /// Nothing typed or read is kept.
    fn forget(&mut self) {
        self.draft = None;
        self.clear_fields();
    }

    fn clear_fields(&mut self) {
        self.typed = Typed::default();
        self.typed_name.clear();
        self.before = None;
        self.drop_preshared = false;
    }

    /// Fill the fields with a saved one's; its keys are left empty.
    fn edit(&mut self, p: VpnProfile) {
        self.clear_fields();
        self.typed_name = p.name.clone();
        self.typed = Typed {
            address: p.address.clone(),
            public_key: p.public_key.clone(),
            endpoint: p.endpoint.clone(),
            allowed_ips: p.server_routes.join(", "),
            dns: p.dns.join(", "),
            mtu: number(p.mtu),
            listen_port: number(p.listen_port),
            keepalive: number(p.keepalive),
            ..Default::default()
        };
        self.before = Some(p);
    }

    /// A key left empty while a saved one is changed stays as it is.
    fn keeps(&self, f: Field) -> bool {
        self.field(f).is_empty()
            && self.before.as_ref().is_some_and(|b| match f {
                Field::PrivateKey => true,
                Field::PresharedKey => b.preshared_key && !self.drop_preshared,
                _ => false,
            })
    }

    /// The first field that can't be saved as it is.
    fn wrong_field(&self) -> Option<Field> {
        Field::ALL.into_iter().find(|f| {
            let t = self.field(*f);
            (f.required() && t.is_empty() && !self.keeps(*f)) || f.check(t).is_err()
        })
    }

    /// What differs from the saved one.
    fn changes(&self) -> VpnChanges {
        let Some(b) = &self.before else {
            return VpnChanges::default();
        };
        let t = &self.typed;
        let changed = |new: &str, old: &str| (new != old).then(|| new.to_string());
        VpnChanges {
            name: changed(&self.typed_name, &b.name),
            private_key: changed(&t.private_key, ""),
            address: changed(&t.address, &b.address),
            public_key: changed(&t.public_key, &b.public_key),
            endpoint: changed(&t.endpoint, &b.endpoint),
            allowed_ips: changed(&t.allowed_ips, &b.server_routes.join(", ")),
            dns: changed(&t.dns, &b.dns.join(", ")),
            preshared_key: match t.preshared_key.as_str() {
                "" => self.drop_preshared.then(String::new),
                k => Some(k.into()),
            },
            mtu: changed(&t.mtu, &number(b.mtu)),
            listen_port: changed(&t.listen_port, &number(b.listen_port)),
            keepalive: changed(&t.keepalive, &number(b.keepalive)),
        }
    }
}

/// A number as its field shows it; empty: Auto.
fn number(n: Option<u16>) -> String {
    n.map(|n| n.to_string()).unwrap_or_default()
}

/// The `.conf` files at the top of a drive and in its `wireguard` folder.
fn find_files(volumes: &[Volume]) -> Vec<UsbFile> {
    let mut out = Vec::new();
    for v in volumes {
        let VolumeState::Mounted { path, .. } = &v.state else {
            continue;
        };
        let drive = v.label.clone().unwrap_or_else(|| "USB drive".into());
        for dir in [PathBuf::from(path), Path::new(path).join("wireguard")] {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                let conf = p
                    .extension()
                    .is_some_and(|x| x.eq_ignore_ascii_case("conf"));
                let name = p.file_stem().map(|s| s.to_string_lossy().into_owned());
                // Regular files only (file_type doesn't follow links);
                // macOS leaves "._name.conf" next to a file it copies.
                if let (true, Some(name), Ok(t)) = (conf, name, e.file_type()) {
                    if t.is_file() && !name.starts_with('.') {
                        out.push(UsbFile {
                            path: p,
                            name,
                            drive: drive.clone(),
                        });
                    }
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.drive, &a.name).cmp(&(&b.drive, &b.name)));
    out.truncate(100);
    out
}

fn read_file(path: &Path) -> Result<String, String> {
    let mut b = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| {
            f.take(matte_wireguard::MAX_BYTES as u64 + 1)
                .read_to_end(&mut b)
        })
        .map_err(|e| {
            log::warn!("vpn: {}: {e}", path.display());
            "The file couldn't be read".to_string()
        })?;
    String::from_utf8(b).map_err(|_| "This isn't a WireGuard configuration".into())
}

/// "Everything", or the networks.
fn routes_label(routes: &[String]) -> String {
    let has = |n: &str| routes.iter().any(|r| r == n);
    if has("0.0.0.0/0") || (has("0.0.0.0/1") && has("128.0.0.0/1")) {
        return "Everything".into();
    }
    match routes {
        [a, b, c, rest @ ..] if !rest.is_empty() => {
            format!("{a}, {b}, {c} and {} more", rest.len())
        }
        r => r.join(", "),
    }
}

impl Settings {
    pub(super) fn volumes(&self) -> &[Volume] {
        &self.vpn.volumes
    }

    /// The VPN page on screen, if one is.
    pub(super) fn vpn_page(&self) -> Option<&VpnPage> {
        self.vpn
            .pages
            .last()
            .filter(|_| self.nav.sub_depth() > 0 && self.nav.settings_cat == CAT_NETWORK)
    }

    fn vpn_status(&self) -> Option<&VpnStatus> {
        self.net.as_ref()?.vpn.as_ref()
    }

    pub(super) fn vpn_profile(&self, id: &str) -> Option<&VpnProfile> {
        self.vpn_status()?.profiles.iter().find(|p| p.id == id)
    }

    /// A VPN's name: a saved one's, or Tailscale.
    pub(super) fn vpn_name(&self, id: &str) -> Option<String> {
        match id {
            TAILSCALE => self.tailscale_added().then(|| "Tailscale".into()),
            _ => self.vpn_profile(id).map(|p| p.name.clone()),
        }
    }

    /// Tailscale's page, over the list.
    pub(super) fn vpn_open_tailscale(&mut self) {
        self.back_to_vpn_list();
        self.open_vpn_page(VpnPage::Tailscale);
    }

    fn open_vpn_page(&mut self, p: VpnPage) {
        self.vpn.pages.push(p);
        self.nav.open_sub_page();
    }

    /// Back on a VPN page.
    pub(super) fn vpn_page_closed(&mut self) {
        match self.vpn.pages.pop() {
            Some(VpnPage::Review) => self.vpn.draft = None,
            // Back to how to add one: what was typed is kept until then.
            Some(VpnPage::Add) => self.vpn.forget(),
            Some(VpnPage::Edit(_)) => self.vpn.clear_fields(),
            _ => {}
        }
    }

    /// Back to the list, from however deep.
    fn back_to_vpn_list(&mut self) {
        while self.vpn.pages.len() > 1 {
            self.vpn.pages.pop();
            self.nav.close_sub_page();
        }
        self.vpn.forget();
    }

    pub(super) fn vpn_title(&self, p: &VpnPage) -> String {
        match p {
            VpnPage::Saved(id) => self
                .vpn_profile(id)
                .map_or_else(|| "VPN".into(), |p| p.name.clone()),
            VpnPage::Stats(_) => "Statistics".into(),
            VpnPage::Edit(id) => self
                .vpn_profile(id)
                .map_or_else(|| "Edit".into(), |p| format!("Edit {}", p.name)),
            VpnPage::List => "VPN".into(),
            VpnPage::Tailscale => "Tailscale".into(),
            VpnPage::Add => "Add a VPN".into(),
            VpnPage::Usb => "From a USB drive".into(),
            VpnPage::Type => "Type it in".into(),
            VpnPage::Review => self
                .vpn
                .draft
                .as_ref()
                .map_or_else(|| "VPN".into(), |d| d.name.clone()),
        }
    }

    // ------------------------------------------------------------ rows ----

    /// What a saved VPN is doing: its value, colour and, if it fails, why.
    pub(super) fn vpn_state(&self, id: &str) -> (&'static str, i32, Option<String>) {
        let on = self.store.get().vpn_active.as_deref() == Some(id);
        let s = self
            .vpn_status()
            .filter(|s| s.active.as_deref() == Some(id));
        // What the kill switch blocks meanwhile.
        let blocked = match s.map_or(VpnBlocked::Nothing, |s| s.blocked) {
            VpnBlocked::Nothing => None,
            VpnBlocked::Networks => Some("Its networks are blocked until it connects."),
            VpnBlocked::Internet => Some("The internet is blocked until it connects."),
        };
        let sign_in = s.is_some_and(|s| s.tailscale.login_url.is_some());
        match (on, s.map(|s| &s.state)) {
            (true, Some(VpnState::Connecting)) if id == TAILSCALE && sign_in => (
                "Sign-in needed",
                tone::WARNING,
                Some("Scan the code on Tailscale's page with your phone.".into()),
            ),
            (false, None | Some(VpnState::Off)) => ("Off", tone::NORMAL, None),
            (false, _) => ("Disconnecting…", tone::NORMAL, None),
            (true, None | Some(VpnState::Off | VpnState::Connecting)) => {
                ("Connecting…", tone::NORMAL, blocked.map(Into::into))
            }
            (true, Some(VpnState::NoNetwork)) => (
                "No network",
                tone::WARNING,
                Some("It connects once Ethernet or Wi-Fi does.".into()),
            ),
            (true, Some(VpnState::Connected)) => ("Connected", tone::SUCCESS, None),
            (true, Some(VpnState::Failed { message })) => (
                if blocked.is_some() {
                    "Blocked"
                } else {
                    "Not connected"
                },
                tone::WARNING,
                Some(match blocked {
                    Some(b) => format!(
                        "Couldn't connect{}. {b} The box keeps trying.",
                        matte_settings::why(message)
                    ),
                    None => format!(
                        "Couldn't connect{}. The box keeps trying; meanwhile nothing goes through the VPN.",
                        matte_settings::why(message)
                    ),
                }),
            ),
        }
    }

    /// The row of Network & internet that opens the VPN page.
    pub(super) fn vpn_row(&self, rows: &mut Rows, ui: &SettingsWindow) {
        if self.vpn_status().is_none() {
            return;
        }
        let active = self.store.get().vpn_active.as_deref();
        let used = active.and_then(|id| Some((id, self.vpn_name(id)?)));
        let (value, t, why) = used
            .as_ref()
            .map_or(("Off", tone::NORMAL, None), |(id, _)| self.vpn_state(id));
        let r = rows.push(RowId::VpnOpen(VpnPage::List), "VPN", value);
        r.busy = value.ends_with('…');
        r.header = "VPN".into();
        r.icon = icon("lock", ui);
        r.tone = t;
        r.description = match (used, why) {
            (_, Some(why)) => why,
            (Some((_, name)), None) => name.clone(),
            (None, None) => "Reach a private network from this box.".into(),
        }
        .into();
    }

    fn vpn_list_rows(&self, rows: &mut Rows, ui: &SettingsWindow) {
        let Some(s) = self.vpn_status() else {
            rows.info("Not available", "").description =
                "The network service isn't running.".into();
            return;
        };
        let mut header = Some("SAVED");
        for p in &s.profiles {
            let (value, t, why) = self.vpn_state(&p.id);
            let r = rows.push(RowId::Vpn(p.id.clone()), &p.name, value);
            r.busy = value.ends_with('…');
            r.header = header.take().unwrap_or_default().into();
            r.icon = icon("lock", ui);
            r.tone = t;
            let start = match self.store.get().vpn_at_startup.as_deref() {
                Some(id) if id == p.id => " · Connects at startup",
                _ => "",
            };
            r.description = why
                .unwrap_or_else(|| format!("WireGuard · {}{start}", p.endpoint))
                .into();
        }
        if let Some(t) = s.tailscale.version.as_ref().map(|_| &s.tailscale) {
            let (value, tone, why) = self.vpn_state(TAILSCALE);
            let r = rows.push(RowId::Vpn(TAILSCALE.into()), "Tailscale", value);
            r.busy = value.ends_with('…');
            r.header = header.take().unwrap_or_default().into();
            r.icon = icon("lock", ui);
            r.tone = tone;
            let start = match self.store.get().vpn_at_startup.as_deref() {
                Some(TAILSCALE) => " · Connects at startup",
                _ => "",
            };
            r.description = why
                .unwrap_or_else(|| match &t.account {
                    Some(a) => format!("Tailscale · {a}{start}"),
                    None => format!("Tailscale · Signed out{start}"),
                })
                .into();
        }
        let r = rows.push(RowId::VpnAdd, "Add a VPN", "");
        r.kind = kind::ACTION;
        r.icon = icon("plus", ui);
        r.description = "WireGuard or Tailscale.".into();
    }

    pub(super) fn vpn_rows(
        &self,
        p: &VpnPage,
        ui: &SettingsWindow,
    ) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        match p {
            VpnPage::Saved(id) => self.vpn_saved_rows(id, &mut rows),
            VpnPage::List => self.vpn_list_rows(&mut rows, ui),
            VpnPage::Add => {
                let r = rows.push(RowId::VpnOpen(VpnPage::Usb), "From a USB drive", "");
                r.header = "WIREGUARD".into();
                r.icon = icon("folder", ui);
                r.description =
                    "A .conf file, at the top of the drive or in a folder named wireguard.".into();
                let r = rows.push(RowId::VpnOpen(VpnPage::Type), "Type it in", "");
                r.icon = icon("keyboard", ui);
                r.description =
                    "The keys and addresses, with the remote or a keyboard plugged in.".into();
                self.tailscale_add_rows(&mut rows, ui);
                // Their place, until they exist: nothing happens on OK.
                for (n, (name, what)) in NOT_YET.into_iter().enumerate() {
                    let r = rows.info(name, "Not supported yet");
                    r.description = what.into();
                    if n == 0 {
                        r.header = "OTHER VPNS".into();
                    }
                }
            }
            VpnPage::Usb => match &self.vpn.files {
                None => {
                    rows.info("Looking for files…", "").busy = true;
                }
                Some(files) if files.is_empty() => {
                    rows.info("No configuration found", "").description =
                        "Plug in a drive with a .conf file.".into();
                }
                Some(files) => {
                    for f in files {
                        let r = rows.push(RowId::VpnFile(f.path.clone()), &f.name, &*f.drive);
                        r.icon = icon("folder", ui);
                    }
                }
            },
            VpnPage::Stats(id) => self.vpn_stats_rows(id, &mut rows),
            VpnPage::Tailscale => self.tailscale_rows(&mut rows, ui),
            VpnPage::Edit(id) => {
                self.vpn_field_rows(&mut rows);
                let r = rows.push(RowId::VpnSaveEdit(id.clone()), "Save changes", "");
                r.kind = kind::ACTION;
                r.description = "It reconnects if in use.".into();
            }
            VpnPage::Type => {
                self.vpn_field_rows(&mut rows);
                let r = rows.push(RowId::VpnTyped, "Continue", "");
                r.kind = kind::ACTION;
                r.description = "Shows what this VPN does before it is added.".into();
            }
            VpnPage::Review => {
                if let Some(d) = &self.vpn.draft {
                    let r = rows.push(RowId::VpnSave { connect: true }, "Add and connect", "");
                    r.kind = kind::ACTION;
                    let r = rows.push(RowId::VpnSave { connect: false }, "Add", "");
                    r.kind = kind::ACTION;
                    let c = &d.config;
                    details(
                        &mut rows,
                        &VpnProfile {
                            address: c.address.to_string(),
                            endpoint: c.server().map(|s| s.1.to_string()).unwrap_or_default(),
                            public_key: c
                                .server()
                                .map(|s| s.0.public_key.to_base64())
                                .unwrap_or_default(),
                            routes: c.routes().map(|r| r.to_string()).collect(),
                            dns: c.dns.iter().map(|d| d.to_string()).collect(),
                            mtu: c.mtu,
                            listen_port: c.listen_port.filter(|p| *p != 0),
                            keepalive: c.server().and_then(|s| s.0.keepalive).filter(|k| *k != 0),
                            notes: c.notes.clone(),
                            ..Default::default()
                        },
                    );
                }
            }
        }
        rows.finish()
    }

    /// The fields, typed or being changed.
    fn vpn_field_rows(&self, rows: &mut Rows) {
        for f in Field::ALL {
            let text = self.vpn.field(f);
            let value = match (text.is_empty(), f.secret()) {
                (true, _) if self.vpn.keeps(f) => "Unchanged".to_string(),
                (true, _) if f.required() => "Required".into(),
                (true, _) if f.advanced() => "Auto".into(),
                (true, _) => "Optional".into(),
                (false, true) => "••••••••".into(),
                (false, false) => text.into(),
            };
            let r = rows.push(RowId::VpnField(f), f.label(), value);
            r.description = f.description().into();
            if let Err(e) = f.check(text) {
                r.tone = tone::WARNING;
                r.description = format!("{e}.").into();
            }
            if f == Field::Mtu {
                r.header = "ADVANCED".into();
            }
            let has = self.vpn.before.as_ref().is_some_and(|b| b.preshared_key);
            if f == Field::PresharedKey && has && text.is_empty() {
                let r = rows.push(RowId::VpnDropPreshared, "Remove the preshared key", "");
                r.kind = kind::SWITCH;
                r.on = self.vpn.drop_preshared;
                r.description = "If the server no longer asks for one.".into();
            }
        }
    }

    fn vpn_saved_rows(&self, id: &str, rows: &mut Rows) {
        let Some(p) = self.vpn_profile(id) else {
            rows.info("Removed", "").description = "This VPN is no longer saved.".into();
            return;
        };
        let (value, t, why) = self.vpn_state(id);
        let r = rows.push(RowId::VpnSwitch(id.into()), "Use this VPN", value);
        r.busy = value.ends_with('…');
        r.kind = kind::SWITCH;
        r.on = self.store.get().vpn_active.as_deref() == Some(id);
        r.description = why
            .unwrap_or_else(|| match value {
                "Off" => "One VPN is used at a time.".into(),
                v => v.into(),
            })
            .into();
        r.tone = t;
        let at_startup = self.vpn_at_startup_row(id, rows);
        self.kill_switch_row(p, at_startup, rows);
        let r = rows.push(RowId::VpnEdit(id.into()), "Edit", "");
        r.kind = kind::ACTION;
        r.description = "Its name, server, networks, DNS and keys.".into();
        if value == "Connected" {
            let r = rows.push(RowId::VpnOpen(VpnPage::Stats(id.into())), "Statistics", "");
            r.description = "Data received and sent, speed, time connected.".into();
        }
        details(rows, p);
        let r = rows.push(
            RowId::Choice(ChoiceKind::VpnRemove(id.into())),
            "Remove this VPN",
            "",
        );
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Deletes its keys from the box.".into();
    }

    /// Its *Connect at startup*; whether it is on.
    pub(super) fn vpn_at_startup_row(&self, id: &str, rows: &mut Rows) -> bool {
        let start = self.store.get().vpn_at_startup.as_deref();
        let other = start.filter(|s| *s != id).and_then(|s| self.vpn_name(s));
        let r = rows.push(RowId::VpnAtStartup(id.into()), "Connect at startup", "");
        r.kind = kind::SWITCH;
        r.on = start == Some(id);
        r.description = match other {
            _ if r.on => "Used each time the box starts, even if it was off before.".into(),
            Some(o) => format!("{o} connects at startup now; this one would instead."),
            None => "Off: after a restart, it is used only once you turn it on.".into(),
        }
        .into();
        r.on
    }

    fn kill_switch_row(&self, p: &VpnProfile, at_startup: bool, rows: &mut Rows) {
        let on = self.store.get().vpn_kill_switch.contains(&p.id);
        let what = match routes_label(&p.routes).as_str() {
            "Everything" => "the internet is blocked",
            _ => "its networks are blocked",
        };
        // netd took this VPN up but couldn't set it: never let it look safe.
        let missing = on
            && self.vpn_status().is_some_and(|s| {
                s.active.as_ref() == Some(&p.id) && s.state != VpnState::Off && !s.kill_switch
            });
        let r = rows.push(RowId::VpnKillSwitch(p.id.clone()), "Kill switch", "");
        r.kind = kind::SWITCH;
        r.on = on;
        r.description = match (on, at_startup) {
            _ if missing => "The box couldn't set it: traffic may go out directly.".into(),
            (false, _) => "Off: if the VPN drops, the box goes out directly.".into(),
            (true, true) => {
                format!("If the VPN drops, {what} until it's back. Your local network still works.")
            }
            (true, false) => format!(
                "If the VPN drops, {what} until it's back. After a restart, only once you use this VPN."
            ),
        }
        .into();
        if missing {
            r.tone = tone::WARNING;
        }
    }

    fn vpn_stats_rows(&self, id: &str, rows: &mut Rows) {
        if self.vpn_state(id).0 != "Connected" {
            rows.info("Not connected", "").description =
                "Statistics are counted while this VPN is connected.".into();
            return;
        }
        let r = &self.vpn.readings;
        let s = r.last.as_ref().map(|(s, _)| s).filter(|s| s.id == id);
        // The same rows before the first answer: focus doesn't jump.
        let value = |f: &dyn Fn(&VpnStats) -> String| s.map_or_else(|| "…".to_string(), f);
        let speed = |f: &dyn Fn((f64, f64)) -> f64| {
            let known = r.speed.filter(|_| s.is_some());
            known.map_or_else(|| "…".to_string(), |v| speed_label(f(v)))
        };
        rows.info("Connected for", value(&|s| time_label(s.connected_secs)));
        let row = rows.info("Received", value(&|s| bytes_label(s.received)));
        row.header = "DATA".into();
        row.description = "Since this connection began.".into();
        rows.info("Sent", value(&|s| bytes_label(s.sent)));
        rows.info("Download", speed(&|v| v.0)).header = "SPEED NOW".into();
        rows.info("Upload", speed(&|v| v.1));
        rows.info("Address", value(&|s| s.server.clone())).header = "SERVER".into();
        rows.info(
            "Last handshake",
            value(&|s| format!("{} ago", time_label(s.handshake_secs))),
        )
        .description = "New keys every 2 to 3 minutes.".into();
    }

    /// Read the statistics while they are on screen, and only then.
    pub(super) fn vpn_stats_check(&mut self) {
        let want = matches!(self.vpn_page(), Some(VpnPage::Stats(_))) && !matte_app::headless();
        if want == self.vpn.readings.timer.is_some() {
            return;
        }
        if !want {
            self.vpn.readings = Readings::default();
            return;
        }
        let timer = slint::Timer::default();
        timer.start(slint::TimerMode::Repeated, STATS_EVERY, || {
            with(|s| s.vpn_ask_stats())
        });
        self.vpn.readings.timer = Some(timer);
        self.vpn_ask_stats();
    }

    fn vpn_ask_stats(&mut self) {
        if std::mem::replace(&mut self.vpn.readings.waiting, true) {
            return;
        }
        services::request(
            "netd",
            NetRequest::VpnStats,
            |r: Result<NetResponse, String>| {
                let now = Instant::now();
                later(move |s| {
                    let readings = &mut s.vpn.readings;
                    readings.waiting = false;
                    // Closed meanwhile.
                    if readings.timer.is_none() {
                        return;
                    }
                    match r {
                        Ok(NetResponse::VpnStats(v)) => readings.add(v, now),
                        // Not connected: the page says so from the status.
                        _ => (readings.last, readings.speed) = (None, None),
                    }
                });
            },
        );
    }

    /// Made-up statistics, for screenshots.
    pub(super) fn vpn_demo_stats(&mut self) {
        let s = |received, sent| VpnStats {
            id: "00000001".into(),
            connected_secs: 7_530,
            handshake_secs: 74,
            received,
            sent,
            server: "203.0.113.7:51820".into(),
        };
        let now = Instant::now();
        let r = &mut self.vpn.readings;
        r.add(s(4_812_000_000, 96_400_000), now);
        r.add(s(4_818_125_000, 96_430_000), now + STATS_EVERY);
    }

    pub(super) fn vpn_remove_page(&self, id: &str) -> ChoicePage {
        let name = self.vpn_name(id).unwrap_or_else(|| "this VPN".into());
        let intro = match id {
            TAILSCALE => "Signs out, and deletes Tailscale.",
            _ => "Its keys are deleted.",
        };
        let opt = |label: &str, description: &str, value| ChoiceOption {
            label: label.into(),
            description: description.into(),
            unavailable: None,
            value,
        };
        ChoicePage {
            title: format!("Remove {name}?"),
            intro: intro.into(),
            options: vec![
                opt("Cancel", "", ChoiceValue::Cancel),
                opt("Remove", "", ChoiceValue::VpnRemove),
            ],
            current: usize::MAX,
        }
    }

    // --------------------------------------------------------- actions ----

    /// OK on one of the VPN rows.
    pub(super) fn vpn_activate(&mut self, id: RowId) -> std::io::Result<()> {
        match id {
            RowId::Vpn(id) if id == TAILSCALE => self.open_vpn_page(VpnPage::Tailscale),
            RowId::Vpn(id) => self.open_vpn_page(VpnPage::Saved(id)),
            RowId::VpnAdd => {
                self.vpn.forget();
                self.open_vpn_page(VpnPage::Add);
            }
            RowId::VpnOpen(p) => {
                let usb = p == VpnPage::Usb;
                self.open_vpn_page(p);
                if usb {
                    self.vpn_look_for_files();
                }
            }
            RowId::VpnSwitch(id) => {
                return self.store.update(move |s| {
                    s.vpn_active = match &s.vpn_active {
                        Some(a) if *a == id => None,
                        _ => Some(id.clone()),
                    }
                })
            }
            RowId::VpnAtStartup(id) => {
                return self.store.update(move |s| {
                    s.vpn_at_startup = match &s.vpn_at_startup {
                        Some(a) if *a == id => None,
                        _ => Some(id.clone()),
                    }
                })
            }
            RowId::VpnKillSwitch(id) => {
                return self.store.update(move |s| {
                    let on = &mut s.vpn_kill_switch;
                    match on.iter().position(|x| *x == id) {
                        Some(i) => {
                            on.remove(i);
                        }
                        None => on.push(id.clone()),
                    }
                })
            }
            RowId::VpnFile(path) => {
                let name = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                // A drive may be slow: never on the UI thread.
                std::thread::spawn(move || {
                    let r = read_file(&path);
                    later(move |s| {
                        if s.vpn_page() != Some(&VpnPage::Usb) {
                            return;
                        }
                        match r {
                            Ok(text) => s.vpn_review(name, text),
                            Err(e) => s.flash(e, 2),
                        }
                    });
                });
            }
            RowId::VpnField(f) => {
                let key = matches!(
                    f,
                    Field::PrivateKey | Field::PublicKey | Field::PresharedKey
                );
                let request = TextRequest {
                    title: f.label().into(),
                    subtitle: f.description().into(),
                    initial: self.vpn.field(f).into(),
                    secret: f.secret(),
                    max_len: match f {
                        Field::Name => crate::MAX_NAME,
                        _ if key => 44,
                        _ if f.advanced() => 5,
                        _ => 400,
                    },
                    done_label: "Save".into(),
                    layout: if key || f == Field::Name || f.advanced() {
                        TextLayout::Text
                    } else {
                        TextLayout::Address
                    },
                    ..Default::default()
                };
                self.ask_text(request, TextFor::Vpn(f));
            }
            RowId::VpnTyped => {
                if let Some(f) = self.vpn.wrong_field() {
                    self.flash(format!("{} is missing or wrong", f.label()), 2);
                    return Ok(());
                }
                let name = match self.vpn.typed_name.as_str() {
                    "" => "WireGuard".to_string(),
                    n => n.into(),
                };
                self.vpn_review(name, self.vpn.typed.to_conf());
            }
            RowId::VpnEdit(id) => {
                if let Some(p) = self.vpn_profile(&id).cloned() {
                    self.vpn.edit(p);
                    self.open_vpn_page(VpnPage::Edit(id));
                }
            }
            RowId::VpnDropPreshared => self.vpn.drop_preshared = !self.vpn.drop_preshared,
            RowId::VpnSaveEdit(id) => self.vpn_save_edit(id),
            RowId::VpnSave { connect } => self.vpn_save(connect),
            _ => {}
        }
        Ok(())
    }

    /// The system keyboard closed on one of the fields. A wrong value is
    /// kept, and said on its row: it is corrected, not typed again.
    pub(super) fn vpn_typed(&mut self, f: Field, text: String) {
        *self.vpn.field_mut(f) = text.trim().to_string();
    }

    /// Show what a configuration does, or why it can't be used.
    pub(super) fn vpn_review(&mut self, name: String, text: String) {
        match matte_wireguard::parse(&text) {
            Ok(config) => {
                self.vpn.draft = Some(Draft { name, text, config });
                self.open_vpn_page(VpnPage::Review);
            }
            // What to correct in the file: kept on screen (decision 0062).
            Err(e) => self.flash(e, 2),
        }
    }

    fn vpn_save(&mut self, connect: bool) {
        let Some(d) = self.vpn.draft.take() else {
            return;
        };
        let name = d.name.clone();
        let req = NetRequest::VpnImport {
            name: d.name,
            config: d.text,
        };
        self.back_to_vpn_list();
        services::request("netd", req, move |r: Result<NetResponse, String>| {
            later(move |s| match r {
                Ok(NetResponse::VpnAdded { id }) => {
                    s.flash(format!("{name} added"), 0);
                    if connect {
                        // Also at startup, unless another one is chosen.
                        let r = s.store.update(move |s| {
                            s.vpn_active = Some(id.clone());
                            s.vpn_at_startup.get_or_insert_with(|| id.clone());
                        });
                        if let Err(e) = r {
                            s.save_failed(e);
                        }
                    }
                }
                // Already said for the viewer ("Too many VPNs are saved...").
                Ok(NetResponse::Error { message }) => s.toast(message, 2),
                r => {
                    if let Err(e) = r {
                        log::warn!("netd unreachable: {e}");
                    }
                    s.toast("The network service isn't responding. Try again.", 2);
                }
            });
        });
    }

    /// Save what was changed. The page closes once netd took it: refused,
    /// what was typed is still there.
    fn vpn_save_edit(&mut self, id: String) {
        if let Some(f) = self.vpn.wrong_field() {
            return self.flash(format!("{} is missing or wrong", f.label()), 2);
        }
        let changes = self.vpn.changes();
        if changes == VpnChanges::default() {
            return self.vpn_edit_done(&id);
        }
        let req = NetRequest::VpnEdit {
            id: id.clone(),
            changes,
        };
        services::request("netd", req, move |r: Result<NetResponse, String>| {
            later(move |s| match r {
                Ok(NetResponse::Ok) => {
                    s.flash("Changes saved", 0);
                    s.vpn_edit_done(&id);
                }
                // Already said for the viewer ("Too many VPNs are saved...").
                Ok(NetResponse::Error { message }) => s.toast(message, 2),
                r => {
                    if let Err(e) = r {
                        log::warn!("netd unreachable: {e}");
                    }
                    s.toast("The network service isn't responding. Try again.", 2);
                }
            });
        });
    }

    /// Back to the VPN's page, if its fields are still on screen.
    fn vpn_edit_done(&mut self, id: &str) {
        if matches!(self.vpn_page(), Some(VpnPage::Edit(x)) if x == id) {
            self.nav.close_sub_page();
            self.vpn_page_closed();
        }
    }

    pub(super) fn vpn_remove(&mut self, id: String) -> std::io::Result<()> {
        let name = self.vpn_name(&id).unwrap_or_else(|| "VPN".into());
        self.net_request(match id.as_str() {
            TAILSCALE => NetRequest::TailscaleRemove,
            _ => NetRequest::VpnRemove { id: id.clone() },
        });
        self.back_to_vpn_list();
        self.flash(format!("{name} removed"), 1);
        self.store.update(move |s| {
            if s.vpn_active.as_ref() == Some(&id) {
                s.vpn_active = None;
            }
            if s.vpn_at_startup.as_ref() == Some(&id) {
                s.vpn_at_startup = None;
            }
            s.vpn_kill_switch.retain(|x| *x != id);
        })
    }

    /// devd's drives changed.
    pub(super) fn vpn_volumes(&mut self, volumes: Vec<Volume>) {
        self.vpn.volumes = volumes;
        if self.vpn_page() == Some(&VpnPage::Usb) {
            self.vpn_look_for_files();
        }
    }

    fn vpn_look_for_files(&mut self) {
        self.vpn.files = None;
        let volumes = self.vpn.volumes.clone();
        std::thread::spawn(move || {
            let files = find_files(&volumes);
            later(move |s| {
                // Drives that changed meanwhile are being read again.
                if s.vpn.volumes == volumes {
                    s.keep_focus(|s| s.vpn.files = Some(files));
                }
            });
        });
    }
}

/// What a VPN does.
fn details(rows: &mut Rows, p: &VpnProfile) {
    let r = rows.info("Through the VPN", routes_label(&p.routes));
    r.header = "DETAILS".into();
    r.description = "Your local network is always reached directly.".into();
    rows.info("Server", p.endpoint.clone());
    rows.info("Server's public key", p.public_key.clone());
    rows.info("Address in the VPN", p.address.clone());
    rows.info(
        "DNS",
        if p.dns.is_empty() {
            "The network's own".into()
        } else {
            p.dns.join(", ")
        },
    );
    for (label, n) in [
        ("MTU", p.mtu),
        ("Persistent keepalive", p.keepalive),
        ("Listen port", p.listen_port),
    ] {
        // Only what was chosen: Auto says nothing.
        if let Some(n) = n {
            rows.info(label, n.to_string());
        }
    }
    for n in &p.notes {
        let r = rows.info("Not used", "");
        r.tone = tone::WARNING;
        r.description = n.as_str().into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_checked_as_typed() {
        let key = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";
        assert!(Field::PrivateKey.check(key).is_ok());
        assert!(Field::PrivateKey.check(&key[..43]).is_err());
        assert!(Field::Address.check("10.8.0.2/32").is_ok());
        assert!(Field::Address.check("fd00::2/128").is_err());
        assert!(Field::AllowedIps
            .check("10.8.0.0/24, 192.168.1.0/24")
            .is_ok());
        assert!(Field::Endpoint.check("vpn.example.org").is_err());
        assert!(Field::Dns.check("lan").is_err());
        assert!(Field::Mtu.check("1280").is_ok());
        assert!(Field::Mtu.check("100").is_err());
        assert!(Field::Keepalive.check("0").is_err());
        assert!(Field::ListenPort.check("70000").is_err());
        assert!(Field::ALL.iter().all(|f| f.check("").is_ok()));
    }

    #[test]
    fn an_edit_sends_only_what_changed() {
        let key = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";
        let mut ui = VpnUi::default();
        assert_eq!(ui.wrong_field(), Some(Field::PrivateKey), "a new one");
        ui.edit(VpnProfile {
            name: "Home".into(),
            address: "10.8.0.2/32".into(),
            endpoint: "vpn.example.org:51820".into(),
            public_key: key.into(),
            preshared_key: true,
            routes: vec!["10.8.0.0/24".into(), "10.9.0.0/24".into()],
            server_routes: vec!["10.8.0.0/24".into()],
            ..Default::default()
        });
        assert_eq!(ui.wrong_field(), None, "its keys needn't be typed again");
        assert_eq!(ui.changes(), VpnChanges::default());
        *ui.field_mut(Field::Dns) = "10.8.0.1".into();
        ui.drop_preshared = true;
        *ui.field_mut(Field::Mtu) = "1280".into();
        let want = VpnChanges {
            dns: Some("10.8.0.1".into()),
            preshared_key: Some(String::new()),
            mtu: Some("1280".into()),
            ..Default::default()
        };
        assert_eq!(ui.changes(), want);
        ui.field_mut(Field::Endpoint).clear();
        assert_eq!(ui.wrong_field(), Some(Field::Endpoint));
        ui.clear_fields();
        assert_eq!(ui.changes(), VpnChanges::default());
    }

    #[test]
    fn speed_is_between_two_readings_of_one_tunnel() {
        let s = |received, sent| VpnStats {
            id: "a".into(),
            received,
            sent,
            ..Default::default()
        };
        let t = Instant::now();
        let mut r = Readings::default();
        r.add(s(1000, 10), t);
        assert_eq!(r.speed, None);
        r.add(s(5000, 30), t + Duration::from_secs(2));
        assert_eq!(r.speed, Some((2000.0, 10.0)));
        r.add(s(100, 1), t + Duration::from_secs(4));
        assert_eq!(r.speed, None, "the tunnel was made again");
    }

    #[test]
    fn statistics_in_words() {
        assert_eq!(bytes_label(999), "999 B");
        assert_eq!(bytes_label(1_500), "1.5 KB");
        assert_eq!(bytes_label(4_818_125_000), "4.82 GB");
        assert_eq!(speed_label(3_062_500.0), "24.5 Mbit/s");
        assert_eq!(speed_label(1_000.0), "8 kbit/s");
        assert_eq!(time_label(59), "59 s");
        assert_eq!(time_label(7_530), "2 h 05 min");
        assert_eq!(time_label(90_000), "1 d 1 h");
    }

    #[test]
    fn long_route_lists_are_cut() {
        let r = |v: &[&str]| routes_label(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(r(&["a", "b", "c"]), "a, b, c");
        assert_eq!(r(&["a", "b", "c", "d", "e"]), "a, b, c and 2 more");
        assert_eq!(r(&["10.0.0.0/8", "0.0.0.0/0"]), "Everything");
    }

    #[test]
    fn finds_configurations_on_drives() {
        let d = std::env::temp_dir().join(format!("matte-vpn-usb-{}", std::process::id()));
        std::fs::create_dir_all(d.join("wireguard")).unwrap();
        for f in [
            "home.conf",
            "._home.conf",
            "film.mkv",
            "wireguard/Work.CONF",
        ] {
            std::fs::write(d.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink("/etc/passwd", d.join("link.conf")).unwrap();
        let v = |state| Volume {
            id: "sda1".into(),
            label: Some("KEYS".into()),
            fstype: "vfat".into(),
            format: "FAT32".into(),
            size_bytes: 0,
            state,
            optical: false,
        };
        let mounted = v(VolumeState::Mounted {
            path: d.to_string_lossy().into_owned(),
            read_only: true,
            free_bytes: 0,
        });
        let names: Vec<String> = find_files(&[mounted, v(VolumeState::Unsupported)])
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(names, ["Work", "home"]);
        std::fs::write(
            d.join("big.conf"),
            vec![b'#'; matte_wireguard::MAX_BYTES * 2],
        )
        .unwrap();
        let big = read_file(&d.join("big.conf")).unwrap();
        assert!(matte_wireguard::parse(&big).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
