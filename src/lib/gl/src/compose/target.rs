//! The final pass ([`Compositor::begin_target`]): the UI grabbed into a
//! texture, drawn into GBM buffers of the display's own, and those
//! buffers kept until the display no longer shows them.

use super::{Compositor, DmabufPlane, Target, TargetBo, NEXT_KEY, TARGET_BUFFERS};
use crate::ffi::*;
use glow::HasContext;
use std::os::fd::{AsFd, FromRawFd, OwnedFd};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

impl Compositor {
    /// The UI just drawn into the window's frame (FemtoVG's, not swapped),
    /// copied into a texture for [`Self::draw_ui`]. The context must be
    /// current; call it before [`Self::begin_target`].
    pub fn grab_ui(&mut self, size: (u32, u32)) -> Result<(), String> {
        unsafe {
            let gl = &self.gl;
            let active = gl.get_parameter_i32(glow::ACTIVE_TEXTURE);
            gl.active_texture(glow::TEXTURE0);
            let saved_tex = gl.get_parameter_texture(glow::TEXTURE_BINDING_2D);
            let (read, binding) = self.es.read_fb();
            let saved_read = gl.get_parameter_framebuffer(binding);
            let r = Self::screen_texture(gl, self.es, &mut self.ui_frame, size, false).map(|t| {
                gl.bind_texture(glow::TEXTURE_2D, Some(t));
                // Drawn larger where the UI is drawn below the screen's
                // size; the same pixels at 1:1.
                for k in [glow::TEXTURE_MIN_FILTER, glow::TEXTURE_MAG_FILTER] {
                    gl.tex_parameter_i32(glow::TEXTURE_2D, k, glow::LINEAR as i32);
                }
                gl.bind_framebuffer(read, None);
                gl.copy_tex_sub_image_2d(
                    glow::TEXTURE_2D,
                    0,
                    0,
                    0,
                    0,
                    0,
                    size.0 as i32,
                    size.1 as i32,
                );
            });
            gl.bind_framebuffer(read, saved_read);
            gl.bind_texture(glow::TEXTURE_2D, saved_tex);
            gl.active_texture(active as u32);
            r?;
            match gl.get_error() {
                glow::NO_ERROR => Ok(()),
                e => Err(format!("copying the UI failed (GL error {e:#x})")),
            }
        }
    }

    /// Start the final pass: one of the buffers of `fourcc` at `size` the
    /// display doesn't have, bound and cleared to `clear` (RGBA). Made the
    /// first time with one of `modifiers()` (those the display's plane
    /// takes; none or none that works: the driver's own layout for
    /// scanout). Buffers of another size go. Draw with [`Self::draw`] and
    /// [`Self::draw_ui`], then [`Self::end_target`].
    pub fn begin_target(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifiers: impl FnOnce() -> Vec<u64>,
        clear: [f32; 4],
    ) -> Result<(), String> {
        if self.bound.is_some() {
            return Err("a final pass is already under way".into());
        }
        self.drop_targets(|t| t.size != size);
        let ti = match self
            .targets
            .iter()
            .position(|t| t.fourcc == fourcc && t.size == size)
        {
            Some(i) => i,
            None => {
                let mods = modifiers();
                let mut bos = Vec::new();
                for _ in 0..2 {
                    match self.make_bo(size, fourcc, &mods) {
                        Ok(b) => bos.push(b),
                        Err(e) => {
                            for b in bos {
                                self.destroy_bo(b);
                            }
                            return Err(e);
                        }
                    }
                }
                log::info!(
                    "gl: final pass into {} {}x{} buffers, modifier {:#x}",
                    String::from_utf8_lossy(&fourcc.to_le_bytes()),
                    size.0,
                    size.1,
                    bos[0].buffer.modifier
                );
                self.targets.push(Target { fourcc, size, bos });
                self.targets.len() - 1
            }
        };
        let bi = match self.targets[ti].bos.iter().position(|b| !b.busy) {
            Some(i) => i,
            None if self.targets[ti].bos.len() < TARGET_BUFFERS => {
                // The layout the others got.
                let mods = [self.targets[ti].bos[0].buffer.modifier];
                let b = self.make_bo(size, fourcc, &mods)?;
                self.targets[ti].bos.push(b);
                self.targets[ti].bos.len() - 1
            }
            None => return Err("the display still has every buffer of the final pass".into()),
        };
        unsafe {
            let gl = &self.gl;
            for t in self.dead.drain(..) {
                gl.delete_texture(t);
            }
            let (draw, binding) = self.es.draw_fb();
            let saved = gl.get_parameter_framebuffer(binding);
            let mut cc = [0f32; 4];
            gl.get_parameter_f32_slice(glow::COLOR_CLEAR_VALUE, &mut cc);
            let scissor = gl.is_enabled(glow::SCISSOR_TEST);
            gl.bind_framebuffer(draw, Some(self.targets[ti].bos[bi].fbo));
            gl.disable(glow::SCISSOR_TEST);
            gl.color_mask(true, true, true, true);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            gl.clear_color(cc[0], cc[1], cc[2], cc[3]);
            if scissor {
                gl.enable(glow::SCISSOR_TEST);
            }
            self.bound = Some((ti, bi, saved));
        }
        self.y_dir = -1.0;
        Ok(())
    }

    /// The UI from [`Self::grab_ui`] over what the final pass drew so far,
    /// as it is (`signal` 0) or converted into the TV's HDR signal (1 PQ,
    /// 2 HLG).
    pub fn draw_ui(&mut self, screen: (u32, u32), signal: u8) -> Result<(), String> {
        let Some((t, _, _)) = self.ui_frame else {
            return Err("no UI grabbed".into());
        };
        unsafe {
            let saved = self.save();
            let gl = &self.gl;
            gl.viewport(0, 0, screen.0 as i32, screen.1 as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.disable(glow::STENCIL_TEST);
            gl.enable(glow::BLEND);
            gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(t));
            let p = &self.ui;
            gl.use_program(Some(p.program));
            gl.uniform_1_f32(p.y_dir.as_ref(), self.y_dir);
            gl.uniform_2_f32(p.loc[0].as_ref(), screen.0 as f32, screen.1 as f32);
            gl.uniform_4_f32(p.loc[1].as_ref(), 0.0, 0.0, screen.0 as f32, screen.1 as f32);
            // Copied from a window's frame: its rows go from the bottom up.
            gl.uniform_4_f32(p.loc[2].as_ref(), 0.0, 1.0, 1.0, -1.0);
            gl.uniform_1_i32(p.loc[3].as_ref(), 0);
            gl.uniform_1_i32(p.loc[4].as_ref(), signal as i32);
            self.es.quad(gl);
            let e = gl.get_error();
            self.restore(saved);
            match e {
                glow::NO_ERROR => Ok(()),
                e => Err(format!("drawing the UI failed (GL error {e:#x})")),
            }
        }
    }

    /// How long this GPU takes to blend one layer over a whole frame of
    /// `size` (what the UI mostly is: pictures, scrims and cards over each
    /// other) when it draws now and then, as menus do. The median of a few
    /// short bursts with rests between them, so that a GPU which only
    /// raises its clock under a steady load is timed at the clock menus
    /// get, not at its best. `fence`: [`crate::Gles::fence`]; waited for as
    /// the display does, since a driver may raise the clock for `glFinish`
    /// (i915 does).
    ///
    /// Takes a quarter of a second. Drawn into a buffer nothing shows. The
    /// context must be current; the textures and buffers stay until
    /// [`Self::trim_targets`].
    pub fn layer_time(
        &mut self,
        size: (u32, u32),
        modifiers: impl FnOnce() -> Vec<u64>,
        fence: impl Fn() -> Option<OwnedFd>,
    ) -> Result<Duration, String> {
        const BURSTS: usize = 5;
        const LAYERS: u32 = 4;
        const REST: Duration = Duration::from_millis(40);
        /// A GPU this slow is told apart by fewer bursts.
        const LONGEST: Duration = Duration::from_millis(400);
        self.grab_ui(size)?;
        self.begin_target(size, crate::XRGB8888, modifiers, [0.2, 0.3, 0.4, 1.0])?;
        // The clear and the copy aren't timed.
        unsafe { self.gl.finish() };
        let start = Instant::now();
        let mut times = Vec::new();
        let mut drawn = Ok(());
        while drawn.is_ok() && times.len() < BURSTS && start.elapsed() < LONGEST {
            std::thread::sleep(REST);
            let t = Instant::now();
            for _ in 0..LAYERS {
                drawn = drawn.and_then(|()| self.draw_ui(size, 0));
            }
            match fence() {
                Some(f) => wait(&f),
                None => unsafe { self.gl.finish() },
            }
            times.push(t.elapsed() / LAYERS);
        }
        let b = self.end_target()?;
        self.target_done(b.key, false);
        drawn?;
        times.sort();
        Ok(times[times.len() / 2])
    }

    /// End the final pass: its buffer, for the display (the GPU finishes it
    /// before the display shows it: implicit fences). Then
    /// [`Self::target_done`] with whether the display took it.
    pub fn end_target(&mut self) -> Result<crate::Buffer, String> {
        let (ti, bi, saved) = self.bound.take().ok_or("no final pass under way")?;
        self.y_dir = 1.0;
        unsafe {
            self.gl.bind_framebuffer(self.es.draw_fb().0, saved);
            self.gl.flush();
        }
        let b = &mut self.targets[ti].bos[bi];
        b.busy = true;
        Ok(b.buffer)
    }

    /// A buffer of the final pass went to the display (`shown`: it shows
    /// it now, until [`Self::released`]), or didn't (free again).
    pub fn target_done(&mut self, key: u64, shown: bool) {
        if let Some(b) = self.target_bo(key) {
            b.busy = shown;
        }
    }

    /// The display no longer shows this buffer: whether it is the final
    /// pass's (it may be drawn into again, or, let go of by
    /// [`Self::trim_targets`], goes with [`Self::take_gone`]).
    pub fn released(&mut self, key: u64) -> bool {
        if let Some(i) = self.retired.iter().position(|b| b.buffer.key == key) {
            let b = self.retired.swap_remove(i);
            self.gone.push(b);
            return true;
        }
        match self.target_bo(key) {
            Some(b) => {
                b.busy = false;
                true
            }
            None => false,
        }
    }

    /// Whether [`Self::take_gone`] has buffers to destroy.
    pub fn has_gone(&self) -> bool {
        !self.gone.is_empty()
    }

    /// Destroy the buffers let go of that [`Self::released`] gave back:
    /// their keys, for the display to let go of their framebuffers. The
    /// context must be current.
    pub fn take_gone(&mut self) -> Vec<u64> {
        let gone = std::mem::take(&mut self.gone);
        let keys = gone.iter().map(|b| b.buffer.key).collect();
        for b in gone {
            self.destroy_bo(b);
        }
        self.delete_dead();
        keys
    }

    /// Delete the textures let go of. The context must be current.
    fn delete_dead(&mut self) {
        for t in self.dead.drain(..) {
            unsafe { self.gl.delete_texture(t) };
        }
    }

    /// Let go of the final pass's buffers and the textures of the screen's
    /// size (no longer needed: back to SDR, video gone; made again when
    /// they are). Those the display still shows go once it doesn't
    /// ([`Self::released`]). The keys of the others, for the display to let
    /// go of their framebuffers. On a Raspberry Pi 3 all of it comes out of
    /// the contiguous memory the display, the GPU and the decoder share.
    pub fn trim_targets(&mut self) -> Vec<u64> {
        if self.bound.is_some() {
            return Vec::new();
        }
        let mut free = Vec::new();
        for t in self.targets.drain(..) {
            for b in t.bos {
                if b.busy {
                    self.retired.push(b);
                } else {
                    free.push(b);
                }
            }
        }
        let keys = free.iter().map(|b| b.buffer.key).collect();
        for b in free {
            self.destroy_bo(b);
        }
        for (t, _, _) in [
            self.frames[0].take(),
            self.frames[1].take(),
            self.subs.take(),
            self.ui_frame.take(),
        ]
            .into_iter()
            .flatten()
        {
            self.dead.push(t);
        }
        // Not left for the next frame the compositor draws: there may be
        // none for a long while.
        self.delete_dead();
        keys
    }

    fn target_bo(&mut self, key: u64) -> Option<&mut TargetBo> {
        self.targets
            .iter_mut()
            .flat_map(|t| t.bos.iter_mut())
            .find(|b| b.buffer.key == key)
    }

    /// Destroy the targets `which` picks (the display may still show one of
    /// their buffers: its framebuffer keeps the memory).
    pub(super) fn drop_targets(&mut self, which: impl Fn(&Target) -> bool) {
        let (gone, kept): (Vec<_>, Vec<_>) = self.targets.drain(..).partition(|t| which(t));
        self.targets = kept;
        for t in gone {
            for b in t.bos {
                self.destroy_bo(b);
            }
        }
    }

    pub(super) fn destroy_bo(&mut self, b: TargetBo) {
        unsafe { self.gl.delete_framebuffer(b.fbo) };
        self.dead.push(b.plane.texture);
        drop(b.plane);
        unsafe { (self.l.gbm.gbm_bo_destroy)(b.bo) };
    }

    /// A buffer for the display to show (scanout) and the GPU to draw into:
    /// with one of `modifiers` if the driver can, else its own layout.
    fn make_bo(
        &mut self,
        size: (u32, u32),
        fourcc: u32,
        modifiers: &[u64],
    ) -> Result<TargetBo, String> {
        let mods: Vec<u64> = modifiers
            .iter()
            .copied()
            .filter(|&m| m != crate::MOD_INVALID)
            .collect();
        let l = self.l.clone();
        let g = &l.gbm;
        let mut why = String::new();
        for with_mods in [true, false] {
            if with_mods && mods.is_empty() {
                continue;
            }
            let bo = unsafe {
                if with_mods {
                    (g.gbm_bo_create_with_modifiers)(
                        self.device,
                        size.0,
                        size.1,
                        fourcc,
                        mods.as_ptr(),
                        mods.len() as u32,
                    )
                } else {
                    (g.gbm_bo_create)(
                        self.device,
                        size.0,
                        size.1,
                        fourcc,
                        GBM_BO_USE_SCANOUT | GBM_BO_USE_RENDERING,
                    )
                }
            };
            if bo.is_null() {
                why = format!(
                    "gbm_bo_create {} {}x{}{} failed",
                    String::from_utf8_lossy(&fourcc.to_le_bytes()),
                    size.0,
                    size.1,
                    if with_mods {
                        " with the plane's modifiers"
                    } else {
                        ""
                    }
                );
                continue;
            }
            match self.wrap_bo(bo, size) {
                Ok(t) => return Ok(t),
                Err(e) => {
                    unsafe { (self.l.gbm.gbm_bo_destroy)(bo) };
                    why = e;
                }
            }
        }
        Err(why)
    }

    /// `bo` as a texture the GPU draws into through a framebuffer.
    fn wrap_bo(&mut self, bo: *mut std::ffi::c_void, size: (u32, u32)) -> Result<TargetBo, String> {
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        let buffer = unsafe { crate::describe_bo(&self.l.gbm, bo, key) };
        let fds = (0..buffer.planes as i32)
            .map(|p| {
                let fd = unsafe { (self.l.gbm.gbm_bo_get_fd_for_plane)(bo, p) };
                if fd < 0 {
                    Err(format!("gbm_bo_get_fd_for_plane({p}) failed"))
                } else {
                    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let planes: Vec<DmabufPlane> = fds
            .iter()
            .enumerate()
            .map(|(i, fd)| DmabufPlane {
                fd: fd.as_fd(),
                offset: buffer.offsets[i],
                pitch: buffer.pitches[i],
            })
            .collect();
        // EGL took what it needs of the fds: they go after this.
        let plane = self.plane(
            size,
            buffer.fourcc,
            buffer.modifier,
            &planes,
            glow::TEXTURE_2D,
        )?;
        unsafe {
            let gl = &self.gl;
            let fbo = match gl.create_framebuffer() {
                Ok(f) => f,
                Err(e) => {
                    self.dead.push(plane.texture);
                    return Err(e);
                }
            };
            let (draw, binding) = self.es.draw_fb();
            let saved = gl.get_parameter_framebuffer(binding);
            gl.bind_framebuffer(draw, Some(fbo));
            gl.framebuffer_texture_2d(
                draw,
                glow::COLOR_ATTACHMENT0,
                glow::TEXTURE_2D,
                Some(plane.texture),
                0,
            );
            let status = gl.check_framebuffer_status(draw);
            gl.bind_framebuffer(draw, saved);
            if status != glow::FRAMEBUFFER_COMPLETE {
                gl.delete_framebuffer(fbo);
                self.dead.push(plane.texture);
                return Err(format!(
                    "the GPU can't draw into {} buffers (framebuffer status {status:#x})",
                    String::from_utf8_lossy(&buffer.fourcc.to_le_bytes())
                ));
            }
            Ok(TargetBo {
                bo,
                buffer,
                plane,
                fbo,
                busy: false,
            })
        }
    }
}

/// Wait for a fence (readable once it signals), a second at most.
fn wait(fence: &OwnedFd) {
    use std::os::fd::AsRawFd;
    let mut p = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    unsafe { libc::poll(&mut p, 1, 1000) };
}
