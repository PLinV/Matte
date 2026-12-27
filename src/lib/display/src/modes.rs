//! Mode policy: which display mode to use, decided from the policy file, the
//! user's settings and what the TV offers. Pure functions, no KMS here.

use matte_policy::DisplayPolicy;
use matte_settings::FrameRateMatching;

/// A display mode as the policy sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Exact refresh in Hz, computed from the pixel clock (59.94, not 60).
    pub refresh: f64,
}

impl Mode {
    pub fn new(width: u32, height: u32, refresh: f64) -> Self {
        Self {
            width,
            height,
            refresh,
        }
    }

    /// Human label, e.g. "2160p 59.94 Hz".
    pub fn label(&self) -> String {
        format!("{} {}", self.size_label(), self.rate_label())
    }

    /// Refresh rate alone, exact: "59.94 Hz", "60 Hz".
    pub fn rate_label(&self) -> String {
        let r = if (self.refresh - self.refresh.round()).abs() < 0.005 {
            format!("{}", self.refresh.round() as u32)
        } else {
            format!("{:.3}", self.refresh)
                .trim_end_matches('0')
                .to_string()
        };
        format!("{r} Hz")
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Resolution alone: "1080p" for 16:9 modes, "1920 × 1200" otherwise.
    pub fn size_label(&self) -> String {
        if self.width * 9 == self.height * 16 {
            format!("{}p", self.height)
        } else {
            format!("{} × {}", self.width, self.height)
        }
    }

    fn same_rate(&self, hz: f64) -> bool {
        (self.refresh - hz).abs() < 0.005
    }
}

/// Mode for the UI at boot, as the policy decides it on its own ("Auto").
///
/// A matching `native_ui` entry wins first. Otherwise keep an accepted
/// firmware mode if requested, then try the UI list in order.
pub fn choose_auto_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
    native: Option<(u32, u32)>,
) -> Option<Mode> {
    if let Some(panel) = native_ui_mode(policy, offered, native) {
        return Some(panel);
    }
    if policy.keep_firmware_mode {
        if let Some(cur) = current {
            if policy.accepts_ui(cur.width, cur.height, cur.refresh) {
                return Some(cur);
            }
        }
    }
    first_offered(&policy.ui, offered)
}

/// A monitor may accept input larger than its panel. Only trust the
/// preferred size when it also offers a rate listed for native use.
pub fn native_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    native: Option<(u32, u32)>,
) -> Option<Mode> {
    let size = native?;
    first_offered(
        policy
            .native_ui
            .iter()
            .filter(|m| (m.width, m.height) == size),
        offered,
    )
}

fn first_offered<'a>(
    modes: impl IntoIterator<Item = &'a matte_policy::ModeSpec>,
    offered: &[Mode],
) -> Option<Mode> {
    let tol = matte_policy::UI_REFRESH_TOLERANCE_HZ;
    modes.into_iter().find_map(|want| {
        let candidates = offered
            .iter()
            .filter(|m| m.width == want.width && m.height == want.height);
        // Closest refresh within tolerance.
        candidates
            .filter(|m| (m.refresh - want.refresh).abs() < tol)
            .min_by(|a, b| {
                (a.refresh - want.refresh)
                    .abs()
                    .total_cmp(&(b.refresh - want.refresh).abs())
            })
            .copied()
    })
}

/// The output's own mode, for an output the policy accepts none of the
/// modes of (a laptop's 1366x768 or 1920x1200 panel, with no TV plugged
/// in): its largest resolution, which a panel's native one is, at the
/// rate closest to 60 Hz. The UI is scaled to fit it.
pub fn native_mode(offered: &[Mode]) -> Option<Mode> {
    let size = *resolutions(offered).first()?;
    closest_rate(offered, size, 60.0)
}

/// Auto: the policy's choice ([`choose_auto_ui_mode`]), or the output's
/// own mode ([`native_mode`]) when the policy accepts none of its modes.
pub fn auto_or_native(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
) -> Option<Mode> {
    choose_auto_ui_mode(policy, offered, current, None).or_else(|| native_mode(offered))
}

/// Mode for the UI: the automatic choice, or the user's resolution and
/// refresh rate if the TV still offers them. Any mode the TV offers may be
/// picked (the policy only decides Auto). A saved resolution the TV doesn't
/// offer (another TV was plugged in) falls back to Auto's; a saved rate the
/// TV doesn't offer at the resolution falls back to the rate closest to
/// Auto's.
pub fn choose_ui_mode(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Option<Mode>,
    preferred_size: Option<(u32, u32)>,
    preferred_hz: Option<f64>,
) -> Option<Mode> {
    let auto = auto_or_native(policy, offered, current)?;
    apply_preferences(offered, auto, preferred_size, preferred_hz)
}

pub(crate) fn apply_preferences(
    offered: &[Mode],
    auto: Mode,
    preferred_size: Option<(u32, u32)>,
    preferred_hz: Option<f64>,
) -> Option<Mode> {
    let size = preferred_size
        .filter(|&s| offered.iter().any(|m| m.size() == s))
        .unwrap_or(auto.size());
    let base = if size == auto.size() {
        auto
    } else {
        closest_rate(offered, size, auto.refresh)?
    };
    Some(
        preferred_hz
            .and_then(|hz| find_refresh(&rates_at(offered, size), hz))
            .unwrap_or(base),
    )
}

/// Resolutions the TV offers, largest first.
pub fn resolutions(offered: &[Mode]) -> Vec<(u32, u32)> {
    let mut v: Vec<(u32, u32)> = offered.iter().map(|m| m.size()).collect();
    v.sort_by_key(|&(w, h)| std::cmp::Reverse((w as u64 * h as u64, w)));
    v.dedup();
    v
}

/// Every refresh rate the TV offers at `size`, one mode per rate, slowest
/// first. Nothing is filtered by the policy: these are the user's choices.
pub fn rates_at(offered: &[Mode], size: (u32, u32)) -> Vec<Mode> {
    let mut out: Vec<Mode> = Vec::new();
    for m in offered.iter().filter(|m| m.size() == size) {
        if !out.iter().any(|o| o.same_rate(m.refresh)) {
            out.push(*m);
        }
    }
    out.sort_by(|a, b| a.refresh.total_cmp(&b.refresh));
    out
}

/// The TV's mode at `size` whose rate is closest to `hz` (the faster one
/// on a tie).
pub fn closest_rate(offered: &[Mode], size: (u32, u32), hz: f64) -> Option<Mode> {
    rates_at(offered, size)
        .into_iter()
        .rev()
        .min_by(|a, b| (a.refresh - hz).abs().total_cmp(&(b.refresh - hz).abs()))
}

/// The choice matching a stored refresh rate.
pub fn find_refresh(choices: &[Mode], hz: f64) -> Option<Mode> {
    choices
        .iter()
        .filter(|m| (m.refresh - hz).abs() < 0.005)
        .copied()
        .next()
        .or_else(|| {
            // Generated timings (59.963 for "60") match within the UI tolerance.
            choices
                .iter()
                .filter(|m| (m.refresh - hz).abs() < matte_policy::UI_REFRESH_TOLERANCE_HZ)
                .min_by(|a, b| (a.refresh - hz).abs().total_cmp(&(b.refresh - hz).abs()))
                .copied()
        })
}

/// What the output does for a video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlaybackOutput {
    /// Keep the current mode and refresh rate.
    Stay,
    /// Mode switch to this refresh rate (the TV blanks for a moment).
    Mode(Mode),
    /// Variable refresh rate: keep the mode, present each frame `repeat`
    /// times, so the TV runs at `refresh` = content rate × `repeat`.
    Vrr { refresh: f64, repeat: u32 },
}

/// The resolution to play a `content` (width, height) video at: the
/// current one, or (resolution matching, issue #95) the smallest
/// `[[playback]]` resolution larger than it that holds the video and that
/// the TV offers, else the largest of them it offers.
pub fn playback_size(
    policy: &DisplayPolicy,
    offered: &[Mode],
    current: Mode,
    content: (u32, u32),
) -> (u32, u32) {
    let here = (current.width, current.height);
    if !policy.resolution_matching.enabled
        || (content.0 <= current.width && content.1 <= current.height)
    {
        return here;
    }
    let mut larger: Vec<(u32, u32)> = policy
        .playback
        .iter()
        .map(|p| (p.width, p.height))
        .filter(|&(w, h)| w >= current.width && h >= current.height && (w, h) != here)
        .filter(|&(w, h)| offered.iter().any(|m| m.width == w && m.height == h))
        .collect();
    larger.sort_by_key(|&(w, h)| w as u64 * h as u64);
    larger.dedup();
    larger
        .iter()
        .copied()
        .find(|&(w, h)| w >= content.0 && h >= content.1)
        .or_else(|| larger.last().copied())
        .unwrap_or(here)
}

/// With multiples preferred, the rate the picture is kept at or above when
/// the TV offers a multiple that high: menus over a video (the player's
/// controls, subtitles moving) stay smooth, as they aren't at 24 Hz.
pub const SMOOTH_HZ: f64 = 50.0;

/// Decide the output for a video from the setting, the policy, what the TV
/// offers and its usable VRR range (TV declares one AND the driver reports
/// vrr_capable), given as (min, max) Hz. A video larger than the current
/// mode may also change the resolution ([`playback_size`]).
#[allow(clippy::too_many_arguments)]
pub fn choose_playback_output(
    policy: &DisplayPolicy,
    setting: FrameRateMatching,
    prefer_multiples: bool,
    offered: &[Mode],
    current: Mode,
    vrr: Option<(f64, f64)>,
    content_rate: f64,
    content_size: (u32, u32),
) -> PlaybackOutput {
    // Off and Seamless only never blank the TV: no other resolution either.
    let switches = !matches!(
        setting,
        FrameRateMatching::Off | FrameRateMatching::SeamlessOnly
    );
    let size = playback_size(policy, offered, current, content_size);
    if switches && size != (current.width, current.height) {
        // A larger resolution: at the rate refresh matching picks there,
        // else at the current rate, else its highest up to the current.
        let at = Mode::new(size.0, size.1, current.refresh);
        let matched =
            choose_playback_mode(policy, setting, prefer_multiples, offered, at, content_rate);
        let same_rate = || {
            offered
                .iter()
                .find(|m| m.width == size.0 && m.height == size.1 && m.same_rate(current.refresh))
                .copied()
        };
        let below = || {
            offered
                .iter()
                .filter(|m| {
                    m.width == size.0 && m.height == size.1 && m.refresh <= current.refresh + 0.01
                })
                .max_by(|a, b| a.refresh.total_cmp(&b.refresh))
                .copied()
        };
        if let Some(m) = matched.or_else(same_rate).or_else(below) {
            return PlaybackOutput::Mode(m);
        }
    }
    if setting != FrameRateMatching::SeamlessOnly {
        return choose_playback_mode(
            policy,
            setting,
            prefer_multiples,
            offered,
            current,
            content_rate,
        )
        .map_or(PlaybackOutput::Stay, PlaybackOutput::Mode);
    }
    let Some((min, max)) = vrr.filter(|_| policy.refresh_matching.vrr) else {
        return PlaybackOutput::Stay;
    };
    if content_rate <= 0.0 {
        return PlaybackOutput::Stay;
    }
    // Already an even cadence (60 Hz for 30 fps, 50 for 25): nothing to do.
    let tol = policy.refresh_matching.tolerance_hz;
    let k = (current.refresh / content_rate).round();
    if k >= 1.0 && (current.refresh - k * content_rate).abs() <= tol * k {
        return PlaybackOutput::Stay;
    }
    // Lowest multiple inside the VRR range: 24 fps on a 48-120 Hz TV is
    // shown at 48 Hz, each frame twice (low framerate compensation). With
    // multiples preferred, the lowest from SMOOTH_HZ up if there is one.
    let in_range: Vec<(u32, f64)> = (1..=6)
        .map(|k| (k, content_rate * k as f64))
        .filter(|&(_, hz)| hz >= min - tol && hz <= max + tol)
        .collect();
    let smooth = in_range
        .iter()
        .find(|&&(_, hz)| hz >= SMOOTH_HZ - tol)
        .filter(|_| prefer_multiples && policy.refresh_matching.allow_multiples);
    smooth
        .or(in_range.first())
        .copied()
        .map_or(PlaybackOutput::Stay, |(k, hz)| PlaybackOutput::Vrr {
            refresh: hz,
            repeat: k,
        })
}

/// Mode to play content at, or `None` to stay in the current mode.
///
/// Keeps the current resolution and looks for a refresh that equals the
/// content rate (exact match first, then integer multiples if allowed).
/// `prefer_multiples`: the lowest multiple from [`SMOOTH_HZ`] up first (24
/// fps at 72 or 120 Hz rather than 24), else the highest one offered.
pub fn choose_playback_mode(
    policy: &DisplayPolicy,
    setting: FrameRateMatching,
    prefer_multiples: bool,
    offered: &[Mode],
    current: Mode,
    content_rate: f64,
) -> Option<Mode> {
    match setting {
        // Seamless matching never switches modes (see choose_playback_output).
        FrameRateMatching::Off | FrameRateMatching::SeamlessOnly => return None,
        _ => {}
    }
    let allowed = |m: &Mode| {
        policy.playback.iter().any(|p| {
            p.width == m.width && p.height == m.height && p.refresh.iter().any(|&r| m.same_rate(r))
        })
    };
    let tol = policy.refresh_matching.tolerance_hz;
    let candidates: Vec<&Mode> = offered
        .iter()
        .filter(|m| m.width == current.width && m.height == current.height && allowed(m))
        .collect();

    // The offered rate k times the content's.
    let multiple = |k: u32| {
        let target = content_rate * k as f64;
        candidates
            .iter()
            .find(|m| (m.refresh - target).abs() <= tol * k as f64)
            .copied()
    };
    let best = if !policy.refresh_matching.allow_multiples || content_rate <= 0.0 {
        multiple(1)
    } else if prefer_multiples {
        // Every multiple up to 240 Hz, lowest first.
        let all: Vec<&Mode> = (1..=(240.0 / content_rate) as u32)
            .filter_map(multiple)
            .collect();
        all.iter()
            .find(|m| m.refresh >= SMOOTH_HZ - tol)
            .or(all.last())
            .copied()
    } else {
        // Lowest multiple first: 50 Hz for 25 fps beats 100 Hz.
        // Up to five: 24 fps on a TV that offers 60 and 120 Hz only.
        multiple(1).or_else(|| (2..=5).find_map(multiple))
    }?;
    let best = *best;
    // Already there: don't touch the display.
    if best.same_rate(current.refresh) {
        return None;
    }
    Some(best)
}

#[cfg(test)]
mod tests;
