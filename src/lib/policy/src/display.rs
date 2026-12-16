//! display-modes.toml: outputs, UI modes, refresh rate matching.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeSpec {
    pub width: u32,
    pub height: u32,
    pub refresh: f64,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaybackModes {
    pub width: u32,
    pub height: u32,
    pub refresh: Vec<f64>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshMatching {
    pub tolerance_hz: f64,
    pub allow_multiples: bool,
    pub linger_secs: u32,
    /// Allow "Seamless only" matching through variable refresh rate (VRR,
    /// set on the CRTC) when the TV and the GPU driver both support it.
    pub vrr: bool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DisplayPolicy {
    /// Output types to use, in order of preference (kernel connector type
    /// names: HDMI-A, DP, eDP, ...). An output not listed is never used.
    pub outputs: Vec<String>,
    pub keep_firmware_mode: bool,
    /// What draws the UI (decision 0044).
    pub renderer: Renderer,
    /// Native panel modes to try before the firmware and ordinary UI list.
    #[serde(default)]
    pub native_ui: Vec<ModeSpec>,
    pub ui: Vec<ModeSpec>,
    pub playback: Vec<PlaybackModes>,
    pub refresh_matching: RefreshMatching,
    /// Playback in a larger resolution than the UI's (issue #95).
    #[serde(default)]
    pub resolution_matching: ResolutionMatching,
}

/// A video larger than the UI's mode (a 2160p film, the UI at 1080p)
/// switches the TV to a `[[playback]]` resolution that holds it, when the
/// TV offers one; the UI is drawn at that size meanwhile. Never smaller
/// than the UI's resolution: a 720p video plays in the UI's.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolutionMatching {
    pub enabled: bool,
}

impl Default for ResolutionMatching {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// What draws the UI: the GPU (OpenGL ES; the CPU when the GPU can't), or
/// always the CPU (Slint's software renderer).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Renderer {
    Gpu,
    Software,
}

impl Renderer {
    /// `matte.renderer=gpu|software` on the kernel command line, which
    /// overrides the policy (to try a box with the other one).
    pub fn from_cmdline(cmdline: &str) -> Option<Self> {
        cmdline
            .split_whitespace()
            .filter_map(|w| w.strip_prefix("matte.renderer="))
            .last()
            .and_then(|v| match v {
                "gpu" => Some(Self::Gpu),
                "software" => Some(Self::Software),
                _ => None,
            })
    }
}

/// Kernel connector type names an `outputs` entry may use.
pub const KNOWN_OUTPUTS: [&str; 9] = [
    "HDMI-A", "HDMI-B", "DP", "eDP", "DVI-D", "DVI-I", "VGA", "DSI", "Virtual",
];

impl DisplayPolicy {
    pub fn load() -> Result<Self> {
        Self::load_from(&policy_dir().join("display-modes.toml"))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let p: Self = load(path)?;
        p.validate(path)?;
        Ok(p)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self> {
        let p: Self = parse(path, text)?;
        p.validate(path)?;
        Ok(p)
    }

    /// Preference rank of an output type (0 = most preferred), if allowed.
    pub fn output_rank(&self, connector_type: &str) -> Option<usize> {
        self.outputs.iter().position(|o| o == connector_type)
    }

    fn validate(&self, path: &Path) -> Result<()> {
        if self.outputs.is_empty() {
            return Err(invalid(
                path,
                "`outputs` must list at least one output type",
            ));
        }
        for o in &self.outputs {
            if !KNOWN_OUTPUTS.contains(&o.as_str()) {
                return Err(invalid(
                    path,
                    format!(
                        "unknown output type `{o}` (known: {})",
                        KNOWN_OUTPUTS.join(", ")
                    ),
                ));
            }
        }
        if self.ui.is_empty() {
            return Err(invalid(path, "`ui` must list at least one mode"));
        }
        let bad_rate = |r: f64| !(1.0..=240.0).contains(&r);
        if self
            .ui
            .iter()
            .chain(&self.native_ui)
            .any(|m| bad_rate(m.refresh) || m.width == 0 || m.height == 0)
        {
            return Err(invalid(path, "`ui` contains an invalid mode"));
        }
        for p in &self.playback {
            if p.refresh.is_empty() || p.refresh.iter().any(|&r| bad_rate(r)) {
                return Err(invalid(
                    path,
                    format!(
                        "playback {}x{} has invalid refresh rates",
                        p.width, p.height
                    ),
                ));
            }
        }
        if !(0.0..1.0).contains(&self.refresh_matching.tolerance_hz) {
            return Err(invalid(path, "tolerance_hz must be in [0, 1)"));
        }
        Ok(())
    }

    /// Is this mode acceptable for the UI? Refresh is compared within
    /// [`UI_REFRESH_TOLERANCE_HZ`]: generated (CVT) timings land at 59.96 Hz
    /// for "60", and for menus that difference doesn't matter. Playback
    /// matching is exact (see `refresh_matching.tolerance_hz`).
    pub fn accepts_ui(&self, width: u32, height: u32, refresh: f64) -> bool {
        self.ui.iter().any(|m| {
            m.width == width
                && m.height == height
                && (m.refresh - refresh).abs() < UI_REFRESH_TOLERANCE_HZ
        })
    }
}

pub const UI_REFRESH_TOLERANCE_HZ: f64 = 0.1;
