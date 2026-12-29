//! What the platform backend lets the shell do with the display.

use matte_display::Mode;

/// A buffer an app's GPU draws into: its DMA-BUFs (taken from the app's
/// process, one per plane) and their layout.
#[derive(Debug)]
pub struct AppBuffer {
    pub fds: Vec<std::os::fd::OwnedFd>,
    pub width: u32,
    pub height: u32,
    pub fourcc: u32,
    pub modifier: u64,
    pub offsets: [u32; 4],
    pub pitches: [u32; 4],
}

/// What the platform backend lets the shell do with the display.
pub trait Host {
    /// Current output, if this backend owns a real display.
    fn display(&self) -> Option<DisplayState>;
    /// Blank (sleep / screen saver) or unblank the output.
    fn set_blank(&self, blank: bool);
    /// Switch to a playback mode, or back to the UI mode with `None`.
    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String>;
    /// Make `mode` the UI mode (the user's resolution and refresh rate) and
    /// switch to it.
    fn set_ui_mode(&self, mode: Mode) -> Result<(), String>;
    /// Variable refresh rate on or off (seamless frame rate matching).
    fn set_vrr(&self, on: bool) -> Result<(), String>;
    /// Switch the TV to an HDR signal for HDR video, or back to SDR.
    fn set_hdr(
        &self,
        _signal: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> Result<(), String> {
        Err("no display owned in this backend".into())
    }
    /// Playback's output: a mode to switch to and an HDR signal to switch
    /// to, together where the display can (the TV resyncs once). How each
    /// went.
    fn switch_output(
        &self,
        mode: Option<Mode>,
        hdr: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> (Result<(), String>, Result<(), String>) {
        let m = if mode.is_some() {
            self.switch_mode(mode)
        } else {
            Ok(())
        };
        let h = if hdr.is_some() {
            self.set_hdr(hdr)
        } else {
            Ok(())
        };
        (m, h)
    }
    /// The render node apps draw with, when the shell takes the frames
    /// their GPU draws (decision 0044); None: apps draw with the CPU.
    fn app_render_node(&self) -> Option<String> {
        None
    }
    /// Buffer `buffer` of the app of run `generation` as an image, imported
    /// from `import` the first time.
    fn app_buffer(
        &self,
        _generation: u64,
        _buffer: u32,
        _import: Option<&AppBuffer>,
    ) -> Result<slint::Image, String> {
        Err("this backend draws with the CPU".into())
    }
    /// The app of run `generation` is gone: its buffers too.
    fn forget_app_buffers(&self, _generation: u64) {}
    /// Show the player's video frames (the ring at `path`) under the UI, or
    /// stop (None). Backends without a display of their own ignore it.
    fn video(&self, _path: Option<&str>) {}
    /// Position an app-fed video under its UI.
    fn stream_bounds(&self, _rect: [u32; 4]) {}
    /// How the video's frames reached the screen so far.
    fn video_totals(&self) -> Option<crate::platform::video::FrameTotals> {
        None
    }
}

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
    /// Whether the GPU driver can drive this output with VRR. Seamless
    /// matching needs both.
    pub vrr_capable: bool,
    /// Everything the TV's EDID says, for Settings > System > Developer.
    pub edid: Option<matte_display::edid::Edid>,
    /// The GPU's kernel driver.
    pub driver: String,
    /// The render node that draws and decodes (decision 0044).
    pub render_node: Option<std::path::PathBuf>,
    /// The KMS card device driving the TV (`/dev/dri/card2`), if real KMS.
    pub card_node: Option<std::path::PathBuf>,
    /// DRM fourccs the display's video plane accepts.
    pub plane_formats: Vec<u32>,
    /// The GPU draws the UI and can compose video under it: frames the
    /// display's planes refuse.
    pub gpu_compose: bool,
    /// And it tone-maps HDR video for an SDR screen there (10-bit
    /// pictures: not with OpenGL ES 2, decision 0053).
    pub gpu_tone_map: bool,
    /// What draws the UI, for Settings > System > Developer.
    pub ui_renderer: String,
    /// The size the UI is drawn at, before it is scaled to the mode's.
    pub ui_size: Option<(u32, u32)>,
    /// The connector's `max bpc` value and the most the driver allows.
    pub max_bpc: Option<(u64, u64)>,
    /// The driver can send HDR metadata to the TV.
    pub hdr_metadata: bool,
    /// Video decoded on the GPU can go on a display plane as it is
    /// (decision 0017), and hasn't been refused for this title.
    pub video_planes: bool,
}

impl DisplayState {
    /// VRR range usable right now: declared by the TV and supported by the driver.
    pub fn vrr(&self) -> Option<(f64, f64)> {
        self.tv_vrr.filter(|_| self.vrr_capable)
    }
}

/// Backend without a display of its own (desktop window, headless).
pub struct NoHost;
impl Host for NoHost {
    fn display(&self) -> Option<DisplayState> {
        None
    }
    fn set_blank(&self, _: bool) {}
    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String> {
        if let Some(m) = mode {
            log::info!(
                "display: would switch to {} (no display owned in this backend)",
                m.label()
            );
        }
        Ok(())
    }
    fn set_ui_mode(&self, _: Mode) -> Result<(), String> {
        Err("no display owned in this backend".into())
    }
    fn set_vrr(&self, _: bool) -> Result<(), String> {
        Err("no display owned in this backend".into())
    }
}
