//! The rows of every page, and what activating one does.

mod devices;
mod display;
mod network;
mod setup;
mod sound;
mod system;

use super::*;
use matte_app::TextLayout;
use matte_settings::{batteries, zones};

pub(super) const CATEGORIES: [(&str, &str); CAT_COUNT] = [
    ("Network & internet", "wifi"),
    ("Display", "monitor"),
    ("Sound", "volume"),
    ("Remotes & devices", "remote"),
    ("Accessibility", "accessibility"),
    ("Apps", "grid"),
    ("System", "info"),
    ("Storage", "storage"),
    ("Diagnostics", "activity"),
];

/// What OK on a settings row does.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum RowId {
    Info,
    /// Opens the Choice screen for this setting.
    Choice(ChoiceKind),
    ReduceMotion,
    /// What music is, and its lyrics, looked up on the internet or not.
    MusicLookup,
    LyricsLookup,
    ShowUiFps,
    ShowSystemStats,
    ShowErrorDetails,
    /// The Wi-Fi switch.
    WifiEnabled,
    /// The Bluetooth switch.
    BtEnabled,
    TakeOverInput,
    /// Display: refresh rate multiples over the video's own (decision 0004).
    PreferRefreshMultiples,
    FollowTvStandby,
    /// Opens Display > Advanced.
    DisplayAdvanced,
    /// Whether the box updates on its own (decision 0054).
    AutomaticUpdates,
    /// A codec (FFmpeg's name) the CPU may decode, or not, while software
    /// video decoding is Partially allowed (decision 0063).
    SoftwareCodec(String),
    Resolution,
    RefreshRate,
    /// Opens this device's settings page.
    AudioDevice(String),
    DevicePassthrough(String),
    DeviceForget,
    /// Disables the open audio device, or uses it again.
    DeviceEnabled,
    /// Sound: opens Disabled devices.
    DisabledDevices,
    /// The open audio device's name: opens the keyboard.
    DeviceRename,
    WifiNetwork(String),
    WifiScan,
    /// A saved VPN (its id): opens its page.
    Vpn(String),
    /// Opens Add a VPN.
    VpnAdd,
    /// On it: one of the ways to add one.
    VpnOpen(vpn::VpnPage),
    /// Uses this VPN, or stops using it.
    VpnSwitch(String),
    /// Uses it each time the box starts, or not.
    VpnAtStartup(String),
    /// A configuration on a USB drive: reads it.
    VpnFile(std::path::PathBuf),
    /// A field to type.
    VpnField(vpn::Field),
    /// The fields are typed: shows what they do.
    VpnTyped,
    /// Its kill switch, on or off.
    VpnKillSwitch(String),
    /// On a saved one's page: opens its fields.
    VpnEdit(String),
    /// On them: no preshared key any more, or the one it has after all.
    VpnDropPreshared,
    /// Saves what was changed.
    VpnSaveEdit(String),
    /// Saves the one shown.
    VpnSave {
        connect: bool,
    },
    /// One of Tailscale's own rows.
    Tailscale(crate::tailscale::TailscaleAction),
    /// A paired Bluetooth device (its address): opens its page.
    BtDevice(String),
    /// On the open device's page.
    BtAutoConnect,
    /// One of its profiles, on or off.
    BtProfile(BtProfile),
    BtConnect,
    BtDisconnect,
    BtForget,
    /// Opens Pair a new device.
    BtPairPage,
    /// A device found by the scan: pairs it.
    BtPair(String),
    BtScan,
    RestartService(String),
    /// The debug bridge's switch (decision 0065).
    DebugBridge,
    /// A computer allowed always (its fingerprint): OK forgets it.
    BridgeForget(String),
    /// Look for an update now.
    UpdateCheck,
    /// Restart into the update that is ready.
    UpdateRestart,
    Restart,
    Poweroff,
    /// Opens a page of System.
    System(SystemPage),
    /// A name for the box (`None`: one to type): uses it.
    DeviceName(Option<String>),
    /// A time zone (`None`: UTC): uses it.
    Zone(Option<String>),
    /// On it: the time server to type.
    TimeServer,
    /// Under a link (its interface name): its DNS servers to type.
    Dns(String),
    /// An app in Settings > Apps (its id): opens its page.
    App(String),
    /// On an app's page: empties its cache.
    AppClearCache,
    /// On an app's page: empties its local storage (a second OK does).
    AppClearLocal,
    /// On a sandboxed app's page: back to the version before.
    AppRollBack,
    /// On a sandboxed app's page: uninstalls it, with its data (a second
    /// OK does; decision 0060).
    AppUninstall,
    /// Setup's Continue: the next step (decision 0045).
    SetupNext,
}

/// A Bluetooth device's icon, by what it is.
fn bt_device_icon(d: &BtDevice, ui: &SettingsWindow) -> SharedString {
    icon(
        match d.kind {
            BtDeviceKind::Controller => "gamepad",
            BtDeviceKind::Headphones => "headphones",
            BtDeviceKind::Speaker => "volume",
            BtDeviceKind::Keyboard => "keyboard",
            BtDeviceKind::Mouse => "mouse",
            BtDeviceKind::Remote => "remote",
            _ => "bluetooth",
        },
        ui,
    )
}

/// What a Bluetooth codec is, for the Codec choice.
pub(super) fn codec_description(codec: &str) -> &'static str {
    match codec.to_ascii_lowercase().as_str() {
        "sbc" => "Every device takes it. Most delay, lowest quality.",
        "aac" => "Apple's headphones and many others. Better than SBC at the same rate.",
        "aptx" => "Qualcomm-based headphones. Close to CD quality, less delay than SBC.",
        "aptx-hd" => "aptX at 24 bits, for headphones that take it.",
        "ldac" => "Sony's, up to 990 kbps.",
        "faststream" => "Low delay (some gaming headsets), about SBC's quality.",
        "opus" => "Opus, for the few devices that take it.",
        _ => "A codec this device and the box both take.",
    }
}

pub(super) fn surround_description(m: SurroundMode) -> &'static str {
    match m {
        SurroundMode::Auto => "Passes through what it decodes.",
        SurroundMode::Pcm => {
            "Decodes everything here and sends multichannel PCM. Never a bitstream."
        }
        SurroundMode::Stereo => "Decodes everything to two channels.",
    }
}

/// The update channels, in the Choice screen's order (decision 0054).
pub(super) const UPDATE_CHANNELS: [matte_api::update::Channel; 3] = [
    matte_api::update::Channel::Stable,
    matte_api::update::Channel::Beta,
    matte_api::update::Channel::Nightly,
];

pub(super) fn update_channel_label(c: matte_api::update::Channel) -> &'static str {
    use matte_api::update::Channel;
    match c {
        Channel::Stable => "Stable",
        Channel::Beta => "Beta",
        Channel::Nightly => "Nightly",
    }
}

pub(super) fn update_channel_description(c: matte_api::update::Channel) -> &'static str {
    use matte_api::update::Channel;
    match c {
        Channel::Stable => "Tested releases.",
        Channel::Beta => "Release candidates, a few weeks early.",
        Channel::Nightly => "Built every night. May break.",
    }
}

/// What a software video decoding mode does; `no_software`: the codecs
/// Partially allowed keeps from the CPU.
pub(super) fn software_decoding_description(m: SoftwareDecoding, no_software: &[String]) -> String {
    match m {
        SoftwareDecoding::Allowed => {
            "The processor decodes what the hardware can't. It may stutter.".into()
        }
        SoftwareDecoding::Partial if no_software.is_empty() => {
            "The processor decodes what the hardware can't.".into()
        }
        SoftwareDecoding::Partial => {
            let labels: Vec<String> = no_software
                .iter()
                .map(|c| matte_policy::codec_label(c))
                .collect();
            format!("Not {}: too much for the processor.", and_list(&labels))
        }
        SoftwareDecoding::Disallowed => "Only video the hardware decodes plays.".into(),
    }
}

/// "A", "A and B", "A, B and C".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The board's video decoder policy (video-decoders.toml); None if it
/// can't be read.
fn video_decoder_policy() -> Option<matte_policy::VideoDecoderPolicy> {
    matte_policy::VideoDecoderPolicy::load()
        .map_err(|e| log::warn!("video decoders: {e}"))
        .ok()
}

impl Settings {
    /// The codecs the CPU doesn't decode while software video decoding is
    /// Partially allowed (decision 0063), and whether the board lets the
    /// viewer change them.
    pub(super) fn no_software(&self) -> (Vec<String>, bool) {
        let s = self.store.get();
        match video_decoder_policy() {
            Some(p) => (
                p.no_software_in_effect(s.no_software_codecs.as_deref())
                    .to_vec(),
                p.viewer_sets_no_software,
            ),
            None => (Vec::new(), false),
        }
    }
}

pub(super) fn tone_mapping_description(t: ToneMapping) -> &'static str {
    match t {
        ToneMapping::Natural => "As mastered, highlights rolled off.",
        ToneMapping::Bright => "Brighter, for a bright room.",
        ToneMapping::Filmic => "A film-like curve for HDR video: deeper shadows, soft highlights.",
        ToneMapping::Reference => "Exact, highlights clipped.",
    }
}

/// A PCM setting as it applies to a device: the saved value if the device
/// takes it, else Auto (0).
pub(super) fn pcm_effective(saved: u32, choices: &[u32]) -> u32 {
    if choices.contains(&saved) {
        saved
    } else {
        0
    }
}

pub(super) fn pcm_rate_label(r: u32) -> String {
    if r == 0 {
        "Auto".into()
    } else {
        matte_settings::labels::rate(r)
    }
}

pub(super) fn pcm_bits_label(b: u32) -> String {
    if b == 0 {
        "Auto".into()
    } else {
        format!("{b}-bit")
    }
}

pub(super) fn pcm_channels_label(c: u32) -> String {
    if c == 0 {
        "Auto".into()
    } else {
        matte_settings::labels::channels(c)
    }
}

pub(super) fn pcm_rate_description(r: u32) -> String {
    match r {
        0 => "The content's own rate where the device takes it, else 48 kHz.".into(),
        r => format!(
            "Everything is resampled to {}.",
            matte_settings::labels::rate(r)
        ),
    }
}

pub(super) fn pcm_bits_description(b: u32) -> String {
    match b {
        0 => "24-bit for high-resolution and decoded surround sound, 16-bit for 16-bit content."
            .into(),
        16 => "Finer sound is dithered down to 16 bits.".into(),
        b => format!("Sent with {b} bits. 16-bit content is padded, without loss."),
    }
}

pub(super) fn delay_label(ms: i32) -> String {
    match ms {
        0 => "0 ms".into(),
        ms if ms > 0 => format!("+{ms} ms"),
        ms => format!("−{} ms", -ms),
    }
}

/// How a settings row looks and what OK does on it (ListRow's `kind`).
pub(super) mod kind {
    /// Opens something (a chevron).
    pub const NAV: i32 = 0;
    /// An on/off switch.
    pub const SWITCH: i32 = 1;
    /// A value, nothing to do.
    pub const INFO: i32 = 2;
    /// Does something (a chevron, no value).
    pub const ACTION: i32 = 3;
    /// A larger card with an icon (network interfaces).
    pub const CARD: i32 = 4;
}

/// Colour of a row's value (ListRow's `tone`).
pub(super) mod tone {
    pub const NORMAL: i32 = 0;
    pub const SUCCESS: i32 = 1;
    pub const WARNING: i32 = 2;
    pub const DANGER: i32 = 3;
}

/// A category's rows being built, each with what OK does on it.
#[derive(Default)]
pub(super) struct Rows {
    rows: Vec<SettingRow>,
    ids: Vec<RowId>,
}

impl Rows {
    /// A row OK acts on (`kind::NAV` unless changed).
    pub(super) fn push(
        &mut self,
        id: RowId,
        label: &str,
        value: impl Into<String>,
    ) -> &mut SettingRow {
        self.rows.push(SettingRow {
            label: label.into(),
            value: value.into().into(),
            kind: kind::NAV,
            ..Default::default()
        });
        self.ids.push(id);
        self.rows.last_mut().unwrap()
    }

    /// A row that only shows a value.
    pub(super) fn info(&mut self, label: &str, value: impl Into<String>) -> &mut SettingRow {
        let r = self.push(RowId::Info, label, value);
        r.kind = kind::INFO;
        r
    }

    pub(super) fn finish(self) -> (Vec<SettingRow>, Vec<RowId>) {
        (self.rows, self.ids)
    }
}

impl Settings {
    pub(super) fn activate_row(&mut self, row: usize) {
        if self.nav.settings_cat == CAT_SEARCH {
            return self.open_search_result(row);
        }
        let Some(id) = self.rows.get(row).cloned() else {
            return;
        };
        let res = match id {
            RowId::Info => Ok(()),
            RowId::Choice(kind) => {
                self.open_choice(kind);
                Ok(())
            }
            RowId::AudioDevice(id) => {
                self.audio_page = Some(id.clone());
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::DevicePassthrough(fmt) => {
                let Some(id) = self.audio_page.clone() else {
                    return;
                };
                if self.store.get().audio_device(&id).surround != SurroundMode::Auto {
                    self.flash("Passthrough needs Surround sound set to Auto", 1);
                    Ok(())
                } else {
                    self.update_audio_device(move |d| {
                        if let Some(i) = d.passthrough_off.iter().position(|f| f == &fmt) {
                            d.passthrough_off.remove(i);
                        } else {
                            d.passthrough_off.push(fmt.clone());
                        }
                    })
                }
            }
            RowId::DeviceEnabled => {
                let Some(id) = self.audio_page.clone() else {
                    return;
                };
                let disable = !self.store.get().audio_device_disabled(&id);
                let reported = self.audio_reported_name(&id);
                let name = self.store.get().audio_name(&id, &reported);
                let r = self.store.update(move |s| {
                    let mut d = s.audio_device(&id);
                    // Named, to be listed while unplugged.
                    if d.name.is_empty() {
                        d.name = reported.clone();
                    }
                    d.disabled = disable;
                    s.audio_devices.insert(id.clone(), d);
                    // Chosen as the output: Auto takes over.
                    if disable && s.audio_output.as_ref() == Some(&id) {
                        s.audio_output = None;
                    }
                });
                if disable {
                    self.flash(format!("{name} disabled"), 1);
                }
                r
            }
            RowId::DisabledDevices => {
                self.disabled_page = true;
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::DeviceRename => {
                let Some(id) = self.audio_page.clone() else {
                    return;
                };
                let reported = self.audio_reported_name(&id);
                let given = self.store.get().audio_device(&id).display_name;
                let request = TextRequest {
                    title: "Name".into(),
                    subtitle: format!("for {reported}"),
                    initial: given.unwrap_or_default(),
                    max_len: crate::MAX_NAME,
                    done_label: "Save".into(),
                    empty_hint: format!("Empty: called {reported} again"),
                    ..Default::default()
                };
                self.ask_text(request, TextFor::AudioName { id, reported });
                Ok(())
            }
            RowId::DeviceForget => {
                let Some(id) = self.audio_page.take() else {
                    return;
                };
                let name = self.store.get().audio_name(&id, "");
                let r = self.store.update(move |s| {
                    s.audio_devices.remove(&id);
                    if s.audio_output.as_ref() == Some(&id) {
                        s.audio_output = None;
                    }
                });
                self.nav.close_sub_page();
                self.flash(format!("{name} forgotten"), 1);
                r
            }
            // btd applies it at its next poll (within a second).
            RowId::BtAutoConnect => {
                let Some(address) = self.bt_page_device() else {
                    return;
                };
                self.store.update(move |s| {
                    let off = &mut s.bt_auto_connect_off;
                    match off.iter().position(|a| *a == address) {
                        Some(i) => {
                            off.remove(i);
                        }
                        None => off.push(address.clone()),
                    }
                })
            }
            RowId::BtProfile(p) => {
                let Some(address) = self.bt_page_device() else {
                    return;
                };
                self.store.update(move |s| {
                    let off = s.bt_profiles_off.entry(address.clone()).or_default();
                    match off.iter().position(|x| x == p.as_str()) {
                        Some(i) => {
                            off.remove(i);
                        }
                        None => off.push(p.as_str().into()),
                    }
                    if off.is_empty() {
                        s.bt_profiles_off.remove(&address);
                    }
                })
            }
            RowId::BtConnect => {
                let Some(address) = self.bt_page_device() else {
                    return;
                };
                self.bt_request(BtRequest::Connect { address });
                Ok(())
            }
            RowId::BtDisconnect => {
                let Some(address) = self.bt_page_device() else {
                    return;
                };
                self.bt_request(BtRequest::Disconnect { address });
                Ok(())
            }
            RowId::BtForget => {
                let Some(address) = self.bt_page_device() else {
                    return;
                };
                self.bt_page = None;
                let name = self
                    .bt_device(&address)
                    .map(|d| d.name.clone())
                    .unwrap_or(address.clone());
                self.bt_request(BtRequest::Forget {
                    address: address.clone(),
                });
                self.nav.close_sub_page();
                self.flash(format!("{name} forgotten"), 1);
                self.store
                    .update(move |s| s.bt_auto_connect_off.retain(|a| *a != address))
            }
            RowId::ReduceMotion => self
                .store
                .update(move |s| s.reduce_motion = !s.reduce_motion),
            RowId::MusicLookup => self
                .store
                .update(|s| s.music_lookup_online = !s.music_lookup_online),
            RowId::LyricsLookup => self
                .store
                .update(|s| s.lyrics_lookup_online = !s.lyrics_lookup_online),
            RowId::ShowUiFps => self.store.update(|s| s.show_ui_fps = !s.show_ui_fps),
            RowId::ShowSystemStats => self
                .store
                .update(|s| s.show_system_stats = !s.show_system_stats),
            RowId::ShowErrorDetails => self
                .store
                .update(|s| s.show_error_details = !s.show_error_details),
            // netd applies it at its next poll (within a second).
            RowId::WifiEnabled => {
                // The viewer's choice: setup leaves it alone from now on.
                self.setup_wifi_decided = true;
                self.store.update(move |s| s.wifi_enabled = !s.wifi_enabled)
            }
            // btd applies it at its next poll (within a second).
            RowId::BtEnabled => self
                .store
                .update(move |s| s.bluetooth_enabled = !s.bluetooth_enabled),
            RowId::PreferRefreshMultiples
                if self.effective_frame_rate_matching() == FrameRateMatching::Off =>
            {
                self.flash("Turn on Match content frame rate first", 2);
                Ok(())
            }
            RowId::PreferRefreshMultiples => self
                .store
                .update(move |s| s.prefer_refresh_multiples = !s.prefer_refresh_multiples),
            RowId::TakeOverInput => self
                .store
                .update(move |s| s.cec_take_over_input = !s.cec_take_over_input),
            RowId::FollowTvStandby => self
                .store
                .update(move |s| s.cec_follow_tv_standby = !s.cec_follow_tv_standby),
            // updated reads it at its next check (within a minute).
            RowId::AutomaticUpdates => self
                .store
                .update(move |s| s.automatic_updates = !s.automatic_updates),
            RowId::SoftwareCodec(codec) => {
                // The list in effect (the board's, until the viewer has
                // one of their own), with this codec switched.
                let (mut off, _) = self.no_software();
                match off.iter().position(|c| *c == codec) {
                    Some(i) => {
                        off.remove(i);
                    }
                    None => off.push(codec),
                }
                // In the order the page lists them.
                off.sort_by_key(|c| {
                    matte_policy::SOFTWARE_CODECS
                        .iter()
                        .position(|(name, _)| name == c)
                });
                self.store
                    .update(move |s| s.no_software_codecs = Some(off.clone()))
            }
            RowId::WifiNetwork(ssid) => {
                self.wifi_pick(&ssid);
                Ok(())
            }
            RowId::WifiScan => {
                self.net_request(NetRequest::WifiScan);
                Ok(())
            }
            id @ (RowId::Vpn(_)
            | RowId::VpnAdd
            | RowId::VpnOpen(_)
            | RowId::VpnSwitch(_)
            | RowId::VpnAtStartup(_)
            | RowId::VpnKillSwitch(_)
            | RowId::VpnFile(_)
            | RowId::VpnField(_)
            | RowId::VpnTyped
            | RowId::VpnEdit(_)
            | RowId::VpnDropPreshared
            | RowId::VpnSaveEdit(_)
            | RowId::VpnSave { .. }) => self.vpn_activate(id),
            RowId::Tailscale(a) => self.tailscale_activate(a),
            RowId::DisplayAdvanced => {
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::BtDevice(address) => {
                self.bt_page = Some(BtPage::Device(address));
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::System(page) => {
                self.system_pages.truncate(self.nav.sub_depth());
                self.system_pages.push(page);
                self.nav.open_sub_page();
                // On the zone or name in use, or the way to it.
                let ids = self.build_rows(CAT_SYSTEM).2;
                let zone = self.store.get().time_zone.clone();
                let region = zone.as_deref().and_then(|z| z.split('/').next());
                let name = self.store.get().device_name().to_string();
                if let Some(i) = ids.iter().position(|id| match id {
                    RowId::Zone(z) => *z == zone,
                    RowId::DeviceName(n) => n.as_deref() == Some(&name),
                    RowId::System(SystemPage::Region(r)) => Some(r.as_str()) == region,
                    _ => false,
                }) {
                    self.nav.settings_row = i;
                }
                Ok(())
            }
            RowId::Zone(zone) => {
                // Chosen: back to System.
                while self.nav.sub_depth() > 0 {
                    self.nav.close_sub_page();
                }
                let r = self.store.update(move |s| s.time_zone = zone.clone());
                if r.is_ok() {
                    self.setup_answered();
                }
                r
            }
            RowId::DeviceName(Some(name)) => {
                self.name_chosen(name);
                Ok(())
            }
            RowId::DeviceName(None) => {
                let request = TextRequest {
                    title: "Name".into(),
                    subtitle: "What phones, apps and the router call this box".into(),
                    initial: self.store.get().device_name().into(),
                    max_len: matte_settings::MAX_DEVICE_NAME as u32,
                    min_len: 1,
                    done_label: "Save".into(),
                    ..Default::default()
                };
                self.ask_text(request, TextFor::DeviceName);
                Ok(())
            }
            RowId::TimeServer => {
                let request = TextRequest {
                    title: "Time server".into(),
                    subtitle: "A name or an IPv4 address, with its port if it isn't 123".into(),
                    initial: self.store.get().time_server.clone().unwrap_or_default(),
                    max_len: 260,
                    done_label: "Save".into(),
                    empty_hint: "Empty: Auto".into(),
                    layout: TextLayout::Address,
                    ..Default::default()
                };
                self.ask_text(request, TextFor::TimeServer);
                Ok(())
            }
            RowId::Dns(link) => {
                let initial = self
                    .store
                    .get()
                    .dns_servers
                    .get(&link)
                    .map(|s| s.join(", "))
                    .unwrap_or_default();
                let request = TextRequest {
                    title: "DNS servers".into(),
                    subtitle: "One or two IPv4 or IPv6 addresses, separated by a comma".into(),
                    initial,
                    max_len: 100,
                    done_label: "Save".into(),
                    empty_hint: "Empty: Automatic".into(),
                    layout: TextLayout::Address,
                    ..Default::default()
                };
                self.ask_text(request, TextFor::Dns(link));
                Ok(())
            }
            RowId::BtPairPage => {
                self.bt_page = Some(BtPage::Pair);
                self.nav.open_sub_page();
                Ok(())
            }
            RowId::BtPair(address) => {
                let name = self
                    .bt_device(&address)
                    .map(|d| d.name.clone())
                    .unwrap_or(address.clone());
                self.bt_request(BtRequest::Pair { address });
                self.flash(format!("Pairing with {name}…"), 1);
                Ok(())
            }
            RowId::BtScan => {
                self.bt_scan = Some(Instant::now());
                self.bt_request(BtRequest::Scan { on: true });
                Ok(())
            }
            RowId::Resolution | RowId::RefreshRate => {
                if self.display().is_none() {
                    self.flash("Display settings aren't available here", 1);
                } else if id == RowId::Resolution {
                    self.open_choice(ChoiceKind::Resolution);
                } else {
                    self.open_choice(ChoiceKind::RefreshRate);
                }
                Ok(())
            }
            RowId::DebugBridge => self
                .store
                .update(move |s| s.debug_bridge = !s.debug_bridge),
            RowId::BridgeForget(fingerprint) => {
                let name = self
                    .bridge
                    .as_ref()
                    .and_then(|b| b.computers.iter().find(|c| c.fingerprint == fingerprint))
                    .map(|c| c.name.clone())
                    .unwrap_or_default();
                self.request(
                    "bridged",
                    BridgeRequest::Forget {
                        fingerprint: fingerprint.clone(),
                    },
                    |r| match r {
                        Ok(BridgeResponse::Error { message }) => Some((message, 2)),
                        Err(e) => Some((format!("The debug bridge isn't responding ({e})."), 2)),
                        Ok(_) => None,
                    },
                );
                self.flash(format!("{name} forgotten: asked again next time"), 1);
                Ok(())
            }
            RowId::RestartService(name) => {
                self.init_request(InitRequest::Restart {
                    service: name.clone(),
                });
                self.flash(format!("Restarting {name}"), 1);
                Ok(())
            }
            RowId::UpdateCheck => {
                crate::services::update_call(matte_api::update::CHECK, matte_api::Empty {});
                Ok(())
            }
            RowId::UpdateRestart => {
                crate::services::update_call(matte_api::update::REBOOT, matte_api::Empty {});
                self.flash("Restarting", 1);
                Ok(())
            }
            // The shell's power menu, on that choice: the viewer confirms.
            RowId::Restart => {
                self.app.system(SystemRequest::PowerMenu {
                    focus: matte_app::PowerAction::Restart,
                });
                Ok(())
            }
            RowId::Poweroff => {
                self.app.system(SystemRequest::PowerMenu {
                    focus: matte_app::PowerAction::PowerOff,
                });
                Ok(())
            }
            RowId::App(id) => {
                self.open_app_page(id);
                Ok(())
            }
            RowId::AppClearCache => {
                self.clear_app(crate::app_page::Clear::Cache);
                Ok(())
            }
            RowId::AppRollBack => {
                self.roll_back_app();
                Ok(())
            }
            RowId::SetupNext => {
                self.setup_next();
                Ok(())
            }
            // The first OK: the row asks for another (see `action`).
            r @ (RowId::AppClearLocal | RowId::AppUninstall) => {
                self.armed = self.app_sub_page().map(|app| (r, app));
                Ok(())
            }
        };
        if let Err(e) = res {
            self.save_failed(e);
        }
    }

    // ------------------------------------------------------------ rows ----

    /// Title, rows and row actions of the page on screen: a setup step's
    /// own, else the open category's.
    pub(super) fn page_rows(&self) -> (String, Vec<SettingRow>, Vec<RowId>) {
        match self.setup {
            Some(step) if self.nav.sub_depth() == 0 => self.setup_rows(step),
            _ => self.build_rows(self.nav.settings_cat),
        }
    }

    /// Title, rows and row actions for a category.
    pub(super) fn build_rows(&self, cat: usize) -> (String, Vec<SettingRow>, Vec<RowId>) {
        if cat == CAT_SEARCH {
            return self.search_rows();
        }
        let title = match (
            self.sub_page_device().filter(|_| cat == CAT_SOUND),
            self.bt_sub_page().filter(|_| cat == CAT_DEVICES),
        ) {
            (Some(id), _) => self.store.get().audio_name(&id, ""),
            (_, Some(BtPage::Device(address))) => self
                .bt_device(&address)
                .map(|d| d.name.clone())
                .unwrap_or(address),
            (_, Some(BtPage::Pair)) => "Pair a new device".into(),
            _ if cat == CAT_SYSTEM && self.system_page().is_some() => match self.system_page() {
                Some(SystemPage::Region(r)) => r,
                Some(SystemPage::Zones) => "Time zone".into(),
                Some(SystemPage::Name) => "Name".into(),
                _ => "Advanced".into(),
            },
            _ if matches!(cat, CAT_APPS | CAT_STORAGE) && self.app_sub_page().is_some() => self
                .app_sub_page()
                .and_then(|id| {
                    self.apps
                        .iter()
                        .find(|a| a.id == id)
                        .map(|a| a.name.clone())
                })
                .unwrap_or_default(),
            _ if cat == CAT_NETWORK && self.vpn_page().is_some() => {
                self.vpn_title(self.vpn_page().expect("open"))
            }
            _ if cat == CAT_DISPLAY && self.display_advanced_open() => "Advanced".into(),
            _ if cat == CAT_SOUND && self.disabled_list_open() => "Disabled devices".into(),
            _ => CATEGORIES[cat].0.to_string(),
        };
        let Some(ui) = self.ui.upgrade() else {
            return (title, vec![], vec![]);
        };
        let (rows, ids) = match cat {
            CAT_NETWORK => match self.vpn_page() {
                Some(p) => self.vpn_rows(p, &ui),
                None => self.net_rows(&ui),
            },
            CAT_DISPLAY if self.display_advanced_open() => self.display_advanced_rows(),
            CAT_DISPLAY => self.display_rows(),
            CAT_SOUND => match self.sub_page_device() {
                Some(id) => self.audio_device_rows(&id),
                None if self.disabled_list_open() => self.disabled_rows(&ui),
                None => self.sound_rows(&ui),
            },
            CAT_DEVICES => match self.bt_sub_page() {
                Some(BtPage::Device(address)) => self.bt_device_rows(&address),
                Some(BtPage::Pair) => self.bt_pair_rows(&ui),
                None => self.devices_rows(&ui),
            },
            CAT_ACCESSIBILITY => {
                let mut rows = Rows::default();
                // Subtitles (decision 0050); the sample shows above Size.
                let s = self.store.get();
                let (size, colour, background) = (
                    s.subtitle_size.label(),
                    s.subtitle_colour.label(),
                    s.subtitle_background.label(),
                );
                let r = rows.push(RowId::Choice(ChoiceKind::SubtitleSize), "Size", size);
                r.header = "SUBTITLES".into();
                rows.push(
                    RowId::Choice(ChoiceKind::SubtitleColour),
                    "Text colour",
                    colour,
                );
                let r = rows.push(
                    RowId::Choice(ChoiceKind::SubtitleBackground),
                    "Background",
                    background,
                );
                r.description = "From the next title. Not disc subtitles.".into();
                let r = rows.push(
                    RowId::Choice(ChoiceKind::SubtitleHdrBrightness),
                    "Brightness in HDR",
                    s.subtitle_hdr_brightness.label(),
                );
                r.description = "Every subtitle, while the TV is in HDR.".into();
                let r = rows.push(RowId::ReduceMotion, "Reduce motion", "");
                r.header = "MOTION".into();
                r.kind = kind::SWITCH;
                r.on = self.store.get().reduce_motion;
                r.description = "Crossfades only: no scaling or sliding.".into();
                rows.finish()
            }
            CAT_DIAGNOSTICS => {
                let display = self.display();
                let mut rows = Rows::default();
                let r = rows.push(RowId::ShowUiFps, "Show UI frame rate", "");
                r.kind = kind::SWITCH;
                r.on = self.store.get().show_ui_fps;
                r.description = "Frames per second, on screen.".into();
                let r = rows.push(RowId::ShowSystemStats, "Show system stats", "");
                r.kind = kind::SWITCH;
                r.on = self.store.get().show_system_stats;
                r.description = "CPU, memory, load, temperature.".into();
                let r = rows.push(RowId::ShowErrorDetails, "Show error details", "");
                r.kind = kind::SWITCH;
                r.on = self.store.get().show_error_details;
                r.description = "Why something failed, in technical terms: for developers.".into();
                self.bridge_rows(&mut rows);
                let lines = crate::diagnostics::display_lines(display.as_deref())
                    .into_iter()
                    .chain(crate::diagnostics::decoder_lines(self.decoders.as_deref()))
                    .chain(crate::diagnostics::audio_lines(self.audio.as_ref()))
                    .chain(crate::diagnostics::bt_lines(self.bt.as_ref()))
                    .chain(crate::diagnostics::battery_lines(&self.all_batteries()));
                for l in lines {
                    let r = rows.info(&l.label, l.value);
                    r.header = l.header.into();
                    r.description = l.description.into();
                    r.tone = l.tone;
                }
                self.service_rows(&mut rows);
                rows.finish()
            }
            CAT_SYSTEM => match self.system_page() {
                Some(SystemPage::Advanced) => self.advanced_rows(),
                Some(SystemPage::Updates) => self.update_rows(),
                Some(SystemPage::Zones) => self.zone_rows(None),
                Some(SystemPage::Region(r)) => self.zone_rows(Some(&r)),
                Some(SystemPage::Name) => self.name_rows(),
                None => self.system_rows(),
            },
            CAT_APPS => match self.app_sub_page() {
                Some(id) => self.app_page_rows(&id),
                None => self.app_rows(&ui),
            },
            CAT_STORAGE => match self.app_sub_page() {
                Some(id) => self.app_page_rows(&id),
                None => self.storage_rows(&ui),
            },
            _ => (vec![], vec![]),
        };
        (title, rows, ids)
    }
}
