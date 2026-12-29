//! Drawing a frame and putting it on screen: by the GPU, by the CPU into
//! the shadow frame, or over the video layer.

use super::*;

/// The CPU's frame times since the last report (every 120 frames), and
/// whether one was on screen yet.
pub(super) struct CpuFrames {
    first_frame: bool,
    frames: u32,
    render_total: Duration,
    present_total: Duration,
    worst: Duration,
}

impl CpuFrames {
    pub(super) fn new() -> Self {
        Self {
            first_frame: true,
            frames: 0,
            render_total: Duration::ZERO,
            present_total: Duration::ZERO,
            worst: Duration::ZERO,
        }
    }
}

impl Kms {
    /// The UI drawn by the CPU over the video layer, the frame due shown
    /// with it. Whether the UI was drawn.
    pub(super) fn cpu_video_frame(&self, resized: bool) -> bool {
        let Ui::Software(window) = &self.ui else {
            unreachable!("the GPU draws above")
        };
        let width = self.size.get().0 as usize;
        let mut v = self.video.borrow_mut();
        let v = v.as_mut().unwrap();
        let ui = window.draw_if_needed(|renderer| {
            if resized || v.fresh {
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
                v.fresh = false;
            }
            let region = renderer.render(&mut v.overlay, width);
            let rects: Vec<(i32, i32, u32, u32)> = region
                .iter()
                .map(|(p, s)| (p.x, p.y, s.width, s.height))
                .collect();
            v.ui_rendered(&rects);
        });
        self.show_video(v, ui, false);
        ui
    }

    /// The UI drawn by the CPU into the shadow frame, what changed copied to
    /// the screen. Whether it was drawn.
    pub(super) fn cpu_frame(&self, resized: bool, stats: &mut CpuFrames) -> bool {
        let Ui::Software(window) = &self.ui else {
            unreachable!("the GPU draws above")
        };
        let width = self.size.get().0 as usize;
        let mut disp = self.display.borrow_mut();
        let redraw_all = self.redraw_all.replace(false);
        window.draw_if_needed(|renderer| {
            if resized || redraw_all {
                // Nothing of the old frame is reusable: draw it all.
                renderer.set_repaint_buffer_type(RepaintBufferType::NewBuffer);
                renderer.set_repaint_buffer_type(RepaintBufferType::ReusedBuffer);
            }
            let t = Instant::now();
            let mut shadow = self.shadow.borrow_mut();
            let region = renderer.render(&mut shadow, width);
            let rendered = t.elapsed();
            let damage: Vec<(i32, i32, u32, u32)> = region
                .iter()
                .map(|(p, s)| (p.x, p.y, s.width, s.height))
                .collect();
            let px: &[u32] = unsafe {
                std::slice::from_raw_parts(shadow.as_ptr() as *const u32, shadow.len())
            };
            if let Err(e) = disp.present_shadow(px, width, &damage) {
                log::error!("present failed: {e}");
            }
            if t.elapsed() > Duration::from_millis(17) {
                let area: u64 = damage.iter().map(|d| d.2 as u64 * d.3 as u64).sum();
                log::debug!(
                    "slow frame: render {rendered:?}, present {:?}, {} rects, {} kpx",
                    t.elapsed() - rendered,
                    damage.len(),
                    area / 1000
                );
            }
            // Frame-time stats, every 120 frames.
            stats.frames += 1;
            stats.render_total += rendered;
            stats.present_total += t.elapsed() - rendered;
            stats.worst = stats.worst.max(t.elapsed());
            if stats.frames == 120 {
                log::info!(
                    "frames: render avg {:?}, present avg {:?}, worst {:?}",
                    stats.render_total / stats.frames,
                    stats.present_total / stats.frames,
                    stats.worst
                );
                (stats.frames, stats.render_total, stats.present_total, stats.worst) =
                    (0, Duration::ZERO, Duration::ZERO, Duration::ZERO);
            }
            if stats.first_frame {
                log::info!(
                    "first frame on screen after {:?} (rendered in {:?})",
                    self.start.elapsed(),
                    t.elapsed()
                );
                stats.first_frame = false;
            }
        })
    }

    /// When the next refresh starts (from the last page flip) and half a
    /// refresh period: a frame is picked for the refresh closest to its
    /// timestamp (`vblank + half`), so a frame due just past vblank isn't
    /// pushed to the refresh after and dropped.
    pub(super) fn lead(&self) -> (Duration, Duration) {
        let mut d = self.display.borrow_mut();
        let half = Duration::from_secs_f64(0.5 / d.info.mode.refresh.max(1.0));
        let vblank = d
            .next_vblank()
            .map(|t| t.saturating_duration_since(Instant::now()))
            .unwrap_or(half);
        (vblank, half)
    }

    /// The frame of the video layer due at the coming refresh, with the UI
    /// over it (`ui`: the UI changed): on the video plane, or composed into
    /// the scanout buffer.
    /// `gl`: the GPU can compose instead, when the plane refuses a frame.
    fn show_video(&self, v: &mut VideoLayer, ui: bool, gl: bool) {
        let (vblank, half) = self.lead();
        let new = v.tick(vblank, half);
        if v.planes() && (new || (ui && v.on_plane())) {
            // The frame on the video plane as it is, the UI above.
            let mut disp = self.display.borrow_mut();
            if let PlaneOutcome::Refused(why) = v.present_planes(&mut disp, ui) {
                if gl {
                    // The GPU draws it (next frame); the player goes on.
                    log::info!("video: the display refused the video plane ({why})");
                    v.close(&mut disp);
                    v.use_gl();
                    if let Some(g) = self.gpu() {
                        g.window().request_redraw();
                    }
                    return;
                }
                self.planes_refused.set(true);
                v.close(&mut disp);
                // Black and the UI until the player sends pixels.
                if let Err(e) = disp.present_frame(|px, stride| v.compose(px, stride)) {
                    log::error!("present failed: {e}");
                }
                let _ = slint::invoke_from_event_loop(move || {
                    with_shell(|s| s.video_planes_refused(why));
                });
            }
        } else if new || ui {
            // Straight into the scanout buffer, one pass.
            if let Err(e) = self
                .display
                .borrow_mut()
                .present_frame(|px, stride| v.compose(px, stride))
            {
                log::error!("present failed: {e}");
            }
        }
    }

    /// One frame drawn by the GPU, if one is due: shown as it is, or made
    /// by its final pass where it can't be (the UI plane above video, the
    /// TV in HDR), or, where that can't be had either, read back for the
    /// CPU. Whether the UI was drawn.
    pub(super) fn gpu_frame(&self, g: &GpuWindow, resized: bool, scanned_out: &mut bool) -> bool {
        let redraw_all = self.redraw_all.replace(false);
        let wanted = g.take_redraw() | resized | redraw_all;
        let width = self.size.get().0;
        let signal = match self.display.borrow().hdr() {
            None => 0,
            Some(matte_display::hdr::Eotf::Pq) => 1,
            Some(matte_display::hdr::Eotf::Hlg) => 2,
        };
        let post = g.can_post();
        // The UI is drawn smaller than the screen (`ui_size`).
        let scaled = g.window().size() != PhysicalSize::new(width, self.size.get().1);
        // Video composed by the GPU: in SDR shown as drawn, in HDR through
        // the final pass (10-bit).
        let gl = g.can_compose() && g.no_scanout().is_none() && (signal == 0 || post);
        let mut video = self.video.borrow_mut();
        if let Some(v) = video.as_mut() {
            // Pixels, or surfaces no plane takes: the GPU composes them.
            if gl && !v.on_gpu() && (!v.planes() || !self.display.borrow().info.video_planes) {
                v.use_gl();
            }
            if gl && v.on_gpu() {
                let (vblank, half) = self.lead();
                let new = v.tick(vblank, half);
                let fresh = std::mem::take(&mut v.fresh);
                if !(new || wanted || fresh || resized) {
                    return false;
                }
                // The underlay borrows the layer while Slint draws.
                drop(video);
                let t = Instant::now();
                let mut disp = self.display.borrow_mut();
                // Only the video changed: the next frame is prepared
                // while this one waits for the screen. With the UI,
                // apps are told theirs is on screen: it must be.
                let ahead = new && !(wanted || fresh || resized);
                let shown = if signal != 0 || scaled {
                    // Video at the screen's size, the UI scaled over it.
                    let ahead = ahead && signal == 0;
                    g.present_post(&mut disp, Post::Screen { signal }, Under::Video, ahead)
                } else {
                    match g.render_composed_and_present(&mut disp, ahead) {
                        Ok(()) => true,
                        Err(e) => {
                            log::warn!("gpu: the display can't show the GPU's buffers ({e}); reading frames back");
                            g.refuse_scanout(e);
                            false
                        }
                    }
                };
                drop(disp);
                if let Some(v) = self.video.borrow_mut().as_mut() {
                    v.gl_presented();
                    if !shown {
                        // The next frame goes another way: all of the UI.
                        v.fresh = true;
                    }
                    if let Some(why) = v.take_gl_refused() {
                        // RGB pixels from the player, as when no plane
                        // takes its frames and the GPU can't either.
                        self.planes_refused.set(true);
                        self.gl_refused.set(true);
                        let _ = slint::invoke_from_event_loop(move || {
                            with_shell(|s| s.video_planes_refused(why));
                        });
                    }
                }
                if shown {
                    *scanned_out = true;
                    self.log_frame(t);
                }
                return true;
            }
            if (post || (signal == 0 && g.can_direct_ui_plane()))
                && v.planes()
                && self.display.borrow().info.video_planes
            {
                drop(video);
                if let Some(drew) = self.gpu_planes_frame(g, wanted || resized, signal) {
                    *scanned_out = true;
                    return drew;
                }
                if scaled {
                    return self.draw_full_size(g);
                }
                video = self.video.borrow_mut();
                let Some(v) = video.as_mut() else {
                    return false;
                };
                let all = std::mem::take(&mut v.fresh) || resized || *scanned_out;
                let drew = wanted || all;
                if drew {
                    let w = width as usize;
                    match g.read_back(all, |y, row| v.set_overlay_row(y * w, row)) {
                        Ok(rows) => v.ui_rendered(&row_rects(&rows, width)),
                        Err(e) => log::error!("gpu: drawing the UI failed: {e}"),
                    }
                    *scanned_out = false;
                }
                self.show_video(v, drew, gl);
                return drew;
            }
            if scaled {
                return self.draw_full_size(g);
            }
            let all = std::mem::take(&mut v.fresh) || resized || *scanned_out;
            let drew = wanted || all;
            if drew {
                let w = width as usize;
                match g.read_back(all, |y, row| v.set_overlay_row(y * w, row)) {
                    Ok(rows) => v.ui_rendered(&row_rects(&rows, width)),
                    Err(e) => log::error!("gpu: drawing the UI failed: {e}"),
                }
                *scanned_out = false;
            }
            self.show_video(v, drew, gl);
            return drew;
        }
        drop(video);
        if !wanted {
            return false;
        }
        let t = Instant::now();
        let mut disp = self.display.borrow_mut();
        if signal != 0 && post && g.present_post(&mut disp, Post::Screen { signal }, Under::Nothing, false)
        {
            *scanned_out = true;
            self.log_frame(t);
            return true;
        }
        let readback = disp.hdr().is_some() || g.no_scanout().is_some();
        if !readback && scaled {
            // Scaled by the display, for nothing, else by the GPU.
            let mut shown = false;
            if disp.may_scale() {
                match g.render_and_present(&mut disp) {
                    Ok(()) => shown = true,
                    Err(e) => log::info!("gpu: the display doesn't scale the UI ({e}): the GPU does"),
                }
            }
            let screen = Post::Screen { signal: 0 };
            if shown || g.present_post(&mut disp, screen, Under::Nothing, false) {
                *scanned_out = true;
                self.log_frame(t);
                return true;
            }
        }
        if scaled {
            return self.draw_full_size(g);
        }
        if !readback {
            match g.render_and_present(&mut disp) {
                Ok(()) => {
                    *scanned_out = true;
                    self.log_frame(t);
                    return true;
                }
                Err(e) => {
                    // Shown through our own buffers from now on.
                    log::warn!(
                        "gpu: the display can't show the GPU's buffers ({e}); reading frames back"
                    );
                    g.refuse_scanout(e);
                }
            }
        }
        let all = std::mem::take(scanned_out) || resized || redraw_all;
        let mut shadow = self.shadow.borrow_mut();
        let w = width as usize;
        let rows = g.read_back(all, |y, row| {
            for (o, p) in shadow[y * w..(y + 1) * w].iter_mut().zip(row) {
                *o = Xrgb((p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32);
            }
        });
        match rows {
            Ok(rows) => {
                let px: &[u32] = unsafe {
                    std::slice::from_raw_parts(shadow.as_ptr() as *const u32, shadow.len())
                };
                if let Err(e) = disp.present_shadow(px, w, &row_rects(&rows, width)) {
                    log::error!("present failed: {e}");
                }
                self.log_frame(t);
                true
            }
            Err(e) => {
                log::error!("gpu: drawing the UI failed: {e}");
                false
            }
        }
    }

    /// The CPU makes this frame, from the UI read back at the screen's size:
    /// the next one is drawn at it. Nothing was drawn.
    fn draw_full_size(&self, g: &GpuWindow) -> bool {
        self.full_size.set(true);
        self.redraw_all.set(true);
        g.window().request_redraw();
        false
    }

    /// Video on its plane, the UI plane's buffer drawn by the GPU (directly
    /// into the window's ARGB8888 surface in SDR, or through the final pass
    /// in HDR): drawn again when the UI or the subtitles changed, the plane
    /// commit made when that or the frame did. Whether the UI was drawn;
    /// None if neither GPU path worked (the CPU takes over).
    fn gpu_planes_frame(&self, g: &GpuWindow, wanted: bool, signal: u8) -> Option<bool> {
        let (new, redraw, running) = {
            let mut video = self.video.borrow_mut();
            let v = video.as_mut()?;
            let (vblank, half) = self.lead();
            let new = v.tick(vblank, half);
            let fresh = std::mem::take(&mut v.fresh);
            let redraw = wanted || fresh || !v.on_plane() || v.plane_subtitles_changed();
            if fresh || !v.on_plane() {
                g.cancel_ui();
            }
            (new, redraw, v.running() && v.on_plane() && !fresh)
        };
        // The UI drawn smaller than the screen: the final pass scales it,
        // over subtitles at the screen's size.
        let scaled = {
            let (w, h) = self.size.get();
            g.window().size() != PhysicalSize::new(w, h)
        };
        let defer =
            running && (signal != 0 || scaled) && self.display.borrow().info.driver == "vc4";
        let pending = g.take_ui(defer);
        if redraw && !matches!(pending, Ok(None)) {
            g.window().request_redraw();
        }
        let draw = redraw && matches!(pending, Ok(None));
        if !(new || draw || matches!(pending, Ok(Some(_)))) {
            return Some(false);
        }
        let t = Instant::now();
        let mut direct = false;
        let ui = if let Ok(Some((b, fence))) = pending {
            Some((b, Some(fence)))
        } else if draw {
            let direct_res = if signal == 0 && !scaled && g.can_direct_ui_plane() {
                match g.render_ui_plane(&self.display.borrow()) {
                    Ok(Some(res)) => {
                        direct = true;
                        Some(res)
                    }
                    Ok(None) => None,
                    Err(e) => {
                        log::warn!("gpu: direct UI plane failed ({e}); using final pass");
                        None
                    }
                }
            } else {
                None
            };
            if let Some(res) = direct_res {
                Some(res)
            } else if g.can_post() {
                let mut video = self.video.borrow_mut();
                let v = video.as_mut()?;
                let mut subtitles = |c: &mut matte_gl::compose::Compositor, size| {
                    if let Err(e) = v.gl_draw_subtitles(c, size) {
                        log::warn!("video: the GPU can't draw the subtitles: {e}");
                    }
                };
                match g.render_post(
                    &self.display.borrow(),
                    Post::UiPlane { signal },
                    Under::With(&mut subtitles),
                ) {
                    Ok((b, Some(fence))) if defer => {
                        g.defer_ui(b, fence);
                        None
                    }
                    Ok((b, fence)) => Some((b, fence)),
                    Err(e) => {
                        g.refuse_post(e);
                        v.fresh = true;
                        return None;
                    }
                }
            } else {
                if let Some(v) = self.video.borrow_mut().as_mut() {
                    v.fresh = true;
                }
                return None;
            }
        } else {
            None
        };
        if !new && ui.is_none() {
            return Some(false);
        }
        let (ui, fence) = match ui {
            Some((b, f)) => (Some(b), f),
            None => (None, None),
        };
        let mut video = self.video.borrow_mut();
        let v = video.as_mut()?;
        let mut disp = self.display.borrow_mut();
        let (outcome, up) =
            v.present_planes_gpu(&mut disp, ui, fence.as_ref().map(std::os::fd::AsFd::as_fd));
        if let Some(b) = ui {
            if direct {
                g.ui_plane_done(b.key, up);
            } else {
                g.post_done(b.key, up);
            }
        }
        g.give_back(&mut disp);
        match outcome {
            PlaneOutcome::Shown => self.log_frame(t),
            PlaneOutcome::Refused(why) => {
                // The GPU draws it (next frame); the player goes on.
                log::info!("video: the display refused the video plane ({why})");
                g.cancel_ui();
                v.close(&mut disp);
                v.use_gl();
                g.window().request_redraw();
            }
        }
        Some(up)
    }

    /// The GPU's window, when it draws the UI.
    fn gpu(&self) -> Option<&GpuWindow> {
        match &self.ui {
            Ui::Gpu(g) => Some(g),
            Ui::Software(_) => None,
        }
    }

    /// A GPU frame (drawn at `t`) is on screen: the first one, slow ones
    /// and, every 120, their times are logged.
    fn log_frame(&self, t: Instant) {
        let took = t.elapsed();
        if self.gpu_first.replace(false) {
            log::info!(
                "first frame on screen after {:?} (drawn by the GPU in {took:?})",
                self.start.elapsed()
            );
        }
        if took > Duration::from_millis(17) {
            log::debug!("slow GPU frame: {took:?}");
        }
        let (n, total, worst) = self.gpu_stats.get();
        let (n, total, worst) = (n + 1, total + took, worst.max(took));
        if n == 120 {
            log::info!(
                "frames: drawn and shown by the GPU in {:?} on average, worst {worst:?}",
                total / n
            );
            self.gpu_stats.set((0, Duration::ZERO, Duration::ZERO));
        } else {
            self.gpu_stats.set((n, total, worst));
        }
    }
}
