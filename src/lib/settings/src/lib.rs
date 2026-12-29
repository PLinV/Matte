//! Persistent user settings.
//!
//! Stored as TOML on the writable data partition (`/data/settings.toml`, or
//! `$MATTE_DATA_DIR/settings.toml`). Every field has an explicit default in
//! `Default for Settings` below: that function is the single place where the
//! out-of-the-box behaviour of the device is decided.
//!
//! Writes are atomic (write to a temp file, fsync, rename) so a power cut
//! never leaves a half-written file.

pub mod batteries;
mod choices;
pub mod errors;
pub mod labels;
mod network;
pub mod outputs;
mod store;
pub mod zones;

#[cfg(test)]
mod tests;

pub use choices::*;
pub use errors::{error_details, failure, reason_or, why};
pub use network::*;
pub use store::*;

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Settings of one audio output device (a TV, an AV receiver, a USB
/// headset), remembered across unplugging: switching between devices
/// switches settings. Keyed in [`Settings::audio_devices`] by the device's
/// identity as audiod reports it (`AudioOutput::id`), not by the port it is
/// plugged into.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioDevice {
    /// Name it last reported, to list it while unplugged.
    pub name: String,
    /// The name the user gave it, shown instead of `name` (None: its own).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub surround: SurroundMode,
    /// Compressed formats the user turned off for passthrough on this
    /// device (policy names: ac3, eac3, dts, truehd, dtshd-ma). Everything
    /// the device and audio-formats.toml allow is on otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub passthrough_off: Vec<String>,
    /// Audio delay (lip sync) in milliseconds; positive plays sound later.
    pub delay_ms: i32,
    /// PCM sent when sound is decoded here: sample rate (Hz), sample size
    /// (bits) and channels. 0 = Auto: the content's rate where the device
    /// takes it, 24 bits for anything finer than 16, as many channels as
    /// the content and the device have. A value the device doesn't take
    /// (it changed, another one has its identity) counts as Auto.
    #[serde(skip_serializing_if = "is_zero")]
    pub pcm_rate: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub pcm_bits: u32,
    #[serde(skip_serializing_if = "is_zero")]
    pub pcm_channels: u32,
    /// Volume in percent while it gets PCM only (decision 0015). `None`:
    /// not set yet, the level audio-formats.toml starts its kind at.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_percent: Option<u32>,
    /// Bluetooth: the A2DP codec (bluez-alsa's name: AAC, aptX, LDAC...).
    /// None: Auto, the first one bluetooth.toml prefers that the device
    /// takes. A codec the device doesn't take counts as Auto.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codec: Option<String>,
    /// The user doesn't use it (a laptop's own jack): never the audio
    /// output, hidden from Quick settings and from Sound until Show
    /// disabled devices.
    #[serde(skip_serializing_if = "is_false")]
    pub disabled: bool,
    /// Keys this build doesn't know (written by a newer one): kept as they
    /// are, so going back to an older build loses nothing.
    #[serde(flatten)]
    pub unknown: toml::Table,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl Default for AudioDevice {
    fn default() -> Self {
        Self {
            name: String::new(),
            display_name: None,
            surround: SurroundMode::Auto,
            passthrough_off: Vec::new(),
            delay_ms: 0,
            pcm_rate: 0,
            pcm_bits: 0,
            pcm_channels: 0,
            volume_percent: None,
            codec: None,
            disabled: false,
            unknown: toml::Table::new(),
        }
    }
}

/// Audio delay steps offered in Settings, in milliseconds.
pub const AUDIO_DELAY_MIN_MS: i32 = -100;
pub const AUDIO_DELAY_MAX_MS: i32 = 300;
pub const AUDIO_DELAY_STEP_MS: i32 = 10;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub match_frame_rate: FrameRateMatching,
    /// Matching a video's frame rate, prefer a multiple of it from 50 Hz up
    /// (24 fps at 72 or 120 Hz) to the rate itself, so what is drawn over
    /// the video stays smooth (decision 0004), the default. Off: the exact
    /// rate.
    pub prefer_refresh_multiples: bool,
    pub hdr: HdrMode,
    /// How HDR video is shown while the TV isn't in HDR.
    pub tone_mapping: ToneMapping,
    /// Minutes of inactivity before the screen saver; 0 = never.
    pub screen_saver_minutes: u32,
    /// Minutes before the box sleeps, from the screen saver on, or from the
    /// last use without one; 0 = never.
    pub sleep_after_minutes: u32,
    /// What the power button does, see [`PowerButton`].
    pub power_button: PowerButton,
    /// Audio settings per output device, see [`AudioDevice`].
    pub audio_devices: std::collections::BTreeMap<String, AudioDevice>,
    /// The output to use when it's connected (an `audio_devices` key).
    /// `None` = Auto: the device plugged in last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_output: Option<String>,
    /// Former global audio settings, read from old files and never written:
    /// the surround mode becomes the default for devices seen from now on.
    #[serde(rename = "surround", skip_serializing)]
    pub legacy_surround: Option<SurroundMode>,
    #[serde(rename = "audio_delay_ms", skip_serializing)]
    pub legacy_audio_delay_ms: std::collections::BTreeMap<String, i32>,
    pub reduce_motion: bool,
    /// The look of text subtitles (decision 0050), read by the player when
    /// a title opens.
    pub subtitle_size: SubtitleSize,
    pub subtitle_colour: SubtitleColour,
    pub subtitle_background: SubtitleBackground,
    /// How bright subtitles are while the TV is in HDR.
    pub subtitle_hdr_brightness: SubtitleHdrBrightness,
    /// Whether the CPU decodes video no hardware decoder takes (decision
    /// 0063), read by the player when a title opens.
    pub software_decoding: SoftwareDecoding,
    /// The codecs the CPU doesn't decode while that is Partial, as the
    /// viewer set them (FFmpeg's names), on a board that lets them
    /// (video-decoders.toml); `None`: the board's list.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_software_codecs: Option<Vec<String>>,
    /// Show the shell's measured UI rendering rate on screen.
    pub show_ui_fps: bool,
    /// Show the box's CPU, memory, load and temperature on screen.
    pub show_system_stats: bool,
    /// Show the technical reason when something fails (a signature that
    /// doesn't match, an HTTP status...): for developers. Off, the shell
    /// and the apps say only what failed (`errors`, decision 0062).
    pub show_error_details: bool,
    /// The language the box's text is in, a BCP 47 tag ("fr", "pt-BR").
    /// `None` = English, the language the text is written in. A language
    /// with no catalogue is shown in its base language, else in English
    /// (`matte_i18n::resolve`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The layout of keyboards that have none of their own below (and of
    /// a keyboard seen for the first time).
    pub keyboard_layout: KeyboardLayout,
    /// Each keyboard's own layout, by its `InputDevice::key` (issue #93):
    /// a French keyboard and an American one can both be plugged in.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub keyboard_layouts: std::collections::BTreeMap<String, KeyboardLayout>,
    /// Refresh rate the box and its menus run at, in Hz (exact: 59.94 is
    /// not 60). `None` = Auto, decided by display-modes.toml. Only saved
    /// after the user confirmed the TV shows it. Video may still switch to
    /// its own rate (`match_frame_rate`) and comes back to this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_refresh_hz: Option<f64>,
    /// Resolution the box and its menus run at, (width, height), any the
    /// TV offers. `None` = Auto, decided by display-modes.toml. Saved only
    /// after the user confirmed the TV shows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_resolution: Option<(u32, u32)>,
    /// The size the menus are drawn at, up to the resolution's.
    pub menu_sharpness: MenuSharpness,
    /// How long the GPU took to blend a layer of the screen, in
    /// microseconds, and which GPU, driver and screen that was: what
    /// `MenuSharpness::Auto` goes by. The shell measures it once for each.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu_layer_us: Option<(String, u64)>,
    /// Whether waking the box also switches the TV to our HDMI input (CEC
    /// "Active Source"). Off by default: never pull the TV away from what
    /// someone else is watching unless asked.
    pub cec_take_over_input: bool,
    /// Whether the TV going to standby (CEC) puts the box to sleep too,
    /// pausing what plays. On by default: nobody watches a TV that is off.
    pub cec_follow_tv_standby: bool,
    /// Wi-Fi on. Off powers the radio down (netd tells iwd): no scanning,
    /// no connection, saved networks kept.
    pub wifi_enabled: bool,
    /// The VPN in use (the id netd gave its configuration); `None`: off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vpn_active: Option<String>,
    /// The VPN used each time the box starts (its id), whatever was in use
    /// when it stopped; `None`: none. netd sets `vpn_active` from it at boot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vpn_at_startup: Option<String>,
    /// VPNs (ids) with the kill switch on: while one of them is in use but
    /// not connected, what should go through it is blocked.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub vpn_kill_switch: Vec<String>,
    /// What the box is called on the network: the router's list, Spotify
    /// Connect, Jellyfin's devices (issue #183). Its hostname is made from
    /// it ([`hostname_of`]). `None`: [`DEFAULT_DEVICE_NAME`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    /// Where the box is, an ISO 3166 code ("FR"), chosen in setup's
    /// Location step or General > Language & region > Location; its time zone and keyboard
    /// layout follow from it. `None`: not said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The time zone ("Europe/Paris"); `None`: UTC.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// The only server asked for the time, "host" or "host:port"; `None`:
    /// the router's, then policy/time.toml's (decision 0035).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_server: Option<String>,
    /// DNS servers typed for a link (its interface name: one or two IPv4 or
    /// IPv6 addresses), used instead of the network's own; a connected
    /// VPN's still come first (decision 0051). A link not listed: Automatic.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub dns_servers: std::collections::BTreeMap<String, Vec<String>>,
    /// What music is (names, covers) may be looked up on the internet
    /// (MusicBrainz, the Cover Art Archive) when a file or a CD doesn't say,
    /// and its lyrics on LRCLIB (decision 0061). Off by default: the box
    /// asks no one about the viewer's music unless told to.
    pub music_lookup_online: bool,
    pub lyrics_lookup_online: bool,
    /// Bluetooth on. Off powers the adapter down (btd tells BlueZ): devices
    /// disconnect and can't reconnect, paired devices are kept.
    pub bluetooth_enabled: bool,
    /// Paired Bluetooth devices (addresses) with Auto connect off: they
    /// connect only when the user picks Connect. Every other paired device
    /// connects by itself when in range.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bt_auto_connect_off: Vec<String>,
    /// Profiles switched off per paired device (address → "audio",
    /// "calls", "remote"): btd disconnects them whenever the device
    /// connects. Everything the device offers is on otherwise.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub bt_profiles_off: std::collections::BTreeMap<String, Vec<String>>,
    /// Home's apps, in this order, first (decision 0023): the viewer
    /// moved them. Apps not listed follow, in apps.toml's order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub home_order: Vec<String>,
    /// Apps the viewer removed from Home (ids): only in All apps.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub home_hidden: Vec<String>,
    /// Whether matte-updated looks for, downloads and installs system
    /// updates on its own (decision 0054). On by default; off, only
    /// Settings > Updates' Check now and Restart to update do.
    pub automatic_updates: bool,
    /// The debug bridge (decision 0065): matte-bridged listens on
    /// `debug_bridge_port` and gives a root shell to the computers the
    /// viewer allows on screen. Off by default: nothing listens.
    pub debug_bridge: bool,
    /// Its TCP port, [`DEFAULT_DEBUG_BRIDGE_PORT`] unless set in the file.
    pub debug_bridge_port: u16,
    /// The first setup's steps the viewer went through (decision 0045):
    /// below [`SETUP_VERSION`], the shell shows setup before Home. A box
    /// with no settings file has none; a file written before this key
    /// existed is a box already in use (1).
    #[serde(default = "setup_before_the_key")]
    pub setup_version: u32,
    /// Keys this build doesn't know (written by a newer one, before a
    /// rollback): kept as they are and written back, never a reason to
    /// throw the file away.
    #[serde(flatten)]
    pub unknown: toml::Table,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            match_frame_rate: FrameRateMatching::Always,
            prefer_refresh_multiples: true,
            hdr: HdrMode::Auto,
            tone_mapping: ToneMapping::Natural,
            screen_saver_minutes: 10,
            sleep_after_minutes: 20,
            power_button: PowerButton::Sleep,
            audio_devices: Default::default(),
            audio_output: None,
            legacy_surround: None,
            legacy_audio_delay_ms: Default::default(),
            reduce_motion: false,
            subtitle_size: SubtitleSize::Default,
            subtitle_colour: SubtitleColour::White,
            subtitle_background: SubtitleBackground::Outline,
            subtitle_hdr_brightness: SubtitleHdrBrightness::Default,
            software_decoding: SoftwareDecoding::Partial,
            no_software_codecs: None,
            show_ui_fps: false,
            show_system_stats: false,
            show_error_details: false,
            language: None,
            keyboard_layout: KeyboardLayout::default(),
            keyboard_layouts: Default::default(),
            ui_refresh_hz: None,
            ui_resolution: None,
            menu_sharpness: MenuSharpness::Auto,
            gpu_layer_us: None,
            cec_take_over_input: false,
            cec_follow_tv_standby: true,
            wifi_enabled: true,
            vpn_active: None,
            vpn_at_startup: None,
            vpn_kill_switch: Vec::new(),
            device_name: None,
            country: None,
            time_zone: None,
            time_server: None,
            dns_servers: Default::default(),
            music_lookup_online: false,
            lyrics_lookup_online: false,
            bluetooth_enabled: true,
            bt_auto_connect_off: Vec::new(),
            bt_profiles_off: Default::default(),
            home_order: Vec::new(),
            home_hidden: Vec::new(),
            automatic_updates: true,
            debug_bridge: false,
            debug_bridge_port: DEFAULT_DEBUG_BRIDGE_PORT,
            setup_version: 0,
            unknown: toml::Table::new(),
        }
    }
}

/// The debug bridge's port when settings.toml names none (decision 0065).
pub const DEFAULT_DEBUG_BRIDGE_PORT: u16 = 6574;

/// The first setup's version: raised when a step is added that boxes
/// already set up should go through too (decision 0045).
pub const SETUP_VERSION: u32 = 1;

/// A settings file without `setup_version` was written before setup
/// existed: by a box in use, set up already.
fn setup_before_the_key() -> u32 {
    1
}

impl Settings {
    /// What the box is called (issue #183).
    pub fn device_name(&self) -> &str {
        self.device_name.as_deref().unwrap_or(DEFAULT_DEVICE_NAME)
    }

    /// The box's hostname, from its name.
    pub fn hostname(&self) -> String {
        hostname_of(self.device_name())
    }

    /// Whether the first setup is done (the shell shows Home).
    pub fn setup_done(&self) -> bool {
        self.setup_version >= SETUP_VERSION
    }

    /// A device's settings: what is saved for it, else the defaults for a
    /// device never seen before.
    pub fn audio_device(&self, id: &str) -> AudioDevice {
        self.audio_devices
            .get(id)
            .cloned()
            .unwrap_or_else(|| self.new_audio_device(""))
    }

    /// What device `id` is called on screen: the name the user gave it, else
    /// `reported` (what it says now), else the name it last reported.
    pub fn audio_name(&self, id: &str, reported: &str) -> String {
        match self.audio_devices.get(id) {
            Some(AudioDevice {
                display_name: Some(n),
                ..
            }) => n.clone(),
            _ if !reported.is_empty() => reported.into(),
            Some(d) => d.name.clone(),
            None => String::new(),
        }
    }

    /// Whether the user disabled audio device `id`.
    /// The layout of the keyboard whose `InputDevice::key` is `key`: its
    /// own, else the default one (`None`: a keyboard not known, or a key
    /// from the desktop window).
    pub fn keyboard_layout_of(&self, key: Option<&str>) -> KeyboardLayout {
        key.and_then(|k| self.keyboard_layouts.get(k))
            .copied()
            .unwrap_or(self.keyboard_layout)
    }

    pub fn audio_device_disabled(&self, id: &str) -> bool {
        self.audio_devices.get(id).is_some_and(|d| d.disabled)
    }

    /// Defaults for a newly seen device named `name`.
    pub fn new_audio_device(&self, name: &str) -> AudioDevice {
        AudioDevice {
            name: name.into(),
            surround: self.legacy_surround.unwrap_or(SurroundMode::Auto),
            ..Default::default()
        }
    }
}

pub fn data_dir() -> PathBuf {
    std::env::var_os("MATTE_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/data"))
}
