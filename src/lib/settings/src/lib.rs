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
pub mod errors;
pub mod labels;
pub mod outputs;
pub mod zones;

pub use errors::{error_details, failure, reason_or, why};

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FrameRateMatching {
    /// Switch to the content's frame rate for every video, whatever its
    /// rate, if the TV offers it. ("film-only" was a former value: files
    /// that still have it read as this one.)
    #[serde(alias = "film-only")]
    Always,
    /// Only with variable refresh rate: the TV follows the video's frame
    /// rate without a mode change (no blackout). Without VRR, like Off.
    SeamlessOnly,
    /// Never: video plays at the user's refresh rate (`ui_refresh_hz`).
    Off,
}

impl FrameRateMatching {
    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "Always",
            Self::SeamlessOnly => "Seamless only",
            Self::Off => "Off",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Always => Self::SeamlessOnly,
            Self::SeamlessOnly => Self::Off,
            Self::Off => Self::Always,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HdrMode {
    /// HDR only while HDR content plays; the UI stays SDR.
    Auto,
    /// Never switch the TV into HDR; HDR content is tone-mapped.
    Off,
}

impl HdrMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Off => "Off",
        }
    }
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Off,
            Self::Off => Self::Auto,
        }
    }
}

/// How HDR video is brought into SDR when the TV isn't in HDR: the curve
/// that maps its brightness (up to its mastering peak) onto the TV's range.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToneMapping {
    /// ITU-R BT.2390: as mastered up to diffuse white, highlights rolled
    /// off smoothly.
    Natural,
    /// Natural with the whole picture lifted, for a bright room.
    Bright,
    /// A film-like S-curve (Hable): deeper shadows, soft highlights.
    Filmic,
    /// As mastered up to diffuse white; brighter highlights are clipped.
    Reference,
}

impl ToneMapping {
    pub const ALL: [Self; 4] = [Self::Natural, Self::Bright, Self::Filmic, Self::Reference];

    pub fn label(self) -> &'static str {
        match self {
            Self::Natural => "Natural",
            Self::Bright => "Bright",
            Self::Filmic => "Filmic",
            Self::Reference => "Reference",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SurroundMode {
    /// Pass through the compressed formats the device decodes (and that
    /// are on for it), decode the rest to multichannel PCM.
    Auto,
    /// Decode everything to multichannel PCM, never send a bitstream.
    Pcm,
    /// Always decode to stereo PCM.
    Stereo,
}

impl SurroundMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Pcm => "Decode to PCM",
            Self::Stereo => "Stereo",
        }
    }
}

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

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KeyboardLayout {
    #[default]
    Us,
    French,
    German,
}

impl KeyboardLayout {
    pub const ALL: [Self; 3] = [Self::Us, Self::French, Self::German];

    pub fn label(self) -> &'static str {
        match self {
            Self::Us => "US (QWERTY)",
            Self::French => "French (AZERTY)",
            Self::German => "German (QWERTZ)",
        }
    }
}

/// What pressing the power button (remote, keyboard, TV over CEC) does
/// while the box is awake. Asleep, any key wakes it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerButton {
    /// Screen off and the TV to standby, the box stays ready (Power > Sleep).
    #[default]
    Sleep,
    /// Shut the box down at once, no question asked.
    PowerOff,
    /// The power menu: Sleep, Restart, Power off, Cancel.
    Menu,
}

impl PowerButton {
    pub const ALL: [Self; 3] = [Self::Sleep, Self::PowerOff, Self::Menu];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sleep => "Sleep",
            Self::PowerOff => "Power off",
            Self::Menu => "Show menu",
        }
    }
}

/// The size of text subtitles (decision 0050): a factor on the size the
/// subtitle gives, authored ASS included.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleSize {
    Small,
    #[default]
    Default,
    Large,
    ExtraLarge,
}

impl SubtitleSize {
    pub const ALL: [Self; 4] = [Self::Small, Self::Default, Self::Large, Self::ExtraLarge];

    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Default => "Default",
            Self::Large => "Large",
            Self::ExtraLarge => "Extra large",
        }
    }

    pub fn scale(self) -> f32 {
        match self {
            Self::Small => 0.75,
            Self::Default => 1.0,
            Self::Large => 1.3,
            Self::ExtraLarge => 1.6,
        }
    }
}

/// The colour of plain text subtitles (decision 0050).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleColour {
    #[default]
    White,
    Yellow,
    Cyan,
    Green,
}

impl SubtitleColour {
    pub const ALL: [Self; 4] = [Self::White, Self::Yellow, Self::Cyan, Self::Green];

    pub fn label(self) -> &'static str {
        match self {
            Self::White => "White",
            Self::Yellow => "Yellow",
            Self::Cyan => "Cyan",
            Self::Green => "Green",
        }
    }

    pub fn rgb(self) -> [u8; 3] {
        match self {
            Self::White => [0xFF, 0xFF, 0xFF],
            Self::Yellow => [0xFF, 0xE0, 0x30],
            Self::Cyan => [0x40, 0xE0, 0xFF],
            Self::Green => [0x60, 0xF0, 0x60],
        }
    }
}

/// What is behind plain text subtitles, to read them over any picture
/// (decision 0050).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleBackground {
    /// A thin black outline: the look subtitles always had.
    #[default]
    Outline,
    /// A soft black shadow, down and to the right.
    Shadow,
    /// A black box, the picture showing through.
    SemiTransparent,
    /// An opaque black box.
    Black,
}

impl SubtitleBackground {
    pub const ALL: [Self; 4] = [
        Self::Outline,
        Self::Shadow,
        Self::SemiTransparent,
        Self::Black,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Outline => "Outline",
            Self::Shadow => "Drop shadow",
            Self::SemiTransparent => "Semi-transparent box",
            Self::Black => "Black box",
        }
    }
}

/// How bright subtitles are over HDR video, while the TV is in HDR
/// (decision 0050): the light of their white, every subtitle (disc ones
/// included). SDR white sits at BT.2408's reference white, 203 nits, which
/// some find glaring in a dark room and others too dim over a bright film.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SubtitleHdrBrightness {
    Dim,
    SlightlyDim,
    /// The reference white: how subtitles always looked in HDR.
    #[default]
    Default,
    Bright,
}

impl SubtitleHdrBrightness {
    pub const ALL: [Self; 4] = [Self::Dim, Self::SlightlyDim, Self::Default, Self::Bright];

    pub fn label(self) -> &'static str {
        match self {
            Self::Dim => "Dim",
            Self::SlightlyDim => "Slightly dim",
            Self::Default => "Default",
            Self::Bright => "Bright",
        }
    }

    /// Their white's light, in nits (cd/m²).
    pub fn nits(self) -> f32 {
        match self {
            Self::Dim => 100.0,
            Self::SlightlyDim => 150.0,
            Self::Default => 203.0,
            Self::Bright => 300.0,
        }
    }
}

/// Whether the CPU decodes video no hardware decoder takes (issue #126,
/// decision 0063). It can't keep up with every codec: a video that would
/// stutter isn't played, and the viewer is told why.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SoftwareDecoding {
    /// Always.
    Allowed,
    /// Not for the codecs the board's CPU can't decode in time
    /// (video-decoders.toml), or the viewer's list where the board lets
    /// them have one (`Settings::no_software_codecs`).
    #[default]
    Partial,
    /// Never: only what a hardware decoder takes plays.
    Disallowed,
}

impl SoftwareDecoding {
    pub const ALL: [Self; 3] = [Self::Allowed, Self::Partial, Self::Disallowed];

    pub fn label(self) -> &'static str {
        match self {
            Self::Allowed => "Allowed",
            Self::Partial => "Partially allowed",
            Self::Disallowed => "Disallowed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub match_frame_rate: FrameRateMatching,
    pub hdr: HdrMode,
    /// How HDR video is shown while the TV isn't in HDR.
    pub tone_mapping: ToneMapping,
    /// Minutes of inactivity before the screen saver; 0 = never.
    pub screen_saver_minutes: u32,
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
    /// The box's name, as the router, Tailscale and Bluetooth devices show
    /// it (decision 0064); `None`: [`DEFAULT_DEVICE_NAME`]. The hostname
    /// is made from it ([`hostname_of`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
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
            hdr: HdrMode::Auto,
            tone_mapping: ToneMapping::Natural,
            screen_saver_minutes: 10,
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
            keyboard_layout: KeyboardLayout::default(),
            keyboard_layouts: Default::default(),
            ui_refresh_hz: None,
            ui_resolution: None,
            cec_take_over_input: false,
            cec_follow_tv_standby: true,
            wifi_enabled: true,
            vpn_active: None,
            vpn_at_startup: None,
            vpn_kill_switch: Vec::new(),
            time_zone: None,
            time_server: None,
            dns_servers: Default::default(),
            device_name: None,
            music_lookup_online: false,
            lyrics_lookup_online: false,
            bluetooth_enabled: true,
            bt_auto_connect_off: Vec::new(),
            bt_profiles_off: Default::default(),
            home_order: Vec::new(),
            home_hidden: Vec::new(),
            automatic_updates: true,
            setup_version: 0,
            unknown: toml::Table::new(),
        }
    }
}

/// The first setup's version: raised when a step is added that boxes
/// already set up should go through too (decision 0045).
pub const SETUP_VERSION: u32 = 1;

/// A settings file without `setup_version` was written before setup
/// existed: by a box in use, set up already.
fn setup_before_the_key() -> u32 {
    1
}

impl Settings {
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

    /// The box's name: the one chosen, else [`DEFAULT_DEVICE_NAME`] (also
    /// when the file holds one that couldn't be typed).
    pub fn device_name(&self) -> &str {
        self.device_name
            .as_deref()
            .filter(|n| parse_device_name(n).ok().flatten().as_deref() == Some(*n))
            .unwrap_or(DEFAULT_DEVICE_NAME)
    }

    /// The box's hostname, made from its name.
    pub fn hostname(&self) -> String {
        hostname_of(self.device_name())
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

/// A deferred change, applied again on top of whatever is on disk when
/// it is finally written.
type Change = Box<dyn Fn(&mut Settings) + Send>;

/// A settings file plus its in-memory copy.
///
/// Several processes write the file: the shell (volume, audio output, the
/// menus' mode) and the Settings app (everything else). Each change is
/// made to the file as it is at that moment, under a lock
/// (`settings.toml.lock`), so no process overwrites another's change with
/// an old copy (decision 0022). `refresh` picks up the others' changes.
pub struct Store {
    path: PathBuf,
    settings: Settings,
    /// What is on disk, as last read or written: the time and size it had.
    stamp: Option<(std::time::SystemTime, u64, u64)>,
    /// Changed in memory (`update_later`) and not written yet: since when,
    /// and the changes.
    dirty_since: Option<std::time::Instant>,
    pending: Vec<Change>,
}

/// How long `update_later` waits before writing: a held key (volume) makes
/// one write, not one per step.
pub const DEFERRED_WRITE: std::time::Duration = std::time::Duration::from_secs(1);

/// Every write makes a new file (renamed over the old one): its inode
/// tells writes apart even within one tick of the clock.
fn stamp(path: &Path) -> Option<(std::time::SystemTime, u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .and_then(|m| Some((m.modified().ok()?, m.len(), m.ino())))
}

/// The file's settings. A missing file means defaults; a corrupt file is
/// kept aside as `settings.toml.bad` and defaults are used, so a bad write
/// can never brick the UI.
fn read(path: &Path) -> Settings {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str(&text) {
            Ok(s) => s,
            Err(e) => {
                log::error!("{}: {e}; using defaults", path.display());
                let _ = std::fs::rename(path, path.with_extension("toml.bad"));
                Settings::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => {
            log::error!("{}: {e}; using defaults", path.display());
            Settings::default()
        }
    }
}

/// An exclusive lock on the settings, held while it lives.
struct Lock(std::fs::File);

impl Lock {
    fn take(path: &Path) -> std::io::Result<Self> {
        use std::os::fd::AsRawFd;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path.with_extension("toml.lock"))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(f))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

impl Store {
    /// Open the default settings file.
    pub fn open() -> Self {
        Self::open_at(data_dir().join("settings.toml"))
    }

    pub fn open_at(path: PathBuf) -> Self {
        let stamp = stamp(&path);
        let settings = read(&path);
        Self {
            path,
            settings,
            stamp,
            dirty_since: None,
            pending: Vec::new(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self) -> &Settings {
        &self.settings
    }

    /// Read the file again if another process changed it (changes not
    /// written yet are kept on top). Whether anything changed.
    pub fn refresh(&mut self) -> bool {
        let now = stamp(&self.path);
        if now == self.stamp {
            return false;
        }
        self.stamp = now;
        let mut next = read(&self.path);
        for c in &self.pending {
            c(&mut next);
        }
        let changed = next != self.settings;
        self.settings = next;
        changed
    }

    /// Change settings and persist them (with any change still pending),
    /// on top of the file as it is now.
    pub fn update(&mut self, f: impl Fn(&mut Settings) + Send + 'static) -> std::io::Result<()> {
        // Compared with the file as it is, not an old copy of it.
        self.refresh();
        let mut probe = self.settings.clone();
        f(&mut probe);
        if probe == self.settings && self.pending.is_empty() {
            return Ok(());
        }
        self.pending.push(Box::new(f));
        let r = self.write();
        if r.is_err() {
            // Not saved, and the caller says so: not applied later either.
            self.pending.pop();
        }
        r
    }

    /// Change settings in memory now, write them `DEFERRED_WRITE` after
    /// the first unwritten change (`flush_due`): for changes made many
    /// times a second, each write being two fsyncs. Other processes see
    /// the change once written.
    pub fn update_later(&mut self, f: impl Fn(&mut Settings) + Send + 'static) {
        self.refresh();
        let mut next = self.settings.clone();
        f(&mut next);
        if next != self.settings {
            self.settings = next;
            self.pending.push(Box::new(f));
            self.dirty_since.get_or_insert_with(std::time::Instant::now);
        }
    }

    /// Write pending changes if they have waited long enough. Call it
    /// regularly (every tick).
    pub fn flush_due(&mut self) -> std::io::Result<()> {
        match self.dirty_since {
            Some(t) if t.elapsed() >= DEFERRED_WRITE => self.flush(),
            _ => Ok(()),
        }
    }

    /// Write pending changes now (before sleep, power off, restart).
    pub fn flush(&mut self) -> std::io::Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.write()
    }

    /// The pending changes, made to the file as it is under the lock.
    fn write(&mut self) -> std::io::Result<()> {
        let _lock = Lock::take(&self.path)?;
        let mut next = read(&self.path);
        for c in &self.pending {
            c(&mut next);
        }
        write_atomic(
            &self.path,
            toml::to_string_pretty(&next)
                .map_err(std::io::Error::other)?
                .as_bytes(),
        )?;
        self.stamp = stamp(&self.path);
        self.settings = next;
        self.pending.clear();
        self.dirty_since = None;
        Ok(())
    }

    /// When the changes waiting to be written fall due (`flush_due`).
    pub fn due_at(&self) -> Option<std::time::Instant> {
        self.dirty_since.map(|t| t + DEFERRED_WRITE)
    }

    /// Changes are waiting to be written.
    pub fn pending(&self) -> bool {
        self.dirty_since.is_some()
    }
}

/// The settings as a process that never changes them sees them (audiod):
/// re-read only when the file changes, and never touched. A file it can't
/// parse is for a `Store` to set aside.
///
/// `Reader::watched` hears about changes through inotify: `get` costs
/// nothing until the file changes, and the caller is told when it does (to
/// wake its loop). `Reader::new` looks at the file's time and size on every
/// `get` instead, for callers without a loop to wake.
pub struct Reader {
    path: PathBuf,
    /// Modification time, size and inode of the copy in memory.
    stamp: Option<(std::time::SystemTime, u64, u64)>,
    settings: Settings,
    /// Watched: set when the file changed since the last `get`.
    changed: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl Default for Reader {
    fn default() -> Self {
        Self::new()
    }
}

impl Reader {
    pub fn new() -> Self {
        Self::at(data_dir().join("settings.toml"))
    }

    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            stamp: None,
            settings: Settings::default(),
            changed: None,
        }
    }

    /// The default settings file, watched: `on_change` runs (on a watcher
    /// thread) whenever the shell writes it.
    pub fn watched(on_change: impl Fn() + Send + 'static) -> Self {
        Self::watched_at(data_dir().join("settings.toml"), on_change)
    }

    pub fn watched_at(path: PathBuf, on_change: impl Fn() + Send + 'static) -> Self {
        use std::sync::atomic::{AtomicBool, Ordering};
        let changed = std::sync::Arc::new(AtomicBool::new(true));
        let flag = changed.clone();
        let r = matte_watch::on_change(&path, move || {
            flag.store(true, Ordering::Release);
            on_change();
        });
        match r {
            Ok(()) => Self {
                changed: Some(changed),
                ..Self::at(path)
            },
            Err(e) => {
                // Read on every `get`: changes still count, at the
                // caller's next wake.
                log::warn!("{}: can't watch ({e}); read on every use", path.display());
                Self::at(path)
            }
        }
    }

    /// The current settings, re-read if the file changed since last time.
    pub fn get(&mut self) -> &Settings {
        // Watched: told it changed, so read it, whatever its time and size.
        let told = match &self.changed {
            Some(c) if !c.swap(false, std::sync::atomic::Ordering::AcqRel) => {
                return &self.settings
            }
            Some(_) => true,
            None => false,
        };
        let stamp = stamp(&self.path);
        if told || stamp != self.stamp {
            self.stamp = stamp;
            self.settings = match std::fs::read_to_string(&self.path) {
                Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                    log::warn!("{}: {e}; using defaults", self.path.display());
                    Settings::default()
                }),
                Err(_) => Settings::default(),
            };
        }
        &self.settings
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

/// A time server's name or IPv4 address, and its port (NTP's, 123, if not
/// given); `None` if `s` can't be one.
pub fn parse_time_server(s: &str) -> Option<(String, u16)> {
    let (host, port) = match s.split_once(':') {
        Some((h, p)) => (h, p.parse().ok().filter(|p| *p > 0)?),
        None => (s, 123),
    };
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    let name = host.len() <= 253 && host.split('.').all(label);
    // All digits: an address, and then a whole one.
    let digits = host.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    (name && (!digits || host.parse::<std::net::Ipv4Addr>().is_ok()))
        .then(|| (host.to_string(), port))
}

/// The box's name when the viewer gave it none.
pub const DEFAULT_DEVICE_NAME: &str = "Matte";

/// The hostname when nothing of the name is left for one.
pub const DEFAULT_HOSTNAME: &str = "matte";

/// The longest name the box can be given, in characters: the longest
/// hostname, so a plain name loses nothing in it.
pub const DEVICE_NAME_MAX: usize = 63;

/// A name typed for the box, trimmed: `Ok(None)` when it is empty or the
/// default one (the default then), or why it can't be one.
pub fn parse_device_name(s: &str) -> Result<Option<String>, String> {
    let name = s.trim();
    if name.chars().count() > DEVICE_NAME_MAX {
        return Err(format!("A name has {DEVICE_NAME_MAX} characters at most"));
    }
    if name.chars().any(char::is_control) {
        return Err("A name can't have control characters".into());
    }
    Ok((!name.is_empty() && name != DEFAULT_DEVICE_NAME).then(|| name.to_string()))
}

/// The hostname for the box's name (RFC 1123: lowercase ASCII letters,
/// digits and hyphens, 63 at most, no hyphen first or last): letters lose
/// their accents, apostrophes go, anything else between words becomes one
/// hyphen. "Paul's TV, salon" is "pauls-tv-salon"; a name with nothing
/// left (only symbols, or a script without Latin letters) is
/// [`DEFAULT_HOSTNAME`].
pub fn hostname_of(name: &str) -> String {
    use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};
    let mut host = String::new();
    let mut gap = false;
    let mut buf = [0u8; 4];
    for c in name.nfkd().filter(|c| !is_combining_mark(*c)) {
        let part: &str = match c {
            'ß' => "ss",
            'æ' | 'Æ' => "ae",
            'œ' | 'Œ' => "oe",
            'ø' | 'Ø' => "o",
            'đ' | 'Đ' | 'ð' | 'Ð' => "d",
            'ł' | 'Ł' => "l",
            'þ' | 'Þ' => "th",
            '\'' | '\u{2019}' => continue,
            c if c.is_ascii_alphanumeric() => c.to_ascii_lowercase().encode_utf8(&mut buf),
            _ => {
                gap = true;
                continue;
            }
        };
        if gap && !host.is_empty() {
            host.push('-');
        }
        gap = false;
        host.push_str(part);
    }
    host.truncate(63);
    let host = host.trim_end_matches('-');
    if host.is_empty() {
        DEFAULT_HOSTNAME.into()
    } else {
        host.into()
    }
}

/// How many DNS servers a link can be given by hand.
pub const MAX_DNS_SERVERS: usize = 2;

/// DNS servers typed for a link: IPv4 or IPv6 addresses, separated by
/// commas or spaces. Empty: none (Automatic). `Err`: why not, for the
/// viewer.
pub fn parse_dns_servers(s: &str) -> Result<Vec<std::net::IpAddr>, String> {
    let mut out: Vec<std::net::IpAddr> = Vec::new();
    for item in s.split([',', ' ']).filter(|i| !i.is_empty()) {
        let ip: std::net::IpAddr = item
            .parse()
            .map_err(|_| format!("{item} isn't an IPv4 or IPv6 address"))?;
        let usable = match ip {
            std::net::IpAddr::V4(a) => {
                !(a.is_unspecified() || a.is_broadcast() || a.is_multicast())
            }
            std::net::IpAddr::V6(a) => !(a.is_unspecified() || a.is_multicast()),
        };
        if !usable || ip.is_loopback() {
            return Err(format!("{item} can't be a DNS server"));
        }
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.len() > MAX_DNS_SERVERS {
        return Err(format!("At most {MAX_DNS_SERVERS} DNS servers"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("matte-settings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("settings.toml")
    }

    #[test]
    fn setup_shows_on_a_new_box_only() {
        // No file: a new box, setup comes first.
        let path = tmp("setup-new");
        let mut store = Store::open_at(path.clone());
        assert!(!store.get().setup_done());
        // Something else saved before setup ended: still not done.
        store.update(|s| s.reduce_motion = true).unwrap();
        assert!(!Store::open_at(path.clone()).get().setup_done());
        store.update(|s| s.setup_version = SETUP_VERSION).unwrap();
        assert!(Store::open_at(path).get().setup_done());
        // A file from before setup existed: a box in use.
        let old: Settings = toml::from_str("reduce_motion = true\n").unwrap();
        assert!(old.setup_done());
    }

    #[test]
    fn software_decoding_defaults_and_round_trips() {
        // Files from before the setting: Partially allowed, the board's list.
        let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
        assert_eq!(old.software_decoding, SoftwareDecoding::Partial);
        assert_eq!(old.no_software_codecs, None);
        let text = toml::to_string(&Settings::default()).unwrap();
        assert!(text.contains("software_decoding = \"partial\""), "{text}");
        assert!(!text.contains("no_software_codecs"), "{text}");
        for (mode, codecs) in [
            (SoftwareDecoding::Allowed, None),
            (SoftwareDecoding::Disallowed, None),
            (SoftwareDecoding::Partial, Some(vec![])),
            (
                SoftwareDecoding::Partial,
                Some(vec!["hevc".into(), "av1".into()]),
            ),
        ] {
            let s = Settings {
                software_decoding: mode,
                no_software_codecs: codecs.clone(),
                ..Settings::default()
            };
            let back: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
            assert_eq!(
                (back.software_decoding, back.no_software_codecs),
                (mode, codecs)
            );
        }
        let s: Settings = toml::from_str("software_decoding = \"disallowed\"").unwrap();
        assert_eq!(s.software_decoding, SoftwareDecoding::Disallowed);
    }

    #[test]
    fn subtitle_style_defaults_and_round_trips() {
        let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
        assert_eq!(
            (
                old.subtitle_size,
                old.subtitle_colour,
                old.subtitle_background
            ),
            (
                SubtitleSize::Default,
                SubtitleColour::White,
                SubtitleBackground::Outline
            ),
            "files from before the settings: the look subtitles had"
        );
        assert_eq!(old.subtitle_hdr_brightness.nits(), 203.0);
        let s = Settings {
            subtitle_size: SubtitleSize::ExtraLarge,
            subtitle_colour: SubtitleColour::Yellow,
            subtitle_background: SubtitleBackground::SemiTransparent,
            subtitle_hdr_brightness: SubtitleHdrBrightness::SlightlyDim,
            ..Settings::default()
        };
        let text = toml::to_string(&s).unwrap();
        assert!(text.contains("subtitle_size = \"extra-large\""), "{text}");
        assert!(text.contains("subtitle_background = \"semi-transparent\""));
        assert!(text.contains("subtitle_hdr_brightness = \"slightly-dim\""));
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(
            back.subtitle_hdr_brightness,
            SubtitleHdrBrightness::SlightlyDim
        );
        let back: Settings = toml::from_str(&text).unwrap();
        assert_eq!(
            (
                back.subtitle_size,
                back.subtitle_colour,
                back.subtitle_background
            ),
            (
                SubtitleSize::ExtraLarge,
                SubtitleColour::Yellow,
                SubtitleBackground::SemiTransparent
            )
        );
    }

    #[test]
    fn power_button_defaults_to_sleep_and_round_trips() {
        assert_eq!(Settings::default().power_button, PowerButton::Sleep);
        let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
        assert_eq!(
            old.power_button,
            PowerButton::Sleep,
            "files from before the setting"
        );
        for b in PowerButton::ALL {
            let s = Settings {
                power_button: b,
                ..Settings::default()
            };
            let text = toml::to_string(&s).unwrap();
            assert_eq!(toml::from_str::<Settings>(&text).unwrap().power_button, b);
        }
        assert!(toml::to_string(&Settings {
            power_button: PowerButton::PowerOff,
            ..Settings::default()
        })
        .unwrap()
        .contains("power_button = \"power-off\""));
    }

    #[test]
    fn reader_follows_the_file_and_never_touches_it() {
        let path = tmp("reader");
        let mut r = Reader::at(path.clone());
        assert_eq!(r.get(), &Settings::default());
        Store::open_at(path.clone())
            .update(|s| s.screen_saver_minutes = 30)
            .unwrap();
        assert_eq!(r.get().screen_saver_minutes, 30);
        std::fs::write(&path, "not = [toml").unwrap();
        assert_eq!(r.get(), &Settings::default());
        assert!(path.exists(), "a reader leaves a bad file to its owner");
    }

    #[test]
    fn a_watched_reader_hears_the_shell_write() {
        let path = tmp("watched");
        let (tx, rx) = std::sync::mpsc::channel();
        let mut r = Reader::watched_at(path.clone(), move || {
            let _ = tx.send(());
        });
        assert_eq!(r.get(), &Settings::default());
        Store::open_at(path.clone())
            .update(|s| s.screen_saver_minutes = 30)
            .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("told about the write");
        assert_eq!(r.get().screen_saver_minutes, 30);
    }

    #[test]
    fn unknown_keys_are_kept_not_fatal() {
        let path = tmp("unknown");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "reduce_motion = true\nfuture_flag = 3\n\n[future_table]\nx = 1\n\n[audio_devices.\"usb:1\"]\nname = \"H\"\nfuture_eq = \"on\"\n",
        )
        .unwrap();
        let mut s = Store::open_at(path.clone());
        assert!(s.get().reduce_motion, "known keys still read");
        assert!(
            !path.with_extension("toml.bad").exists(),
            "the file isn't thrown away"
        );
        s.update(|s| s.screen_saver_minutes = 5).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("future_flag = 3")
                && text.contains("[future_table]")
                && text.contains("future_eq"),
            "{text}"
        );
        assert_eq!(Reader::at(path).get().screen_saver_minutes, 5);
    }

    #[test]
    fn deferred_writes_wait_then_land() {
        let path = tmp("later");
        let mut s = Store::open_at(path.clone());
        s.update_later(|s| s.screen_saver_minutes = 20);
        assert_eq!(s.get().screen_saver_minutes, 20, "in memory at once");
        assert!(!path.exists(), "not written yet");
        s.flush_due().unwrap();
        assert!(!path.exists(), "not due yet");
        s.flush().unwrap();
        assert_eq!(Reader::at(path.clone()).get().screen_saver_minutes, 20);
        assert!(!s.pending());
        // A plain update also writes what was pending.
        s.update_later(|s| s.reduce_motion = true);
        s.update(|s| s.screen_saver_minutes = 30).unwrap();
        let r = Reader::at(path).get().clone();
        assert!(r.reduce_motion && r.screen_saver_minutes == 30);
    }

    #[test]
    fn two_writers_keep_each_others_changes() {
        let path = tmp("two");
        let mut shell = Store::open_at(path.clone());
        let mut app = Store::open_at(path.clone());
        shell.update_later(|s| s.screen_saver_minutes = 5);
        app.update(|s| s.reduce_motion = true).unwrap();
        assert!(!shell.get().reduce_motion, "not seen before a refresh");
        assert!(shell.refresh());
        assert!(
            shell.get().reduce_motion && shell.get().screen_saver_minutes == 5,
            "theirs read, ours kept on top"
        );
        shell.flush().unwrap();
        let on_disk = Store::open_at(path.clone()).get().clone();
        assert!(on_disk.reduce_motion && on_disk.screen_saver_minutes == 5);
        // A write from an old copy doesn't undo the other's change.
        app.update(|s| s.hdr = HdrMode::Off).unwrap();
        let on_disk = Store::open_at(path).get().clone();
        assert_eq!(
            (on_disk.hdr, on_disk.screen_saver_minutes),
            (HdrMode::Off, 5)
        );
        assert!(!app.refresh(), "its own write is not news");
    }

    #[test]
    fn audio_device_names() {
        let mut s = Settings::default();
        assert_eq!(
            s.audio_name("usb:1", "Headset"),
            "Headset",
            "unknown: what it reports"
        );
        s.audio_devices.insert(
            "usb:1".into(),
            AudioDevice {
                name: "Headset".into(),
                ..Default::default()
            },
        );
        assert_eq!(
            s.audio_name("usb:1", ""),
            "Headset",
            "unplugged: what it last reported"
        );
        s.audio_devices.get_mut("usb:1").unwrap().display_name = Some("Kitchen".into());
        assert_eq!(
            s.audio_name("usb:1", "Headset"),
            "Kitchen",
            "the user's name wins"
        );
        let text = toml::to_string(&s).unwrap();
        assert!(text.contains("display_name = \"Kitchen\""));
        assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
    }

    #[test]
    fn defaults_when_missing_then_persist() {
        let path = tmp("persist");
        let mut s = Store::open_at(path.clone());
        assert_eq!(s.get(), &Settings::default());
        s.update(|s| s.reduce_motion = true).unwrap();
        let s2 = Store::open_at(path);
        assert!(s2.get().reduce_motion);
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let path = tmp("corrupt");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "match_frame_rate = 42").unwrap();
        let s = Store::open_at(path.clone());
        assert_eq!(s.get(), &Settings::default());
        assert!(path.with_extension("toml.bad").exists());
    }

    #[test]
    fn refresh_rate_round_trips_and_auto_is_omitted() {
        let path = tmp("refresh");
        let mut s = Store::open_at(path.clone());
        s.update(|s| s.reduce_motion = true).unwrap();
        assert!(!std::fs::read_to_string(&path)
            .unwrap()
            .contains("ui_refresh_hz"));
        s.update(|s| s.ui_refresh_hz = Some(50.0)).unwrap();
        assert_eq!(Store::open_at(path.clone()).get().ui_refresh_hz, Some(50.0));
        s.update(|s| s.ui_resolution = Some((1920, 1080))).unwrap();
        assert_eq!(Store::open_at(path).get().ui_resolution, Some((1920, 1080)));
    }

    #[test]
    fn audio_settings_are_per_device_and_old_global_ones_still_load() {
        let path = tmp("audio");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // A file from before per-device audio settings.
        std::fs::write(
            &path,
            "surround = \"stereo\"\n[audio_delay_ms]\n\"hdmi:0:0\" = 40\n",
        )
        .unwrap();
        let mut s = Store::open_at(path.clone());
        assert_eq!(
            s.get().audio_device("usb:1234:abcd:Headset").surround,
            SurroundMode::Stereo
        );
        s.update(|s| {
            let mut tv = s.new_audio_device("Living room TV");
            tv.surround = SurroundMode::Auto;
            tv.passthrough_off = vec!["dts".into()];
            s.audio_devices
                .insert("hdmi:4c2d0f71:Living room TV".into(), tv);
            let mut hp = s.new_audio_device("Headset");
            hp.delay_ms = 60;
            s.audio_devices.insert("usb:1234:abcd:Headset".into(), hp);
        })
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            !text.contains("audio_delay_ms") && !text.starts_with("surround"),
            "{text}"
        );
        let s = Store::open_at(path).get().clone();
        assert_eq!(
            s.audio_device("hdmi:4c2d0f71:Living room TV")
                .passthrough_off,
            vec!["dts".to_string()]
        );
        assert_eq!(s.audio_device("usb:1234:abcd:Headset").delay_ms, 60);
        assert_eq!(
            s.audio_device("usb:1234:abcd:Headset").surround,
            SurroundMode::Stereo
        );
    }

    #[test]
    fn each_keyboard_has_its_own_layout() {
        let s: Settings = toml::from_str(
            "keyboard_layout = \"german\"\n[keyboard_layouts]\n\"usb:046d:c31c:Logitech USB Keyboard\" = \"french\"\n",
        )
        .unwrap();
        assert_eq!(
            s.keyboard_layout_of(Some("usb:046d:c31c:Logitech USB Keyboard")),
            KeyboardLayout::French
        );
        assert_eq!(
            s.keyboard_layout_of(Some("bluetooth:0001:0002:K380")),
            KeyboardLayout::German
        );
        assert_eq!(s.keyboard_layout_of(None), KeyboardLayout::German);
        let restored: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(restored, s);
    }

    #[test]
    fn keyboard_layout_defaults_to_us_and_round_trips() {
        let old: Settings = toml::from_str("reduce_motion = true").unwrap();
        assert_eq!(old.keyboard_layout, KeyboardLayout::Us);
        for layout in KeyboardLayout::ALL {
            let settings = Settings {
                keyboard_layout: layout,
                ..old.clone()
            };
            let restored: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
            assert_eq!(restored, settings);
        }
    }

    #[test]
    fn former_film_only_value_reads_as_always_and_keeps_other_settings() {
        let path = tmp("film-only");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "match_frame_rate = \"film-only\"\nreduce_motion = true\n",
        )
        .unwrap();
        let s = Store::open_at(path.clone());
        assert_eq!(s.get().match_frame_rate, FrameRateMatching::Always);
        assert!(s.get().reduce_motion, "the rest of the file is not reset");
        assert!(!path.with_extension("toml.bad").exists());
    }

    #[test]
    fn partial_file_keeps_other_defaults() {
        let path = tmp("partial");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "hdr = \"off\"\n").unwrap();
        let s = Store::open_at(path);
        assert_eq!(s.get().hdr, HdrMode::Off);
        assert_eq!(s.get().match_frame_rate, FrameRateMatching::Always);
    }

    #[test]
    fn dns_servers() {
        let ok = |s: &str| {
            parse_dns_servers(s).map(|v| v.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(ok(""), Ok(vec![]), "Automatic");
        assert_eq!(ok("1.1.1.1"), Ok(vec!["1.1.1.1".to_string()]));
        assert_eq!(
            ok(" 9.9.9.9, 2606:4700:4700::1111 "),
            Ok(vec!["9.9.9.9".to_string(), "2606:4700:4700::1111".into()])
        );
        assert_eq!(ok("fe80::1 fe80::1").map(|v| v.len()), Ok(1), "once");
        for bad in [
            "dns.google",
            "1.2.3",
            "0.0.0.0",
            "127.0.0.1",
            "::1",
            "ff02::2",
            "1.1.1.1,8.8.8.8,9.9.9.9",
        ] {
            assert!(ok(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn time_servers() {
        let ok = |s: &str| parse_time_server(s).map(|(h, p)| format!("{h} {p}"));
        assert_eq!(
            ok("time.cloudflare.com").as_deref(),
            Some("time.cloudflare.com 123")
        );
        assert_eq!(ok("192.168.1.1:1123").as_deref(), Some("192.168.1.1 1123"));
        assert_eq!(ok("nas").as_deref(), Some("nas 123"));
        for bad in [
            "",
            ":123",
            "a b",
            "a..b",
            "-a",
            "a:",
            "a:0",
            "a:99999",
            "1.2.3",
            "1.2.3.400",
            "https://a",
            "a/b",
            "::1",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn device_names() {
        assert_eq!(parse_device_name("  Salon  "), Ok(Some("Salon".into())));
        assert_eq!(parse_device_name(""), Ok(None));
        assert_eq!(parse_device_name("   "), Ok(None));
        assert_eq!(parse_device_name("Matte"), Ok(None));
        let longest = "é".repeat(DEVICE_NAME_MAX);
        assert_eq!(parse_device_name(&longest), Ok(Some(longest.clone())));
        assert!(parse_device_name(&format!("{longest}a")).is_err());
        assert!(parse_device_name("a\nb").is_err());

        let mut s = Settings::default();
        assert_eq!((s.device_name(), s.hostname().as_str()), ("Matte", "matte"));
        s.device_name = Some("TV du salon".into());
        assert_eq!((s.device_name(), s.hostname().as_str()), ("TV du salon", "tv-du-salon"));
        // Put in the file by hand: not a name that could be typed.
        s.device_name = Some("a\u{7}b".into());
        assert_eq!(s.device_name(), "Matte");
        s.device_name = Some(" Salon".into());
        assert_eq!(s.device_name(), "Matte");

        let text = toml::to_string(&Settings::default()).unwrap();
        assert!(!text.contains("device_name"), "{text}");
        let named: Settings = toml::from_str("device_name = \"Chambre\"").unwrap();
        assert_eq!(named.device_name(), "Chambre");
    }

    #[test]
    fn hostnames() {
        for (name, host) in [
            ("Matte", "matte"),
            ("TV du salon", "tv-du-salon"),
            ("Paul's TV, salon", "pauls-tv-salon"),
            ("Paul\u{2019}s TV", "pauls-tv"),
            ("Télé de Léa", "tele-de-lea"),
            ("Çà et là", "ca-et-la"),
            ("Große Stube", "grosse-stube"),
            ("Œuvre Ærø Łódź", "oeuvre-aero-lodz"),
            ("  --TV--  ", "tv"),
            ("TV 2", "tv-2"),
            ("a_b.c", "a-b-c"),
            ("ＴＶ", "tv"),
            ("テレビ", "matte"),
            ("!!!", "matte"),
            ("", "matte"),
        ] {
            assert_eq!(hostname_of(name), host, "{name}");
        }
        let long = hostname_of(&format!("{} b", "a".repeat(62)));
        assert_eq!(long, "a".repeat(62));
        assert_eq!(hostname_of(&"ab".repeat(40)).len(), 63);
        for name in ["TV du salon", "x".repeat(63).as_str(), "Œ-ß 1"] {
            let h = hostname_of(name);
            assert!(parse_time_server(&h).is_some(), "{h}: a valid hostname");
        }
    }
}
