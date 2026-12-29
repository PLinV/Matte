//! Device backend: the shell owns the display through KMS and reads input
//! straight from evdev. Slint is used only as a renderer: it draws, on the
//! GPU (`platform::gpu`, decision 0044) or the CPU, and we decide when to
//! flip.

use crate::app::{DisplayState, Host};
use crate::platform::gpu::{row_rects, GpuWindow, Post, Under};
use crate::platform::ui_size;
use crate::platform::video::{PlaneOutcome, VideoLayer};
use crate::platform::Xrgb;
use crate::{services, with_shell, AppWindow};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize};
use std::cell::{Cell, RefCell};
use std::ops::ControlFlow;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use matte_display::kms::KmsDisplay;
use matte_display::Mode;
use matte_input::{EvdevReader, InputDevice, InputEvent};
use matte_policy::{DisplayPolicy, Keymap, TextMap};
use matte_settings::{KeyboardLayout, MenuSharpness};

mod frame;
mod host;

use frame::CpuFrames;
use host::KmsHost;
enum Event {
    Input(InputEvent),
    /// The remotes, keyboards and controllers in use changed.
    Devices(Vec<InputDevice>),
    Invoke(Box<dyn FnOnce() + Send>),
    Quit,
}

const FPS_SAMPLE: Duration = Duration::from_secs(1);

struct UiFps {
    since: Instant,
    frames: u32,
    /// The time the frames took together, and the longest.
    total: Duration,
    worst: Duration,
    displayed: Option<UiRate>,
    label_redraw: bool,
}

/// What the overlay shows of the last second: the frames drawn, and how
/// long one took on average and at worst, from the start of its drawing
/// until it was on screen (the wait for the refresh included), in tenths of
/// a millisecond. None: no frame was drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct UiRate {
    fps: i32,
    took: Option<(u32, u32)>,
}

impl UiRate {
    /// "16.4 ms (max 33.1)", or nothing.
    fn time_label(self) -> String {
        let ms = |t: u32| f64::from(t) / 10.0;
        self.took
            .map(|(avg, worst)| format!("{:.1} ms (max {:.1})", ms(avg), ms(worst)))
            .unwrap_or_default()
    }
}

impl UiFps {
    fn new(now: Instant) -> Self {
        Self {
            since: now,
            frames: 0,
            total: Duration::ZERO,
            worst: Duration::ZERO,
            displayed: None,
            label_redraw: false,
        }
    }

    /// `drew`: how long the UI's frame took, if one was drawn. What to show,
    /// when it changed.
    fn update(&mut self, now: Instant, drew: Option<Duration>) -> Option<UiRate> {
        if let Some(took) = drew {
            if !std::mem::take(&mut self.label_redraw) {
                self.frames += 1;
                self.total += took;
                self.worst = self.worst.max(took);
            }
        }
        let elapsed = now.duration_since(self.since);
        let rate = if elapsed >= FPS_SAMPLE {
            self.since = now;
            let frames = std::mem::take(&mut self.frames);
            let (total, worst) = (
                std::mem::take(&mut self.total),
                std::mem::take(&mut self.worst),
            );
            let tenths = |d: Duration| (d.as_secs_f64() * 10_000.0).round() as u32;
            UiRate {
                fps: (f64::from(frames) / elapsed.as_secs_f64()).round() as i32,
                took: (frames > 0).then(|| (tenths(total / frames), tenths(worst))),
            }
        } else if self.displayed.is_none() {
            UiRate { fps: 0, took: None }
        } else {
            return None;
        };
        if self.displayed == Some(rate) {
            return None;
        }
        self.displayed = Some(rate);
        // Updating the label requests a redraw of its own. Discount one draw
        // so the counter can settle at zero when nothing else is changing.
        self.label_redraw = true;
        Some(rate)
    }
}

struct Proxy(Sender<Event>);

impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Event::Quit)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
    fn invoke_from_event_loop(
        &self,
        f: Box<dyn FnOnce() + Send>,
    ) -> Result<(), slint::EventLoopError> {
        self.0
            .send(Event::Invoke(f))
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

/// What draws the UI.
#[derive(Clone)]
enum Ui {
    /// Slint's software renderer, into a RAM frame.
    Software(Rc<MinimalSoftwareWindow>),
    /// FemtoVG on OpenGL ES.
    Gpu(Rc<GpuWindow>),
}

impl Ui {
    fn window(&self) -> &slint::Window {
        match self {
            Ui::Software(w) => w,
            Ui::Gpu(g) => g.window(),
        }
    }

    fn adapter(&self) -> Rc<dyn WindowAdapter> {
        match self {
            Ui::Software(w) => w.clone(),
            Ui::Gpu(g) => g.clone(),
        }
    }

    fn has_active_animations(&self) -> bool {
        match self {
            Ui::Software(w) => w.has_active_animations(),
            Ui::Gpu(g) => g.has_active_animations(),
        }
    }
}

struct Kms {
    ui: Ui,
    display: Rc<RefCell<KmsDisplay>>,
    /// The frame, in ordinary (cached) memory: Slint renders here, then the
    /// changed rectangles are copied to the scanout buffer. See
    /// `KmsDisplay::present_shadow` for why.
    shadow: RefCell<Vec<Xrgb>>,
    /// Size of `shadow` (the display's, until a resolution change).
    size: Cell<(u32, u32)>,
    /// The size the UI is drawn at (`platform::ui_size`): the viewer's
    /// choice, and what the GPU's time gives on Auto (its key, a layer's
    /// time in microseconds).
    sharpness: Cell<MenuSharpness>,
    layer_us: RefCell<Option<(String, u64)>>,
    /// This title's frames take the CPU: the UI at the screen's size, for
    /// it to be read back.
    full_size: Cell<bool>,
    /// `layer_us` is in the settings (or there is nothing to save).
    layer_saved: Cell<bool>,
    blanked: Rc<Cell<bool>>,
    /// Video playing under the UI, see `platform::video`.
    video: Rc<RefCell<Option<VideoLayer>>>,
    /// The UI must be drawn whole into the shadow (video just stopped).
    redraw_all: Rc<Cell<bool>>,
    /// The display refused the video plane for this title.
    planes_refused: Rc<Cell<bool>>,
    /// The GPU can't draw this title's frames: it doesn't compose them.
    gl_refused: Rc<Cell<bool>>,
    layouts: [Option<TextMap>; 3],
    shortcuts: Keymap,
    /// GPU frames: none shown yet; frames, their time and the worst,
    /// since the last report.
    gpu_first: Cell<bool>,
    gpu_stats: Cell<(u32, Duration, Duration)>,
    start: Instant,
    tx: Sender<Event>,
    rx: RefCell<Option<Receiver<Event>>>,
}

impl Platform for Kms {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.ui.adapter())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.tx.clone())))
    }

    fn run_event_loop(&self) -> Result<(), slint::PlatformError> {
        let rx = self
            .rx
            .borrow_mut()
            .take()
            .ok_or("event loop already ran")?;
        let mut cpu_frames = CpuFrames::new();
        let mut ui_fps = None;
        // The GPU's last frame was shown as it is: a frame read back next
        // must be read whole (the RAM copies missed the ones in between).
        let mut scanned_out = false;
        loop {
            slint::platform::update_timers_and_animations();
            let show_ui_fps =
                !self.blanked.get() && with_shell(|s| s.show_ui_fps()).unwrap_or(false);
            if show_ui_fps {
                ui_fps.get_or_insert_with(|| UiFps::new(Instant::now()));
            }

            // A new resolution (Settings > Resolution): new frame size and scale.
            let resized = self.follow_size();

            let playing_video = self.video.borrow().is_some();
            let drawing = Instant::now();
            let drew_ui = if let (Ui::Gpu(g), false) = (&self.ui, self.blanked.get()) {
                self.gpu_frame(g, resized, &mut scanned_out)
            } else if playing_video && !self.blanked.get() {
                self.cpu_video_frame(resized)
            } else if !self.blanked.get() {
                self.cpu_frame(resized, &mut cpu_frames)
            } else {
                false
            };

            let took = drew_ui.then(|| drawing.elapsed());
            if drew_ui {
                // On screen (presenting waits for the flip): sandboxed apps
                // may draw their next frame, apps drawing with the GPU get
                // back the buffers no longer shown.
                crate::apps::sandbox::presented();
                with_shell(|s| s.apps_presented());
            }

            let fps_update = if show_ui_fps {
                ui_fps
                    .as_mut()
                    .and_then(|fps| fps.update(Instant::now(), took))
                    .map(|r| (r.fps, r.time_label()))
            } else {
                ui_fps.take().map(|_| (-1, String::new()))
            };
            if let Some((fps, time)) = &fps_update {
                with_shell(|s| s.set_ui_fps(*fps, time));
            }

            let timeout = self.timeout(playing_video, fps_update.is_some(), ui_fps.as_ref());
            let first = match rx.recv_timeout(timeout) {
                Ok(ev) => Some(ev),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            };
            // Bring Slint's clock to now before anything changes a property:
            // an animation starts at the clock's time when its property
            // changes, and the clock was last set before this wait (up to a
            // second ago). Without this, a key pressed after a pause starts
            // animations in the past and they jump straight to their end.
            slint::platform::update_timers_and_animations();
            for ev in first.into_iter().chain(rx.try_iter()) {
                if self.handle(ev).is_break() {
                    return Ok(());
                }
            }
        }
    }
}

impl Kms {
    /// Follows the display to a new size: a new shadow frame, GPU surface
    /// and scale. Whether the size changed.
    fn follow_size(&self) -> bool {
        let size = self.display.borrow().size();
        let resized = size != self.size.get();
        if resized {
            self.size.set(size);
            *self.shadow.borrow_mut() = vec![Xrgb(0); (size.0 * size.1) as usize];
        }
        let window = self.ui.window();
        if let Ui::Gpu(g) = &self.ui {
            let wanted = self.ui_size(g, size);
            let scaled = self.display.borrow().hdr().is_some()
                && self.display.borrow().info.driver == "vc4"
                && self.display.borrow().info.video_planes
                && self.video.borrow().as_ref().is_some_and(VideoLayer::planes)
                && g.can_post();
            let overlay = overlay_size(size, scaled);
            let target = if overlay.1 < wanted.1 { overlay } else { wanted };
            if resized || window.size() != PhysicalSize::new(target.0, target.1) {
                let resize = g.resize(&mut self.display.borrow_mut(), target);
                if let Err(e) = resize {
                    log::error!("gpu: no surface at {}x{}: {e}", target.0, target.1);
                    if target != size {
                        g.refuse_post(e);
                        if let Err(e) = g.resize(&mut self.display.borrow_mut(), size) {
                            log::error!("gpu: restoring the native surface failed: {e}");
                        }
                        fit_window(window, size);
                        return true;
                    }
                }
                fit_window(window, target);
                return true;
            }
        } else if resized {
            fit_window(window, size);
        }
        resized
    }

    /// The size to draw the UI at on a screen of `size`. Below it, the final
    /// pass must work: it scales the UI where the display doesn't, and puts
    /// it over video.
    fn ui_size(&self, g: &GpuWindow, size: (u32, u32)) -> (u32, u32) {
        if self.video.borrow().is_none() {
            self.full_size.set(false);
        }
        if !ui_size::scalable(size) || !g.can_post() || self.full_size.get() {
            return size;
        }
        if let Some(s) = with_shell(|s| s.menu_sharpness()) {
            self.sharpness.set(s);
        }
        if let Some(chosen) = ui_size::chosen(self.sharpness.get(), size) {
            return chosen;
        }
        // The menus' refresh rate: a video's own must not change the size.
        let hz = self.display.borrow().ui_mode.refresh;
        let key = format!("{} {}x{}", g.describe(), size.0, size.1);
        let known = self.layer_us.borrow().clone().filter(|(k, _)| *k == key);
        let us = match known {
            Some((_, us)) => us,
            None => {
                let us = match g.layer_time(&mut self.display.borrow_mut()) {
                    Ok(t) => {
                        self.layer_saved.set(false);
                        t.as_micros() as u64
                    }
                    Err(e) => {
                        // Not asked again until the next boot: as a GPU too
                        // slow for more.
                        log::warn!("gpu: can't be timed ({e}): the UI is drawn at its smallest");
                        u32::MAX as u64
                    }
                };
                log::info!("gpu: {us} us to blend a layer of {}x{}", size.0, size.1);
                *self.layer_us.borrow_mut() = Some((key, us));
                us
            }
        };
        // The shell may not be there yet on the first frame.
        if !self.layer_saved.get() {
            let measured = self.layer_us.borrow().clone();
            if let Some(m) = measured {
                self.layer_saved.set(with_shell(|s| s.gpu_measured(m)).is_some());
            }
        }
        ui_size::auto(size, hz, Duration::from_micros(us))
    }

    /// How long the loop may wait for an event: not at all while animating,
    /// until the next video frame or timer otherwise, and no later than the
    /// next UI FPS sample (`fps_updated`: its label must be drawn now).
    fn timeout(
        &self,
        playing_video: bool,
        fps_updated: bool,
        ui_fps: Option<&UiFps>,
    ) -> Duration {
        let timeout = if self.ui.has_active_animations() && !self.blanked.get() {
            Duration::ZERO
        } else if playing_video && self.video.borrow().as_ref().is_some_and(|v| v.running()) {
            let (vblank, half) = self.lead();
            if self
                .video
                .borrow()
                .as_ref()
                .is_some_and(|v| v.has_due(vblank + half))
            {
                Duration::ZERO
            } else if vblank <= Duration::from_millis(4) {
                // Step just past the upcoming vblank rather than waking in
                // the 1 ms deadzone before it or overshooting by 3 ms.
                vblank + Duration::from_micros(250)
            } else {
                // Frames are due every few milliseconds; presenting waits
                // for the refresh.
                Duration::from_millis(3)
            }
        } else {
            // Idle, or video paused (or not started): no frame falls
            // due with time. A frame published meanwhile (a seek while
            // paused) comes with `PlayerEvent::Frame`, which wakes the
            // loop like any message.
            slint::platform::duration_until_next_timer_update()
                .unwrap_or(Duration::from_secs(1))
                .min(Duration::from_secs(1))
        };
        if fps_updated {
            // The new label needs a redraw even when the UI is idle.
            Duration::ZERO
        } else if let Some(fps) = ui_fps {
            timeout.min(FPS_SAMPLE.saturating_sub(fps.since.elapsed()))
        } else {
            timeout
        }
    }

    /// One event from the input thread or Slint. Break on Quit.
    fn handle(&self, ev: Event) -> ControlFlow<()> {
        match ev {
            Event::Input(mut i) => {
                with_shell(|s| {
                    let index = match s.keyboard_layout_for(i.keyboard_device()) {
                        KeyboardLayout::Us => 0,
                        KeyboardLayout::French => 1,
                        KeyboardLayout::German => 2,
                    };
                    if let Some(layout) =
                        self.layouts[index].as_ref().or(self.layouts[0].as_ref())
                    {
                        i.translate_keyboard(layout, &self.shortcuts);
                    }
                    s.input(i);
                });
            }
            Event::Devices(list) => {
                with_shell(|s| s.update(services::Update::InputDevices(list)));
            }
            Event::Invoke(f) => f(),
            Event::Quit => return ControlFlow::Break(()),
        }
        ControlFlow::Continue(())
    }
}

// Keep the Pi's HDR overlay at the UI design resolution. The final
// pass expands it over the native video and subtitle planes.
fn overlay_size(size: (u32, u32), vc4_hdr: bool) -> (u32, u32) {
    if vc4_hdr && size == (3840, 2160) {
        (1920, 1080)
    } else {
        size
    }
}

#[test]
fn only_the_pi_uhd_hdr_overlay_is_scaled() {
    assert_eq!(overlay_size((3840, 2160), true), (1920, 1080));
    assert_eq!(overlay_size((3840, 2160), false), (3840, 2160));
    assert_eq!(overlay_size((1920, 1080), true), (1920, 1080));
    assert_eq!(overlay_size((1280, 720), true), (1280, 720));
}

/// The UI is designed for 1920x1080: other sizes draw the same layout
/// scaled to fit (2160p at 2x, 720p at 2/3). On a screen that isn't 16:9
/// it sits centred, with black bars (see app.slint).
fn fit_window(window: &slint::Window, (w, h): (u32, u32)) {
    let scale = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    window.dispatch_event(WindowEvent::ScaleFactorChanged {
        scale_factor: scale,
    });
    window.set_size(PhysicalSize::new(w, h));
    window.request_redraw();
}

/// The GPU (FemtoVG on OpenGL ES) unless the policy, or the kernel command
/// line (`matte.renderer=`), says the CPU, or the GPU can't: then Slint's
/// software renderer, which draws into one RAM frame (the shadow) that
/// keeps last frame's pixels, so only what changed is redrawn.
fn choose_renderer(policy: &DisplayPolicy, display: &KmsDisplay) -> (Ui, String) {
    use matte_policy::Renderer;
    let cmdline = std::fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let wanted = Renderer::from_cmdline(&cmdline).unwrap_or(policy.renderer);
    let software = || Ui::Software(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer));
    if wanted == Renderer::Software {
        log::info!("renderer: the CPU draws the UI (software, as the policy says)");
        return (software(), "CPU · as the policy says".into());
    }
    match GpuWindow::new(display) {
        Ok(g) => {
            log::info!("renderer: the GPU draws the UI ({})", g.describe());
            let what = format!("GPU · {}", g.describe());
            (Ui::Gpu(g), what)
        }
        Err(e) => {
            log::warn!("renderer: the GPU can't draw the UI ({e}); the CPU does");
            (software(), format!("CPU · the GPU can't: {e}"))
        }
    }
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let policy = DisplayPolicy::load()?;
    let card = matte_display::kms::find_card(&policy)
        .ok_or("no DRM device with a connected output that display-modes.toml allows")?;
    // The user's resolution and refresh rate, saved only once they confirmed
    // the TV shows them.
    let settings = matte_settings::Store::open().get().clone();
    let display = KmsDisplay::open(
        &card,
        &policy,
        settings.ui_resolution,
        settings.ui_refresh_hz,
    )?;
    let (w, h) = display.size();
    let display = Rc::new(RefCell::new(display));

    let (ui, renderer) = choose_renderer(&policy, &display.borrow());
    let (tx, rx) = mpsc::channel();
    let blanked = Rc::new(Cell::new(false));
    let video: Rc<RefCell<Option<VideoLayer>>> = Rc::new(RefCell::new(None));
    let redraw_all = Rc::new(Cell::new(false));
    let planes_refused = Rc::new(Cell::new(false));
    let gl_refused = Rc::new(Cell::new(false));
    let layouts = ["text", "text-fr", "text-de"].map(|name| match TextMap::load(name) {
        Ok(map) => Some(map),
        Err(e) => {
            log::warn!("input: {e}");
            None
        }
    });
    let shortcuts = crate::keys::load_optional_keymap("keyboard");
    let keymap = Keymap::load("evdev")?;
    let gamepad = crate::keys::load_optional_keymap("gamepad");
    slint::platform::set_platform(Box::new(Kms {
        ui: ui.clone(),
        display: display.clone(),
        shadow: RefCell::new(vec![Xrgb(0); (w * h) as usize]),
        size: Cell::new((w, h)),
        sharpness: Cell::new(settings.menu_sharpness),
        layer_saved: Cell::new(true),
        layer_us: RefCell::new(settings.gpu_layer_us.clone()),
        full_size: Cell::new(false),
        blanked: blanked.clone(),
        video: video.clone(),
        redraw_all: redraw_all.clone(),
        planes_refused: planes_refused.clone(),
        gl_refused: gl_refused.clone(),
        layouts,
        shortcuts,
        gpu_first: Cell::new(true),
        gpu_stats: Cell::new((0, Duration::ZERO, Duration::ZERO)),
        start: Instant::now(),
        tx: tx.clone(),
        rx: RefCell::new(Some(rx)),
    }))
    .map_err(|e| format!("{e:?}"))?;

    fit_window(ui.window(), (w, h));

    // Input thread: evdev -> actions.
    let input_tx = tx.clone();
    std::thread::Builder::new()
        .name("input".into())
        .spawn(move || {
            let mut reader = EvdevReader::new("/dev/input", keymap, gamepad);
            loop {
                let events = reader.next_events();
                let devices = reader.take_devices_changed().map(Event::Devices);
                for ev in devices
                    .into_iter()
                    .chain(events.into_iter().map(Event::Input))
                {
                    if input_tx.send(ev).is_err() {
                        return;
                    }
                }
            }
        })?;

    if let Ui::Gpu(g) = &ui {
        // Video the GPU composes, drawn under the UI in Slint's frame.
        let video_under = video.clone();
        g.set_underlay(move |c, size| {
            let Ok(mut v) = video_under.try_borrow_mut() else {
                return;
            };
            if let Some(v) = v.as_mut() {
                if let Err(e) = v.gl_draw(c, size) {
                    log::warn!("video: the GPU can't draw this frame: {e}");
                }
            }
        });
        // Subtitles over video on a display plane, drawn straight under the
        // SDR UI plane without copying through a second buffer.
        let subs_under = video.clone();
        g.set_subtitles_underlay(move |c, size| {
            let Ok(mut v) = subs_under.try_borrow_mut() else {
                return;
            };
            if let Some(v) = v.as_mut() {
                if let Err(e) = v.gl_draw_subtitles(c, size) {
                    log::warn!("video: the GPU can't draw the subtitles: {e}");
                }
            }
        });
    }
    matte_app::fonts::load();
    let app = AppWindow::new()?;
    // Grain against banding where the GPU draws (issue #99). The CPU
    // renderer goes without: blending it over every redrawn pixel would
    // cost frames there.
    if matches!(&ui, Ui::Gpu(_)) {
        app.set_grain(super::grain());
    }
    app.show()?;
    let host = Rc::new(KmsHost {
        display,
        video,
        redraw_all,
        planes_refused,
        gl_refused,
        blanked,
        ui,
        renderer,
        app_images: RefCell::new(Vec::new()),
        spare: RefCell::new(None),
    });
    crate::start(
        &app,
        services::Services::start(crate::service_sink()),
        host,
        Some(Duration::from_millis(1200)),
    );
    let r = app.run();
    crate::with_shell(|s| s.flush_settings());
    r?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fps_counter_settles_at_zero_when_only_its_label_redraws() {
        let start = Instant::now();
        let mut fps = UiFps::new(start);
        let took = Some(Duration::from_millis(10));
        let idle = UiRate { fps: 0, took: None };
        assert_eq!(fps.update(start, None), Some(idle));
        // The label's own.
        assert_eq!(fps.update(start + Duration::from_millis(10), took), None);
        for n in 1..=25 {
            let took = Duration::from_millis(if n == 7 { 35 } else { 10 });
            assert_eq!(
                fps.update(start + Duration::from_millis(n * 30), Some(took)),
                None
            );
        }
        let report = start + Duration::from_millis(1250);
        let rate = fps.update(report, None).unwrap();
        assert_eq!((rate.fps, rate.took), (20, Some((110, 350))));
        assert_eq!(rate.time_label(), "11.0 ms (max 35.0)");
        assert_eq!(fps.update(report, took), None);
        assert_eq!(fps.update(report + FPS_SAMPLE, None), Some(idle));
        assert_eq!(idle.time_label(), "");
        assert_eq!(fps.update(report + FPS_SAMPLE, took), None);
        assert_eq!(fps.update(report + 2 * FPS_SAMPLE, None), None);
    }
}
