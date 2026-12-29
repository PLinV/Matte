//! The values a setting picks from: each with the label Settings shows
//! and, for some, what it means for the picture or the subtitles.

use matte_i18n::tr;
use serde::{Deserialize, Serialize};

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
    pub fn label(self) -> String {
        match self {
            Self::Always => tr!("Always"),
            Self::SeamlessOnly => tr!("Seamless only"),
            Self::Off => tr!("Off"),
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
    pub fn label(self) -> String {
        match self {
            Self::Auto => tr!("Auto"),
            Self::Off => tr!("Off"),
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

    pub fn label(self) -> String {
        match self {
            Self::Natural => tr!("Natural"),
            Self::Bright => tr!("Bright"),
            Self::Filmic => tr!("Filmic"),
            Self::Reference => tr!("Reference"),
        }
    }
}

/// The size the GPU draws the menus at, before they are scaled to the TV's
/// resolution (decision 0044). Video keeps the TV's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MenuSharpness {
    /// The largest this GPU draws fast enough, measured.
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "1440p")]
    P1440,
    /// The TV's resolution, whatever the GPU.
    #[serde(rename = "native")]
    Native,
}

impl MenuSharpness {
    pub const ALL: [Self; 4] = [Self::Auto, Self::P1080, Self::P1440, Self::Native];

    pub fn label(self) -> String {
        match self {
            Self::Auto => tr!("Auto"),
            Self::P1080 => "1080p".into(),
            Self::P1440 => "1440p".into(),
            Self::Native => tr!("Same as the TV"),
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
    pub fn label(self) -> String {
        match self {
            Self::Auto => tr!("Auto"),
            Self::Pcm => tr!("Decode to PCM"),
            Self::Stereo => tr!("Stereo"),
        }
    }
}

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

    /// The layout keyboards sold where `language` (a BCP 47 tag) is
    /// spoken usually have, among these: what Settings suggests with it.
    pub fn for_language(language: &str) -> Option<Self> {
        match language.split(['-', '_']).next().unwrap_or("") {
            "en" => Some(Self::Us),
            "fr" => Some(Self::French),
            "de" => Some(Self::German),
            _ => None,
        }
    }

    /// The layout keyboards sold in `country` (ISO 3166) usually have,
    /// among these, for someone speaking `language`; else the language's.
    pub fn for_place(country: &str, language: &str) -> Option<Self> {
        match country {
            "FR" | "BE" | "MC" => Some(Self::French),
            // Swiss and Luxembourg keyboards are QWERTZ, as German ones.
            "DE" | "AT" | "CH" | "LI" | "LU" => Some(Self::German),
            // Canadian French keyboards are QWERTY.
            "CA" | "US" | "GB" | "IE" | "AU" | "NZ" => Some(Self::Us),
            _ => Self::for_language(language),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Us => tr!("US (QWERTY)"),
            Self::French => tr!("French (AZERTY)"),
            Self::German => tr!("German (QWERTZ)"),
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

    pub fn label(self) -> String {
        match self {
            Self::Sleep => tr!("Sleep"),
            Self::PowerOff => tr!("Power off"),
            Self::Menu => tr!("Show menu"),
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

    pub fn label(self) -> String {
        match self {
            Self::Small => tr!("Small"),
            Self::Default => tr!("Default"),
            Self::Large => tr!("Large"),
            Self::ExtraLarge => tr!("Extra large"),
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

    pub fn label(self) -> String {
        match self {
            Self::White => tr!("White"),
            Self::Yellow => tr!("Yellow"),
            Self::Cyan => tr!("Cyan"),
            Self::Green => tr!("Green"),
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

    pub fn label(self) -> String {
        match self {
            Self::Outline => tr!("Outline"),
            Self::Shadow => tr!("Drop shadow"),
            Self::SemiTransparent => tr!("Semi-transparent box"),
            Self::Black => tr!("Black box"),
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

    pub fn label(self) -> String {
        match self {
            Self::Dim => tr!("Dim"),
            Self::SlightlyDim => tr!("Slightly dim"),
            Self::Default => tr!("Default"),
            Self::Bright => tr!("Bright"),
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

    pub fn label(self) -> String {
        match self {
            Self::Allowed => tr!("Allowed"),
            Self::Partial => tr!("Partially allowed"),
            Self::Disallowed => tr!("Disallowed"),
        }
    }
}
