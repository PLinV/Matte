//! What the shell asks of the display, the video layer and the GPU (the
//! app's `Host`).

use super::*;

pub(super) struct KmsHost {
    pub(super) display: Rc<RefCell<KmsDisplay>>,
    pub(super) video: Rc<RefCell<Option<VideoLayer>>>,
    pub(super) redraw_all: Rc<Cell<bool>>,
    pub(super) planes_refused: Rc<Cell<bool>>,
    pub(super) gl_refused: Rc<Cell<bool>>,
    pub(super) blanked: Rc<Cell<bool>>,
    pub(super) ui: Ui,
    /// What draws the UI, said in Settings > System > Developer.
    pub(super) renderer: String,
    /// Apps' GPU buffers imported, by run and buffer (decision 0044).
    pub(super) app_images: RefCell<Vec<(u64, u32, matte_gl::compose::RgbaImage)>>,
    /// The last title's video buffers, for the next one.
    pub(super) spare: RefCell<Option<crate::platform::video::Spare>>,
}

impl KmsHost {
    /// The GPU's final pass lets go of the buffers it no longer needs.
    fn trim_post(&self) {
        if let Ui::Gpu(g) = &self.ui {
            g.trim_post(&mut self.display.borrow_mut());
        }
    }
}

impl Host for KmsHost {
    fn display(&self) -> Option<DisplayState> {
        let d = self.display.borrow();
        let edid = d.info.edid.as_ref();
        Some(DisplayState {
            connector: d.info.connector.clone(),
            tv_name: edid.and_then(|e| e.name.clone()),
            mode: d.info.mode,
            ui_mode: d.ui_mode,
            auto_mode: d.auto_mode,
            offered: d.info.offered.clone(),
            native: d.info.native,
            hdr_pq: edid.is_some_and(|e| e.hdr.pq),
            hdr_hlg: edid.is_some_and(|e| e.hdr.hlg),
            // HDMI VRRmax 0 means "up to the mode's refresh".
            tv_vrr: edid
                .and_then(|e| e.vrr)
                .map(|v| (v.min_hz, v.max_hz.unwrap_or(d.ui_mode.refresh))),
            vrr_capable: d.info.vrr_capable,
            edid: d.info.edid.clone(),
            driver: d.info.driver.clone(),
            render_node: d.info.render_node.clone(),
            card_node: d.info.card_node.clone(),
            plane_formats: d.info.plane_formats.clone(),
            ui_renderer: self.renderer.clone(),
            ui_size: match &self.ui {
                Ui::Gpu(g) => Some((g.window().size().width, g.window().size().height)),
                Ui::Software(_) => None,
            },
            gpu_compose: !self.gl_refused.get()
                && matches!(&self.ui, Ui::Gpu(g) if g.can_compose() && g.no_scanout().is_none()),
            gpu_tone_map: !self.gl_refused.get()
                && matches!(&self.ui, Ui::Gpu(g) if g.can_tone_map() && g.no_scanout().is_none()),
            max_bpc: d.info.max_bpc,
            hdr_metadata: d.info.hdr_metadata,
            video_planes: d.info.video_planes && !self.planes_refused.get(),
        })
    }

    fn set_blank(&self, blank: bool) {
        let mut d = self.display.borrow_mut();
        let r = if blank { d.blank() } else { d.unblank() };
        if let Err(e) = r {
            log::warn!("display: blank={blank} failed: {e}");
        }
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.blanked.set(blank);
        if !blank {
            self.ui.window().request_redraw();
        }
    }

    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String> {
        let mut d = self.display.borrow_mut();
        let target = mode.unwrap_or(d.ui_mode);
        if target == d.info.mode {
            return Ok(());
        }
        let r = d.set_mode(target).map_err(|e| e.to_string());
        drop(d);
        // The screen shows nothing until a frame is drawn, and an app's
        // still page draws none by itself.
        self.redraw_all.set(true);
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.ui.window().request_redraw();
        r
    }

    fn set_vrr(&self, on: bool) -> Result<(), String> {
        self.display
            .borrow_mut()
            .set_vrr(on)
            .map_err(|e| e.to_string())
    }

    fn set_hdr(
        &self,
        signal: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> Result<(), String> {
        let r = self
            .display
            .borrow_mut()
            .set_hdr(signal)
            .map_err(|e| e.to_string());
        self.trim_post();
        // New buffers, black: everything is drawn again.
        self.redraw_all.set(true);
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.ui.window().request_redraw();
        r
    }

    fn switch_output(
        &self,
        mode: Option<Mode>,
        hdr: Option<(matte_display::hdr::Eotf, matte_display::hdr::Mastering)>,
    ) -> (Result<(), String>, Result<(), String>) {
        let (m, h) = self.display.borrow_mut().switch_output(mode, hdr);
        self.trim_post();
        // New buffers, black: everything is drawn again.
        self.redraw_all.set(true);
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.display_reset();
        }
        self.ui.window().request_redraw();
        (m.map_err(|e| e.to_string()), h.map_err(|e| e.to_string()))
    }

    fn app_render_node(&self) -> Option<String> {
        match &self.ui {
            Ui::Gpu(g) if g.can_compose() && g.no_scanout().is_none() => self
                .display
                .borrow()
                .info
                .render_node
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            _ => None,
        }
    }

    fn app_buffer(
        &self,
        generation: u64,
        buffer: u32,
        import: Option<&crate::app::AppBuffer>,
    ) -> Result<slint::Image, String> {
        let Ui::Gpu(g) = &self.ui else {
            return Err("the CPU draws the UI".into());
        };
        let mut images = self.app_images.borrow_mut();
        if let Some(b) = import {
            use std::os::fd::AsFd;
            let planes: Vec<matte_gl::compose::DmabufPlane> = b
                .fds
                .iter()
                .enumerate()
                .map(|(i, fd)| matte_gl::compose::DmabufPlane {
                    fd: fd.as_fd(),
                    offset: b.offsets[i],
                    pitch: b.pitches[i],
                })
                .collect();
            let image = g
                .with_compositor(|c| {
                    c.import_rgba((b.width, b.height), b.fourcc, b.modifier, &planes)
                })
                .ok_or("no compositor")??;
            if let Some(i) = images
                .iter()
                .position(|(gen, buf, _)| (*gen, *buf) == (generation, buffer))
            {
                let (_, _, old) = images.swap_remove(i);
                g.with_compositor(|c| c.release_rgba(old));
            }
            images.push((generation, buffer, image));
        }
        let (_, _, image) = images
            .iter()
            .find(|(gen, buf, _)| (*gen, *buf) == (generation, buffer))
            .ok_or_else(|| format!("buffer {buffer} was never given"))?;
        let size = (image.size.0, image.size.1).into();
        // Safety: the texture lives until the app is gone
        // (forget_app_buffers), and is only drawn by this context.
        Ok(unsafe {
            slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(image.texture(), size)
        }
        .build())
    }

    fn forget_app_buffers(&self, generation: u64) {
        let Ui::Gpu(g) = &self.ui else {
            return;
        };
        let mut images = self.app_images.borrow_mut();
        let (gone, kept): (Vec<_>, Vec<_>) =
            images.drain(..).partition(|(gen, _, _)| *gen == generation);
        *images = kept;
        g.with_compositor(|c| {
            for (_, _, i) in gone {
                c.release_rgba(i);
            }
        });
    }

    fn stream_bounds(&self, rect: [u32; 4]) {
        if let Some(v) = self.video.borrow_mut().as_mut() {
            v.set_bounds(rect);
            self.redraw_all.set(true);
        }
    }

    fn video_totals(&self) -> Option<crate::platform::video::FrameTotals> {
        self.video.borrow().as_ref().map(|v| v.totals)
    }

    fn video(&self, path: Option<&str>) {
        let (size, hdr) = {
            let d = self.display.borrow();
            (d.size(), d.hdr())
        };
        // The old frames' plane and framebuffers go first; its buffers are
        // kept for the next title.
        let old = self.video.borrow_mut().take();
        let had = old.is_some();
        if let Some(mut old) = old {
            if let Ui::Gpu(g) = &self.ui {
                g.with_compositor(|c| old.gl_release(c));
            }
            old.close(&mut self.display.borrow_mut());
            *self.spare.borrow_mut() = Some(old.into_spare());
        }
        let layer = path.and_then(|p| {
            match VideoLayer::open(
                std::path::Path::new(p),
                size,
                hdr,
                &mut self.spare.borrow_mut(),
            ) {
                Ok(v) => Some(v),
                Err(e) => {
                    log::error!("video: can't show {p}: {e}");
                    None
                }
            }
        });
        let stopped = layer.is_none() && had;
        *self.video.borrow_mut() = layer;
        if stopped {
            self.trim_post();
        }
        if stopped {
            self.redraw_all.set(true);
        }
        if path.is_none() {
            // The next title may well take the plane.
            self.planes_refused.set(false);
            self.gl_refused.set(false);
        }
        self.ui.window().request_redraw();
    }

    fn set_ui_mode(&self, mode: Mode) -> Result<(), String> {
        let r = self
            .display
            .borrow_mut()
            .set_ui_mode(mode)
            .map_err(|e| e.to_string());
        self.ui.window().request_redraw();
        r
    }
}
