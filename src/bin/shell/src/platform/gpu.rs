//! The UI drawn by the GPU (decision 0044): Slint's FemtoVG renderer on
//! OpenGL ES, with our own EGL context on a GBM device made on the
//! display's card (`matte_gl`). Each frame is drawn into a buffer of a GBM
//! surface, which the display flips to as it is
//! (`KmsDisplay::present_gpu`): no copy.
//!
//! Video under the UI is drawn into the same frame by the GPU when no
//! display plane takes it (`matte_gl::compose`): Slint calls us back once
//! the frame is cleared, before it draws the UI ([`GpuWindow::set_underlay`]).
//!
//! Where the frame can't be shown as FemtoVG drew it, a final pass on the
//! GPU makes the one the display shows ([`GpuWindow::render_post`],
//! `matte_gl::compose`): the UI plane above video on a plane (decision
//! 0017), the UI over the subtitles with its transparency; and, while the
//! TV is in HDR, the whole screen in a 10-bit buffer, video in the signal
//! as it is and the UI converted into it. The CPU never touches a pixel.
//!
//! Only where that pass can't be had (no buffer the GPU can draw into and
//! the display show), the frame is drawn, then read back
//! ([`GpuWindow::read_back`]) for the CPU as before, and only the rows
//! that changed are handed on.

use slint::platform::femtovg_renderer::{FemtoVGRenderer, OpenGLInterface};
use slint::platform::{Renderer, WindowAdapter};
use slint::{PhysicalSize, Window};
use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::num::NonZeroU32;
use std::os::fd::{AsFd, OwnedFd};
use std::rc::{Rc, Weak};
use matte_display::kms::{GpuBuffer, KmsDisplay};
use matte_gl::compose::Compositor;
use matte_gl::Gles;

/// Draws the video under the UI: the compositor, the screen's size.
type Underlay = Box<dyn Fn(&mut Compositor, (u32, u32))>;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// The context as FemtoVG sees it. While `readback` is set, a finished
/// frame isn't swapped: it is read into `pixels` (the surface's back
/// buffer is drawn again next time). While `hold` is, it isn't swapped
/// either, for the final pass to take it.
struct Context {
    gl: Rc<RefCell<Gles>>,
    readback: Rc<Cell<bool>>,
    hold: Rc<Cell<bool>>,
    pixels: Rc<RefCell<Vec<u8>>>,
}

unsafe impl OpenGLInterface for Context {
    fn ensure_current(&self) -> Result<(), Error> {
        Ok(self.gl.borrow().make_current()?)
    }

    fn swap_buffers(&self) -> Result<(), Error> {
        let gl = self.gl.borrow();
        if self.hold.get() {
            return Ok(());
        }
        if self.readback.get() {
            let size = gl.surface_size().ok_or("no surface")?;
            let mut px = self.pixels.borrow_mut();
            px.resize(size.0 as usize * size.1 as usize * 4, 0);
            return Ok(gl.read_pixels(size, &mut px)?);
        }
        Ok(gl.swap_buffers()?)
    }

    fn resize(&self, _: NonZeroU32, _: NonZeroU32) -> Result<(), Error> {
        // The surface is made again at the new size by the window.
        Ok(())
    }

    fn get_proc_address(&self, name: &CStr) -> *const std::ffi::c_void {
        self.gl.borrow().get_proc_address(name)
    }
}

pub struct GpuWindow {
    window: Window,
    renderer: FemtoVGRenderer,
    /// Video composition, if this GPU can (OpenGL ES 3, DMA-BUF import).
    /// Before `gl`: dropped while the context still exists.
    compositor: RefCell<Option<Compositor>>,
    underlay: RefCell<Option<Underlay>>,
    subtitles_underlay: RefCell<Option<Underlay>>,
    /// The frame being drawn has video under it.
    compose_now: Cell<bool>,
    /// The frame being drawn goes straight on the SDR UI plane (subtitles under UI).
    subtitles_now: Cell<bool>,
    /// The window surface's layout can go straight on the SDR UI plane.
    direct_ui_ok: Cell<bool>,
    // HDR overlay still being converted. Its target stays busy until
    // we present it or leave the video plane.
    pending_ui: RefCell<Option<(GpuBuffer, OwnedFd)>>,
    gl: Rc<RefCell<Gles>>,
    size: Cell<PhysicalSize>,
    needs_redraw: Cell<bool>,
    readback: Rc<Cell<bool>>,
    pixels: Rc<RefCell<Vec<u8>>>,
    /// The last frame read back (top-down rows, RGBA): rows equal to it
    /// didn't change.
    previous: RefCell<Vec<u8>>,
    /// Buffers of the surface the display has, by key (to give back).
    held: RefCell<Vec<u64>>,
    /// The display refused the GPU's buffers (`why`): every frame is read
    /// back and shown through the display's own buffers.
    no_scanout: RefCell<Option<String>>,
    hold: Rc<Cell<bool>>,
    /// The final pass failed (`why`): frames it would make are read back.
    no_post: RefCell<Option<String>>,
}

/// What the final pass makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Post {
    /// The whole screen for the primary plane: in the TV's HDR signal (1
    /// PQ, 2 HLG), 10-bit, or in SDR (0), the UI scaled to it.
    Screen { signal: u8 },
    /// The UI plane above video: the UI with its transparency, in the HDR
    /// signal if the TV is in one (0: SDR).
    UiPlane { signal: u8 },
}

/// What the final pass draws under the UI.
pub enum Under<'a> {
    Nothing,
    /// The video, as the underlay ([`GpuWindow::set_underlay`]) draws it.
    Video,
    With(&'a mut dyn FnMut(&mut Compositor, (u32, u32))),
}

impl WindowAdapter for GpuWindow {
    fn window(&self) -> &Window {
        &self.window
    }

    fn renderer(&self) -> &dyn Renderer {
        &self.renderer
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn set_size(&self, size: slint::WindowSize) {
        let sf = self.window.scale_factor();
        self.size.set(size.to_physical(sf));
        self.window
            .dispatch_event(slint::platform::WindowEvent::Resized {
                size: size.to_logical(sf),
            });
    }

    fn request_redraw(&self) {
        self.needs_redraw.set(true);
    }
}

/// The surface's format: ARGB, so that a frame read back over video keeps
/// its transparency; shown as XRGB (the display drops the alpha).
const FORMAT: u32 = matte_gl::ARGB8888;

impl GpuWindow {
    /// The GPU's context on `display`'s card, and a surface of its size.
    /// Fails, saying why, when the GPU can't draw: no Mesa, no driver for
    /// it, EGL failing, or only an OpenGL on the CPU.
    pub fn new(display: &KmsDisplay) -> Result<Rc<Self>, String> {
        let modifiers = display.primary_modifiers(matte_gl::XRGB8888);
        Self::on(display.card_fd(), display.size(), &modifiers, true, false)
    }

    /// The same on any DRM fd (a render node: headless runs, where frames
    /// are only read back), `cpu_ok`: accept an OpenGL on the CPU.
    pub fn on(
        fd: std::os::fd::BorrowedFd<'_>,
        size: (u32, u32),
        modifiers: &[u64],
        scanout: bool,
        cpu_ok: bool,
    ) -> Result<Rc<Self>, String> {
        let mut gl = Gles::new(fd, FORMAT, cpu_ok)?;
        gl.create_surface(size, modifiers, scanout)?;
        let compositor = match Compositor::new(&gl) {
            Ok(c) => Some(c),
            Err(e) => {
                log::warn!("gpu: video can't be composed by the GPU ({e}): the CPU does");
                None
            }
        };
        let gl = Rc::new(RefCell::new(gl));
        let readback = Rc::new(Cell::new(false));
        let hold = Rc::new(Cell::new(false));
        let pixels = Rc::new(RefCell::new(Vec::new()));
        let renderer = FemtoVGRenderer::new(Context {
            gl: gl.clone(),
            readback: readback.clone(),
            hold: hold.clone(),
            pixels: pixels.clone(),
        })
        .map_err(|e| format!("FemtoVG: {e}"))?;
        let g = Rc::new_cyclic(|w: &Weak<Self>| Self {
            window: Window::new(w.clone() as Weak<dyn WindowAdapter>),
            renderer,
            compositor: RefCell::new(compositor),
            underlay: RefCell::new(None),
            subtitles_underlay: RefCell::new(None),
            compose_now: Cell::new(false),
            subtitles_now: Cell::new(false),
            direct_ui_ok: Cell::new(true),
            pending_ui: RefCell::new(None),
            gl,
            size: Cell::new(PhysicalSize::new(size.0, size.1)),
            needs_redraw: Cell::new(true),
            readback,
            pixels,
            previous: RefCell::new(Vec::new()),
            held: RefCell::new(Vec::new()),
            no_scanout: RefCell::new(None),
            hold,
            no_post: RefCell::new(None),
        });
        // Video goes in once the frame is cleared, before the UI.
        let weak = Rc::downgrade(&g);
        let r = g.window.set_rendering_notifier(move |state, _| {
            if let slint::RenderingState::BeforeRendering = state {
                if let Some(g) = weak.upgrade() {
                    g.draw_underlay();
                }
            }
        });
        if let Err(e) = r {
            log::warn!("gpu: no rendering notifier ({e:?}): video composed by the CPU");
            g.compositor.borrow_mut().take();
        }
        Ok(g)
    }

    /// The GPU can draw video under the UI.
    pub fn can_compose(&self) -> bool {
        self.compositor.borrow().is_some()
    }

    /// And tone-map HDR video there for an SDR screen: 10-bit pictures,
    /// which OpenGL ES 2 doesn't draw (decision 0053).
    pub fn can_tone_map(&self) -> bool {
        self.compositor
            .borrow()
            .as_ref()
            .is_some_and(|c| c.ten_bit())
    }

    /// What draws the video under the UI, in frames drawn with
    /// [`Self::render_composed_and_present`].
    pub fn set_underlay(&self, f: impl Fn(&mut Compositor, (u32, u32)) + 'static) {
        *self.underlay.borrow_mut() = Some(Box::new(f));
    }

    /// What draws subtitles under the UI, in frames drawn straight into
    /// the window's ARGB8888 surface for the SDR UI plane.
    pub fn set_subtitles_underlay(&self, f: impl Fn(&mut Compositor, (u32, u32)) + 'static) {
        *self.subtitles_underlay.borrow_mut() = Some(Box::new(f));
    }

    fn draw_underlay(&self) {
        let Some(size) = self.gl.borrow().surface_size() else {
            return;
        };
        let underlay = if self.compose_now.get() {
            self.underlay.borrow()
        } else if self.subtitles_now.get() {
            self.subtitles_underlay.borrow()
        } else {
            return;
        };
        if let (Some(c), Some(f)) = (self.compositor.borrow_mut().as_mut(), underlay.as_ref()) {
            f(c, size);
        }
    }

    /// `f` with the compositor, its context current (to let go of what
    /// it holds).
    pub fn with_compositor<R>(&self, f: impl FnOnce(&mut Compositor) -> R) -> Option<R> {
        self.gl.borrow().make_current().ok()?;
        self.compositor.borrow_mut().as_mut().map(f)
    }

    /// Draw the video (the underlay) and the UI over it, and show them:
    /// `ahead`, without waiting until they are on screen.
    pub fn render_composed_and_present(
        &self,
        display: &mut KmsDisplay,
        ahead: bool,
    ) -> Result<(), String> {
        self.compose_now.set(true);
        let r = self.render_then(display, ahead);
        self.compose_now.set(false);
        r
    }

    /// "Mesa Intel(R) Graphics (MTL), OpenGL ES 3.2 Mesa 26.2.8".
    pub fn describe(&self) -> String {
        let gl = self.gl.borrow();
        format!("{}, {}", gl.renderer, gl.version)
    }

    pub fn has_active_animations(&self) -> bool {
        self.window.has_active_animations()
    }

    /// A redraw was asked for since the last frame (and is now taken).
    pub fn take_redraw(&self) -> bool {
        self.needs_redraw.take()
    }

    /// A new screen size: a new surface (the display's framebuffers of the
    /// old one go).
    pub fn resize(&self, display: &mut KmsDisplay, size: (u32, u32)) -> Result<(), String> {
        self.cancel_ui();
        self.give_back(display);
        display.forget_gpu_buffers();
        // The final pass's buffers are made again at the new size.
        if let Some(keys) = self.with_compositor(|c| c.trim_targets()) {
            display.forget_gpu_keys(&keys);
        }
        self.held.borrow_mut().clear();
        self.previous.borrow_mut().clear();
        let modifiers = display.primary_modifiers(matte_gl::XRGB8888);
        self.gl
            .borrow_mut()
            .create_surface(size, &modifiers, true)?;
        self.needs_redraw.set(true);
        Ok(())
    }

    /// How long the GPU takes to blend a layer of the screen
    /// (`Compositor::layer_time`), for the size to draw the UI at.
    pub fn layer_time(&self, display: &mut KmsDisplay) -> Result<std::time::Duration, String> {
        let r = self
            .with_compositor(|c| {
                c.layer_time(
                    display.size(),
                    || display.primary_modifiers(matte_gl::XRGB8888),
                    || self.gl.borrow().fence(),
                )
            })
            .ok_or("no compositor")
            .map_err(String::from)
            .and_then(|r| r);
        self.trim_post(display);
        r
    }

    /// Draw the UI and show it as it is, scaled by the display if it is
    /// smaller than the screen.
    pub fn render_and_present(&self, display: &mut KmsDisplay) -> Result<(), String> {
        self.render_then(display, false)
    }

    fn render_then(&self, display: &mut KmsDisplay, ahead: bool) -> Result<(), String> {
        self.readback.set(false);
        self.renderer.render().map_err(|e| e.to_string())?;
        // What the display waits for before it shows the frame (explicit
        // sync; None: the buffer's implicit fences).
        let fence = self.gl.borrow().fence();
        let b = self.gl.borrow().lock_front()?;
        let buffer = gpu_buffer(&b);
        self.held.borrow_mut().push(b.key);
        let fence = fence.as_ref().map(|f| f.as_fd());
        let r = if ahead {
            display.present_gpu_ahead(&buffer, fence)
        } else {
            display.present_gpu(&buffer, fence)
        };
        if r.is_err() {
            // Not shown: the surface's again.
            self.held.borrow_mut().retain(|&k| k != b.key);
            self.gl.borrow().release(b.key);
        }
        self.give_back(display);
        r.map_err(|e| e.to_string())
    }

    /// Buffers the display no longer shows go back to the surface, or to
    /// the final pass.
    pub fn give_back(&self, display: &mut KmsDisplay) {
        let gl = self.gl.borrow();
        let mut held = self.held.borrow_mut();
        let mut compositor = self.compositor.borrow_mut();
        for k in display.take_released() {
            if let Some(i) = held.iter().position(|&h| h == k) {
                held.swap_remove(i);
                gl.release(k);
            } else if let Some(c) = compositor.as_mut() {
                c.released(k);
            }
        }
        // Buffers of the final pass let go of while on screen (video gone).
        if let Some(c) = compositor.as_mut().filter(|c| c.has_gone()) {
            if gl.make_current().is_ok() {
                let keys = c.take_gone();
                display.forget_gpu_keys(&keys);
            }
        }
    }

    /// The final pass can make frames (it hasn't failed).
    pub fn can_post(&self) -> bool {
        self.can_compose() && self.no_scanout().is_none() && self.no_post.borrow().is_none()
    }

    /// The window's ARGB8888 surface can go straight onto the SDR UI plane
    /// without the final pass's `glCopyTexSubImage2D` and extra target buffer.
    pub fn can_direct_ui_plane(&self) -> bool {
        self.no_scanout().is_none() && self.direct_ui_ok.get()
    }

    /// Draw the UI (and any plane subtitles underneath) straight into the
    /// window's ARGB8888 surface for the SDR UI plane. `Ok(None)` if the UI
    /// plane does not accept the window surface's modifier (caller uses
    /// [`Self::render_post`] instead).
    pub fn render_ui_plane(
        &self,
        display: &KmsDisplay,
    ) -> Result<Option<(GpuBuffer, Option<OwnedFd>)>, String> {
        self.readback.set(false);
        self.hold.set(false);
        self.subtitles_now.set(true);
        let r = self.renderer.render().map_err(|e| e.to_string());
        self.subtitles_now.set(false);
        r?;
        let fence = self.gl.borrow().fence();
        let b = self.gl.borrow().lock_front()?;
        let ui_mods = display.ui_plane_modifiers(matte_gl::ARGB8888);
        if !ui_mods.is_empty()
            && b.modifier != matte_gl::MOD_INVALID
            && !ui_mods.contains(&b.modifier)
        {
            self.gl.borrow().release(b.key);
            self.direct_ui_ok.set(false);
            return Ok(None);
        }
        let buffer = gpu_buffer(&b);
        self.held.borrow_mut().push(b.key);
        Ok(Some((buffer, fence)))
    }

    /// A buffer of [`Self::render_ui_plane`] went to the display (`shown`),
    /// or didn't (released back to the window surface at once).
    pub fn ui_plane_done(&self, key: u64, shown: bool) {
        if !shown {
            let mut held = self.held.borrow_mut();
            if let Some(i) = held.iter().position(|&h| h == key) {
                held.swap_remove(i);
                self.gl.borrow().release(key);
            }
        }
    }

    pub fn cancel_ui(&self) {
        if let Some((b, _)) = self.pending_ui.take() {
            self.post_done(b.key, false);
        }
    }

    pub fn defer_ui(&self, b: GpuBuffer, fence: OwnedFd) {
        self.pending_ui.replace(Some((b, fence)));
    }

    /// Keep the previous UI on screen while the GPU finishes this one.
    /// When paused we can wait for the fence in the commit as usual.
    pub fn take_ui(&self, running: bool) -> Result<Option<(GpuBuffer, OwnedFd)>, ()> {
        if let Some((_, fence)) = self.pending_ui.borrow().as_ref() {
            if ui_must_wait(running, fence.as_fd()) {
                return Err(());
            }
        }
        Ok(self.pending_ui.take())
    }

    pub fn refuse_post(&self, why: String) {
        log::warn!("gpu: no final pass ({why}): the CPU makes those frames");
        *self.no_post.borrow_mut() = Some(why);
    }

    /// Let go of the final pass's buffers the display doesn't show (back
    /// to SDR, video gone: until it is needed again).
    pub fn trim_post(&self, display: &mut KmsDisplay) {
        self.cancel_ui();
        self.give_back(display);
        if let Some(keys) = self.with_compositor(|c| c.trim_targets()) {
            display.forget_gpu_keys(&keys);
        }
    }

    /// Draw the UI, then make with it the frame `post` says (what `under`
    /// draws under it), into a buffer of the final pass for the display,
    /// with the fence the GPU's drawing ends with (None: implicit sync).
    /// Then [`Self::post_done`] with whether the display took it.
    pub fn render_post(
        &self,
        display: &KmsDisplay,
        post: Post,
        under: Under<'_>,
    ) -> Result<(GpuBuffer, Option<OwnedFd>), String> {
        self.hold.set(true);
        let r = self.renderer.render().map_err(|e| e.to_string());
        self.hold.set(false);
        r?;
        let gl = self.gl.borrow();
        gl.make_current()?;
        let size = display.size();
        let mut c = self.compositor.borrow_mut();
        let c = c.as_mut().ok_or("no compositor")?;
        c.grab_ui(gl.surface_size().ok_or("no surface")?)?;
        let (fourcc, signal, clear) = match post {
            // Not the UI plane's format: the planes may take other layouts.
            Post::Screen { signal: 0 } => (matte_gl::XRGB8888, 0, [0.0, 0.0, 0.0, 1.0]),
            Post::Screen { signal } => (matte_gl::ARGB2101010, signal, [0.0, 0.0, 0.0, 1.0]),
            Post::UiPlane { signal } => (matte_gl::ARGB8888, signal, [0.0; 4]),
        };
        c.begin_target(
            size,
            fourcc,
            || match post {
                Post::Screen { signal: 0 } => display.primary_modifiers(fourcc),
                // Shown as XRGB2101010, as the display's own HDR buffers.
                Post::Screen { .. } => display.primary_modifiers(matte_gl::XRGB2101010),
                Post::UiPlane { .. } => display.ui_plane_modifiers(fourcc),
            },
            clear,
        )?;
        match under {
            Under::Nothing => {}
            Under::Video => {
                if let Some(f) = self.underlay.borrow().as_ref() {
                    f(c, size);
                }
            }
            Under::With(f) => f(c, size),
        }
        let drawn = c.draw_ui(size, signal);
        let b = c.end_target()?;
        if let Err(e) = drawn {
            c.target_done(b.key, false);
            return Err(e);
        }
        Ok((gpu_buffer(&b), gl.fence()))
    }

    /// A buffer of [`Self::render_post`] went to the display (`shown`), or
    /// didn't.
    pub fn post_done(&self, key: u64, shown: bool) {
        if let Some(c) = self.compositor.borrow_mut().as_mut() {
            c.target_done(key, shown);
        }
    }

    /// The whole screen made by the final pass ([`Post::Screen`]), shown.
    /// Whether it was: if not, why is logged and the next frames go
    /// another way (read back). `ahead`: without waiting until it is on
    /// screen.
    pub fn present_post(
        &self,
        display: &mut KmsDisplay,
        post: Post,
        under: Under<'_>,
        ahead: bool,
    ) -> bool {
        let (b, fence) = match self.render_post(display, post, under) {
            Ok(b) => b,
            Err(e) => {
                self.refuse_post(e);
                return false;
            }
        };
        let fence = fence.as_ref().map(|f| f.as_fd());
        let r = if ahead {
            display.present_gpu_ahead(&b, fence)
        } else {
            display.present_gpu(&b, fence)
        };
        self.post_done(b.key, r.is_ok());
        self.give_back(display);
        match r {
            Ok(()) => true,
            Err(e) => {
                self.refuse_post(format!("the display can't show its buffers: {e}"));
                false
            }
        }
    }

    pub fn no_scanout(&self) -> Option<String> {
        self.no_scanout.borrow().clone()
    }

    /// From now on every frame is read back: the display can't show the
    /// GPU's buffers.
    pub fn refuse_scanout(&self, why: String) {
        *self.no_scanout.borrow_mut() = Some(why);
    }

    /// Draw the UI and read it back: `row` is called with each row that
    /// changed since the last read (`all`: every row), top-down, as
    /// premultiplied RGBA. Returns the rows that changed, (start, end).
    pub fn read_back(
        &self,
        all: bool,
        mut row: impl FnMut(usize, &[[u8; 4]]),
    ) -> Result<Vec<(usize, usize)>, String> {
        self.readback.set(true);
        let r = self.renderer.render().map_err(|e| e.to_string());
        self.readback.set(false);
        r?;
        let (w, h) = self.gl.borrow().surface_size().ok_or("no surface")?;
        let (w, h) = (w as usize, h as usize);
        let px = self.pixels.borrow();
        let mut prev = self.previous.borrow_mut();
        let all = all || prev.len() != px.len();
        if prev.len() != px.len() {
            prev.resize(px.len(), 0);
        }
        let stride = w * 4;
        let mut changed: Vec<(usize, usize)> = Vec::new();
        for y in 0..h {
            // OpenGL's rows go from the bottom up.
            let src = &px[(h - 1 - y) * stride..(h - y) * stride];
            let old = &mut prev[y * stride..(y + 1) * stride];
            if !all && src == old {
                continue;
            }
            old.copy_from_slice(src);
            let rgba: &[[u8; 4]] =
                unsafe { std::slice::from_raw_parts(src.as_ptr() as *const [u8; 4], w) };
            row(y, rgba);
            match changed.last_mut() {
                Some(last) if last.1 == y => last.1 = y + 1,
                _ => changed.push((y, y + 1)),
            }
        }
        Ok(changed)
    }
}

/// A GPU buffer as the display takes it.
fn gpu_buffer(b: &matte_gl::Buffer) -> GpuBuffer {
    GpuBuffer {
        key: b.key,
        width: b.width,
        height: b.height,
        fourcc: b.fourcc,
        modifier: b.modifier,
        planes: b.planes,
        handles: b.handles,
        pitches: b.pitches,
        offsets: b.offsets,
    }
}

/// Rows (start, end) as damage rectangles of a `width` wide screen.
pub fn row_rects(rows: &[(usize, usize)], width: u32) -> Vec<(i32, i32, u32, u32)> {
    rows.iter()
        .map(|&(a, b)| (0, a as i32, width, (b - a) as u32))
        .collect()
}

/// A poll error goes through the normal KMS fence handling.
fn ui_must_wait(running: bool, fence: std::os::fd::BorrowedFd<'_>) -> bool {
    use std::os::fd::AsRawFd;
    let mut fd = libc::pollfd {
        fd: fence.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    running && unsafe { libc::poll(&mut fd, 1, 0) } == 0
}

#[test]
fn only_defer_an_unfinished_overlay_while_video_runs() {
    use std::io::Write;
    let (reader, mut writer) = std::os::unix::net::UnixStream::pair().unwrap();
    assert!(ui_must_wait(true, reader.as_fd()));
    assert!(!ui_must_wait(false, reader.as_fd()));
    writer.write_all(&[1]).unwrap();
    assert!(!ui_must_wait(true, reader.as_fd()));
}
