//! A simulated TV for the script's `tv` steps.

use crate::app;

/// A simulated TV running the UI at 1080p, for rendering display settings
/// without a GPU.
pub(super) struct FakeTv {
    mode: std::cell::Cell<matte_display::Mode>,
    ui_mode: std::cell::Cell<matte_display::Mode>,
    /// The simulated GPU can drive the TV's VRR range.
    gpu_vrr: bool,
    tv_vrr: Option<(f64, f64)>,
    hdr: bool,
    offered: Vec<matte_display::Mode>,
}

impl FakeTv {
    /// `tv`: 4K HDR TV, VRR 48-120 Hz, every broadcast and film rate up to
    /// 120 Hz at 1080p and 60 at 2160p, a few PC resolutions, GPU with VRR.
    /// `tv-novrr`: the same TV, GPU without VRR.
    /// `tv-basic`: 1080p SDR, 50 and 60 Hz only, no VRR.
    pub(super) fn new(kind: &str) -> Self {
        use matte_display::Mode;
        let m = Mode::new(1920, 1080, 60.0);
        let film = [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0];
        let mut tv: Vec<Mode> = film.iter().map(|&r| Mode::new(3840, 2160, r)).collect();
        tv.extend(
            film.iter()
                .chain(&[100.0, 119.88, 120.0])
                .map(|&r| Mode::new(1920, 1080, r)),
        );
        tv.extend([
            Mode::new(2560, 1440, 60.0),
            Mode::new(2560, 1440, 120.0),
            Mode::new(1280, 720, 60.0),
        ]);
        tv.extend([
            Mode::new(1280, 720, 50.0),
            Mode::new(1024, 768, 60.0),
            Mode::new(640, 480, 60.0),
        ]);
        let (gpu_vrr, tv_vrr, hdr, offered) = match kind {
            "tv" => (true, Some((48.0, 120.0)), true, tv),
            "tv-novrr" => (false, Some((48.0, 120.0)), true, tv),
            _ => (false, None, false, vec![Mode::new(1920, 1080, 50.0), m]),
        };
        Self {
            mode: m.into(),
            ui_mode: m.into(),
            gpu_vrr,
            tv_vrr,
            hdr,
            offered,
        }
    }
}

impl app::Host for FakeTv {
    fn display(&self) -> Option<app::DisplayState> {
        Some(app::DisplayState {
            connector: "HDMI-A-1".into(),
            tv_name: Some("Simulated TV".into()),
            mode: self.mode.get(),
            ui_mode: self.ui_mode.get(),
            auto_mode: matte_display::Mode::new(1920, 1080, 60.0),
            offered: self.offered.clone(),
            native: Some(self.offered[0].size()),
            hdr_pq: self.hdr,
            hdr_hlg: self.hdr,
            tv_vrr: self.tv_vrr,
            vrr_capable: self.gpu_vrr,
            video_planes: false,
            // The QEMU board's simulated TV, for the full TVs.
            edid: self
                .hdr
                .then(|| {
                    let bin = include_bytes!(
                        "../../../../../../external/board/qemu/firmware/edid/matte-tv.bin"
                    );
                    matte_display::edid::parse(bin).ok()
                })
                .flatten(),
            driver: if self.gpu_vrr { "amdgpu" } else { "i915" }.into(),
            render_node: None,
            card_node: None,
            plane_formats: Vec::new(),
            gpu_compose: false,
            gpu_tone_map: false,
            ui_renderer: "CPU · a headless run".into(),
            ui_size: None,
            max_bpc: Some((8, 12)),
            hdr_metadata: self.hdr,
        })
    }
    fn set_blank(&self, _: bool) {}
    fn switch_mode(&self, mode: Option<matte_display::Mode>) -> Result<(), String> {
        self.mode.set(mode.unwrap_or(self.ui_mode.get()));
        Ok(())
    }
    fn set_vrr(&self, on: bool) -> Result<(), String> {
        log::info!("display: (simulated) VRR {}", if on { "on" } else { "off" });
        Ok(())
    }
    fn set_hdr(
        &self,
        signal: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> Result<(), String> {
        match signal {
            Some((eotf, m)) => log::info!(
                "display: (simulated) HDR signal {eotf:?}, mastering peak {} nits",
                m.max_nits
            ),
            None => log::info!("display: (simulated) SDR signal"),
        }
        Ok(())
    }
    fn set_ui_mode(&self, mode: matte_display::Mode) -> Result<(), String> {
        self.mode.set(mode);
        self.ui_mode.set(mode);
        log::info!("display: (simulated) now {}", mode.label());
        Ok(())
    }
}
