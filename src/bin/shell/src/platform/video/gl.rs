//! The video layer drawn by the GPU: under the UI in Slint's frame, or
//! the subtitles under the UI plane's buffer.

use super::*;

impl VideoLayer {
    /// The frame due, under the UI, by the GPU (in Slint's frame, before
    /// the UI): `screen` is the frame's size.
    pub fn gl_draw(
        &mut self,
        c: &mut matte_gl::compose::Compositor,
        screen: (u32, u32),
    ) -> Result<(), String> {
        use matte_gl::compose::{Frame, Subtitles, YuvDraw};
        let Some(slot) = self.shown else {
            return Ok(());
        };
        let encoding = |e| match e {
            Encoding::Bt601 => 0,
            Encoding::Bt709 => 1,
            Encoding::Bt2020 => 2,
        };
        if self.pidfd.is_none() {
            let pts = self.ring.pts_ns(slot);
            let new = self.gl_pixels != Some((slot, pts));
            self.gl_pixels = Some((slot, pts));
            let (w, h) = self.ring.size();
            let (src, dst) = self.pixels_placed(slot, screen);
            if let Some(f) = self.ring.yuv_pixels(slot) {
                // HDR for the shader to convert and tone-map, the
                // subtitles a layer over it.
                let (transfer, tone, peak) = f.hdr;
                let draw = YuvDraw {
                    src,
                    dst,
                    encoding: encoding(f.encoding),
                    full_range: f.full_range,
                    transfer,
                    tone,
                    peak_nits: peak as f32,
                };
                let subs = f.subtitles.map(|l| Subtitles {
                    pixels: self.ring.subtitle_buffer(l.buffer as usize),
                    stride: self.ring.stride(),
                    rows: l.rows,
                    new: new || self.gl_subs != Some(l),
                });
                self.gl_subs = f.subtitles;
                let r = c.draw(
                    screen,
                    Some(&Frame::Packed {
                        size: (w, h),
                        stride: self.ring.stride(),
                        pixels: self.ring.frame(slot),
                        new,
                        draw,
                    }),
                    subs,
                );
                if let Err(e) = &r {
                    self.gl_refused.get_or_insert_with(|| e.clone());
                }
                return r;
            }
            return c.draw(
                screen,
                Some(&Frame::Bgrx {
                    src,
                    dst,
                    size: (w, h),
                    stride: self.ring.stride(),
                    pixels: self.ring.frame(slot),
                    new,
                    // In HDR, the player's pixels are in the signal.
                    deep: self.hdr.is_some(),
                }),
                None,
            );
        }
        let f = self.ring.plane_frame(slot);
        let i = f.surface as usize;
        if let Err(e) = self.gl_surface(c, i) {
            self.gl_refused.get_or_insert_with(|| e.clone());
            return Err(e);
        }
        let draw = YuvDraw {
            src: f.src,
            dst: placed(self.bounds, f.dst, screen),
            encoding: encoding(f.encoding),
            full_range: f.full_range,
            transfer: f.hdr.map_or(0, |h| h.0),
            tone: f.hdr.map_or(0, |h| h.1),
            peak_nits: f.hdr.map_or(1000.0, |h| h.2 as f32),
        };
        let subs = f.subtitles.map(|l| {
            let new = self.gl_subs != Some(l);
            Subtitles {
                pixels: self.ring.subtitle_buffer(l.buffer as usize),
                stride: self.ring.stride(),
                rows: l.rows,
                new,
            }
        });
        self.gl_subs = f.subtitles;
        let surface = self.gl_surfaces[i].as_ref().expect("imported above");
        c.draw(screen, Some(&Frame::Yuv(surface, draw)), subs)
    }

    /// The subtitles of the frame on the video plane, for the GPU's UI
    /// plane buffer (under the UI): what [`Self::plane_subtitles_changed`]
    /// compares with from now on.
    pub fn gl_draw_subtitles(
        &mut self,
        c: &mut matte_gl::compose::Compositor,
        screen: (u32, u32),
    ) -> Result<(), String> {
        let Some(slot) = self.shown.filter(|_| self.pidfd.is_some()) else {
            return Ok(());
        };
        let layer = self.ring.plane_frame(slot).subtitles;
        self.subtitles = layer;
        let Some(l) = layer else {
            return Ok(());
        };
        let new = self.gl_subs != Some(l);
        self.gl_subs = Some(l);
        let subs = matte_gl::compose::Subtitles {
            pixels: self.ring.subtitle_buffer(l.buffer as usize),
            stride: self.ring.stride(),
            rows: l.rows,
            new,
        };
        c.draw(screen, None, Some(subs))
    }

    /// The frame due has other subtitles than the UI plane's buffer.
    pub fn plane_subtitles_changed(&self) -> bool {
        self.shown
            .filter(|_| self.pidfd.is_some())
            .is_some_and(|slot| self.ring.plane_frame(slot).subtitles != self.subtitles)
    }

    /// Surface `i` of the player's table imported for the compositor, the
    /// first time it is drawn. A new table lets go of the older ones.
    fn gl_surface(&mut self, c: &mut matte_gl::compose::Compositor, i: usize) -> Result<(), String> {
        use matte_gl::compose::DmabufPlane;
        let (gen, table) = self.ring.surfaces();
        if gen != self.gl_gen {
            for s in self.gl_surfaces.drain(..).flatten() {
                c.release(s);
            }
            self.gl_gen = gen;
        }
        if self.gl_surfaces.len() < table.len() {
            self.gl_surfaces.resize_with(table.len(), || None);
        }
        if self.gl_surfaces.get(i).is_some_and(|s| s.is_some()) {
            return Ok(());
        }
        let s = *table
            .get(i)
            .ok_or_else(|| format!("surface {i} isn't in the player's table"))?;
        if s.modifier >> 56 == MOD_VENDOR_BROADCOM {
            // The Pis' decoders (decision 0045): a plane shows these, the
            // shader's plane-by-plane import can't read them.
            return Err(format!(
                "the GPU can't draw {} in Broadcom's SAND layout",
                fourcc_name(s.fourcc)
            ));
        }
        if s.planes < 2 {
            return Err(format!("{} in {} plane", fourcc_name(s.fourcc), s.planes));
        }
        let pidfd = self.pidfd.as_ref().ok_or("not a plane ring")?;
        let fds = take_fds(pidfd, &s.fds[..2])?;
        let surface = c.import(
            (s.width, s.height),
            s.fourcc,
            s.modifier,
            [0, 1].map(|p| DmabufPlane {
                fd: fds[p].as_fd(),
                offset: s.offsets[p],
                pitch: s.pitches[p],
            }),
        )?;
        self.gl_surfaces[i] = Some(surface);
        Ok(())
    }

    /// Why the GPU can't draw the player's surfaces, once: the player is
    /// then asked for pixels, as when the display refuses its plane.
    pub fn take_gl_refused(&mut self) -> Option<String> {
        self.gl_refused.take()
    }

    /// The GPU's frame with this one is on screen: the plane frames before
    /// it are free for the player.
    pub fn gl_presented(&mut self) {
        if let (Some(slot), true) = (self.shown, self.pidfd.is_some()) {
            self.ring.release_shown_except(slot);
        }
    }

    /// Let go of the surfaces imported for the compositor (before the
    /// layer goes).
    pub fn gl_release(&mut self, c: &mut matte_gl::compose::Compositor) {
        for s in self.gl_surfaces.drain(..).flatten() {
            c.release(s);
        }
    }
}
