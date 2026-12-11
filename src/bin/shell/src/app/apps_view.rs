//! Apps on screen (decision 0022): starting them, the stack of those open,
//! what they draw, the actions and events they get, what they ask, and
//! what they publish for Home.

use super::*;
use crate::apps::content::Content;
use crate::apps::process::{Running, Start};
use crate::apps::Registry;
use crate::{HomeCard, HomeRow};
use matte_ipc::app::{
    AppInfo, AppRequest, ChannelKind, PlayRequest, PlaybackProgress, PlaybackResult, Preferences,
    TextRequest, Tone,
};

/// Card pictures on Home: 16:9, at the size of a focused card (400x225
/// grown 5%; home.slint): smaller unfocused, the card shows less of it
/// rather than scale it.
const CARD: (f32, f32) = (420.0, 237.0);
/// App tile pictures, at the size of a focused tile (`AppTile` shows less
/// of them unfocused): on Home 208x117 grown 10%; in All apps a sixth of
/// the row less the gaps, 16:9, grown 8% (allapps.slint).
const HOME_TILE: (f32, f32) = (208.0 * 1.1, 117.0 * 1.1);
/// App icons beside a toast or a notification (`Toast`, quick.slint).
const TOAST_ICON: (f32, f32) = (36.0, 36.0);
const GRID_TILE: (f32, f32) = (
    (1920.0 - 2.0 * 96.0 - 5.0 * 32.0) / 6.0 * 1.08,
    (1920.0 - 2.0 * 96.0 - 5.0 * 32.0) / 6.0 * 9.0 / 16.0 * 1.08,
);

#[derive(Default)]
pub(super) struct AppsView {
    pub(super) registry: Registry,
    pub(super) stop_timeout: Duration,
    pub(super) content: Content,
    /// Open apps, the first opened first: the last is on screen (or under
    /// the player or the keyboard).
    pub(super) running: Vec<Running>,
    next_generation: u64,
    /// What Home's rows show: (app id, channel id), and each card's URI.
    pub(super) rows: Vec<(String, Vec<String>)>,
    /// Card pictures, decoded, by path (`None`: it didn't load).
    pictures: std::collections::HashMap<String, Option<slint::Image>>,
    /// The app on screen and whether it was told it is seen.
    visible: Option<(u64, bool)>,
    /// Every app's tile, by id (Home shows some of them, in its order).
    pub(super) tiles: Vec<(String, AppEntry)>,
    /// Every app's icon that loaded, by id, at its size beside a toast or
    /// a notification.
    pub(super) icons: std::collections::HashMap<String, slint::Image>,
    /// The preferences apps were last told.
    preferences: Option<Preferences>,
    /// The size apps draw at, as last told.
    size: Option<(u32, u32, f32)>,
    /// What system apps were last told: the display, the input devices,
    /// the apps (`None`: tell them again).
    pub(super) news: Option<SystemNews>,
    /// The window's scale the pictures were made for (`matte_picture`):
    /// another, and they are made again.
    pictures_scale: f32,
    /// Apps the policy has draw with the CPU (decision 0044).
    software_renderer: Vec<String>,
    /// GPU frames put up since the last present: the run, and the buffer
    /// it replaced (given back once the screen no longer shows it).
    gpu_pending: Vec<(u64, Option<u32>)>,
}

pub(super) type SystemNews = (
    Option<matte_ipc::app::DisplayInfo>,
    Option<Vec<matte_ipc::app::InputDeviceInfo>>,
    Vec<AppInfo>,
    (u64, Vec<String>),
);

impl Shell {
    /// Load the apps and what they published; fill Home and All apps.
    pub(super) fn apps_init(&mut self, ui: &AppWindow) {
        let policy = match matte_policy::AppsPolicy::load() {
            Ok(p) => Some(p),
            Err(e) => {
                log::error!("{e}");
                None
            }
        };
        self.apps.registry = policy.as_ref().map(Registry::load).unwrap_or_default();
        self.apps.stop_timeout =
            Duration::from_millis(policy.as_ref().map_or(1000, |p| p.stop_timeout_ms));
        self.apps.software_renderer = policy
            .as_ref()
            .map(|p| p.software_renderer.clone())
            .unwrap_or_default();
        // Their caches, emptied when the disk needs the room.
        crate::apps::cache::start(policy.map(|p| p.cache).unwrap_or_default());
        self.apps.content = Content::load(&Content::dir());
        self.make_tiles(ui);
        ui.set_home_apps(ModelRc::from(self.m_home_apps.clone()));
        self.home_changed();
        self.home_rows_changed();
    }

    /// Every app's tile, its picture made for the window's scale.
    fn make_tiles(&mut self, ui: &AppWindow) {
        let scale = self.picture_scale();
        self.apps.pictures_scale = scale;
        let tiles: Vec<AppEntry> = self
            .apps
            .registry
            .apps
            .iter()
            .map(|a| {
                let m = &a.manifest;
                let img = match matte_picture::open(&m.banner) {
                    Ok(img) => Some(img.into_rgba8()),
                    // A sandboxed app without a banner layer.
                    Err(_) if m.banner.as_os_str().is_empty() => None,
                    Err(e) => {
                        log::warn!("apps: {}: {e}", m.banner.display());
                        None
                    }
                };
                let at = |size| {
                    img.as_ref()
                        .map(|i| {
                            let i = matte_picture::cover_rgba(i, matte_picture::px(size, scale));
                            matte_picture::rgba_image(matte_picture::rgba_buffer(&i))
                        })
                        .unwrap_or_default()
                };
                AppEntry {
                    name: m.name.as_str().into(),
                    color: data::rgb(m.color),
                    // Its banner, else its colour and two letters.
                    icon: Default::default(),
                    mono: m.mono.as_str().into(),
                    has_picture: img.is_some(),
                    picture: at(HOME_TILE),
                    grid_picture: at(GRID_TILE),
                }
            })
            .collect();
        self.apps.tiles = self
            .apps
            .registry
            .apps
            .iter()
            .map(|a| a.manifest.id.clone())
            .zip(tiles.iter().cloned())
            .collect();
        self.apps.icons = self
            .apps
            .registry
            .apps
            .iter()
            .filter_map(|a| {
                let m = &a.manifest;
                let path = &m.icon;
                // Sandboxed apps have no icon file (their tile is a layer).
                if path.as_os_str().is_empty() {
                    return None;
                }
                let img = matte_picture::open(path)
                    .map_err(|e| log::warn!("apps: {}: {e}", path.display()))
                    .ok()?
                    .into_rgba8();
                let img = matte_picture::cover_rgba(&img, matte_picture::px(TOAST_ICON, scale));
                Some((
                    m.id.clone(),
                    matte_picture::rgba_image(matte_picture::rgba_buffer(&img)),
                ))
            })
            .collect();
        ui.set_all_apps(ModelRc::new(VecModel::from(tiles)));
    }

    /// The window's scale: pictures are made at their size times it, so
    /// that the renderer copies them pixel for pixel (`matte_picture`).
    pub(super) fn picture_scale(&self) -> f32 {
        self.ui
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor())
    }

    /// The scale changed (another display mode): every picture is made
    /// again for it.
    fn rescale_pictures(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        log::info!("pictures: made again at scale {}", self.picture_scale());
        self.make_tiles(&ui);
        self.home_tiles();
        self.apps.pictures.clear();
        self.live_rescale();
        self.home_rows_changed();
        self.load_featured();
        self.reload_poster();
        self.player.seeking.shown = None;
        self.player.seeking.asked = None;
    }

    /// The installed apps changed (the App Store): read the folders again
    /// and redraw every tile, since an updated app may have a new picture.
    pub(super) fn apps_reload(&mut self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.apps_init(&ui);
        // Pictures copied for sandboxed apps that are gone (decision 0040).
        let pictures = crate::apps::sandbox_apis::pictures_dir("x");
        if let Some(dir) = pictures.parent() {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let id = e.file_name().to_string_lossy().into_owned();
                if self.apps.registry.get(&id).is_none() {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        self.home_tiles();
        self.live_forget_removed_providers();
        self.live_changed();
    }

    /// The apps on Home, in its order: their rows and featured titles
    /// follow it (an app taken off Home shows none).
    pub(super) fn app_order(&self) -> Vec<String> {
        self.home_ids.clone()
    }

    /// Some app runs (headless renders then wait in real time).
    pub fn apps_running(&self) -> bool {
        !self.apps.running.is_empty()
    }

    /// Run `generation`: on the stack, or without a screen (live TV).
    pub(super) fn running(&self, generation: u64) -> Option<&Running> {
        self.apps
            .running
            .iter()
            .chain(self.live.background.iter())
            .find(|r| r.generation == generation)
    }

    /// What a new run is told when it says hello.
    /// App `id` draws with the GPU when the shell does, unless the policy
    /// says the CPU for it.
    pub(super) fn app_start(&mut self, id: &str) -> Start {
        self.apps.next_generation += 1;
        let (width, height, scale) = self.app_size();
        Start {
            generation: self.apps.next_generation,
            width,
            height,
            scale,
            preferences: self.preferences(),
            render_node: self
                .host
                .app_render_node()
                .filter(|_| !self.apps.software_renderer.iter().any(|a| a == id)),
        }
    }

    /// Settings > Apps' list: every app, and the folders that failed.
    pub(super) fn app_infos(&self) -> Vec<AppInfo> {
        let r = &self.apps.registry;
        let mut v: Vec<AppInfo> = r
            .apps
            .iter()
            .map(|a| {
                let m = &a.manifest;
                AppInfo {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    version: m.version.clone(),
                    source: a.source,
                    dir: m.dir.to_string_lossy().into_owned(),
                    icon: Some(m.icon.to_string_lossy().into_owned()).filter(|i| !i.is_empty()),
                    handles: m.handles.iter().map(|p| p.to_string()).collect(),
                    default_for: r.defaults_of(&m.id),
                    running: self.apps.running.iter().any(|x| x.id == m.id),
                    channels: self.apps.content.channels(&m.id),
                    live_tv: m.live_tv(),
                    live_channels: self.live_channels_of(&m.id),
                    error: None,
                }
            })
            .collect();
        v.extend(r.broken.iter().map(|b| {
            AppInfo {
                id: String::new(),
                name: b
                    .dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                version: String::new(),
                source: b.source,
                dir: b.dir.to_string_lossy().into_owned(),
                icon: None,
                handles: vec![],
                default_for: vec![],
                running: false,
                channels: 0,
                live_tv: false,
                live_channels: 0,
                error: Some(b.error.clone()),
            }
        }));
        v
    }

    /// The size apps draw at: the stage at the window's scale.
    fn app_size(&self) -> (u32, u32, f32) {
        let scale = self
            .ui
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor())
            .clamp(0.5, 2.0);
        (
            (1920.0 * scale).round() as u32,
            (1080.0 * scale).round() as u32,
            scale,
        )
    }

    fn preferences(&self) -> Preferences {
        Preferences {
            reduce_motion: self.store.get().reduce_motion,
        }
    }

    /// Start app `i` of Home's list (Home, All apps).
    pub(super) fn launch_index(&mut self, i: usize) {
        if let Some(id) = self
            .apps
            .registry
            .apps
            .get(i)
            .map(|a| a.manifest.id.clone())
        {
            self.launch(&id, None);
        }
    }

    /// Show app `id` with `uri` (`None`: its start screen): the one already
    /// open, back on top, else a new one.
    pub(super) fn launch(&mut self, id: &str, uri: Option<String>) {
        if let Some(k) = self
            .apps
            .running
            .iter()
            .position(|r| r.id == id && !r.stopping)
        {
            // Open already: back to it, closing what was opened over it.
            self.leave_overlays();
            self.nav.back_to_app(k);
            for mut r in self.apps.running.drain(k + 1..) {
                r.stop(self.apps.stop_timeout);
            }
            if uri.is_some() {
                self.apps.running[k].send(&AppEvent::Open { uri });
            }
            self.after_apps_changed();
            return;
        }
        let Some(entry) = self.apps.registry.get(id).cloned() else {
            return self.toast(format!("{id} isn't installed"), 2);
        };
        // Started already without a screen (a channel provider asked
        // something): that run comes on screen.
        let started = match self.take_background(id) {
            Some(r) => {
                log::info!("apps: {id}, running without a screen, comes on screen");
                Ok(r)
            }
            None => {
                let start = self.app_start(id);
                Running::spawn(&entry, start, crate::service_sink())
            }
        };
        match started {
            Ok(mut r) => {
                // Over the player or the keyboard (a link from another
                // app): they close first.
                self.leave_overlays();
                // A system app has the system's news before anything else
                // (keys pressed while it starts are queued behind it).
                if entry.system() {
                    r.system_events = true;
                    for e in self.system_news_events() {
                        r.send(&AppEvent::System(e));
                    }
                }
                r.send(&AppEvent::Open { uri });
                self.apps.running.push(r);
                self.audio_follow_top();
                self.nav.open_app();
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_app_name(entry.manifest.name.as_str().into());
                    ui.set_app_color(data::rgb(entry.manifest.color));
                    self.set_app_banner(&ui, id);
                    ui.set_app_frame(Default::default());
                    ui.set_app_has_frame(false);
                }
                self.system_news();
            }
            Err(e) => {
                log::error!("apps: can't start {id}: {e}");
                self.toast(format!("{} couldn't start", entry.manifest.name), 2);
            }
        }
    }

    /// The player and the keyboard close (an app comes over them, or the
    /// app under them goes): playback stops and tells its app where; the
    /// app that asked for text gets none.
    fn leave_overlays(&mut self) {
        if self.nav.screen == Screen::Keyboard {
            self.nav.close_keyboard();
            self.text_entered(None);
        }
        if self.player.state.is_some() {
            self.stop_playback();
        }
    }

    /// Open `uri` with the app that handles it.
    pub(super) fn open_uri(&mut self, uri: &str) {
        match self
            .apps
            .registry
            .resolve(uri)
            .map(|a| a.manifest.id.clone())
        {
            Some(id) => self.launch(&id, Some(uri.to_string())),
            None => {
                let scheme = uri.split(':').next().unwrap_or(uri);
                self.flash(format!("No app opens {scheme} links"), 1);
            }
        }
    }

    /// OK on a card of Home's rows.
    pub(super) fn open_card(&mut self, row: usize, card: usize) {
        if let Some(uri) = self
            .apps
            .rows
            .get(row)
            .and_then(|(_, uris)| uris.get(card))
            .cloned()
        {
            self.open_uri(&uri);
        }
    }

    /// The app on screen gets an action.
    pub(super) fn app_action(&mut self, action: Action) {
        if let Some(r) = self.apps.running.last() {
            r.send(&AppEvent::Action {
                action,
                repeat: self.repeat,
            });
        }
    }

    /// Home: every app is stopped.
    pub(super) fn stop_all_apps(&mut self) {
        for mut r in self.apps.running.drain(..).rev() {
            r.stop(self.apps.stop_timeout);
        }
        self.audio_follow_top();
        self.system_news();
    }

    /// The app on top closes: back to what was under it.
    fn close_top(&mut self) {
        let Some(mut r) = self.apps.running.pop() else {
            return;
        };
        if self
            .player
            .owner
            .as_ref()
            .is_some_and(|(g, _)| *g == r.generation)
            && self.player.state.is_some()
        {
            self.stop_playback();
        }
        r.stop(self.apps.stop_timeout);
        // The keyboard or the player over it go with it.
        self.nav.back_to_app(self.apps.running.len());
        self.nav.close_app();
        self.after_apps_changed();
        // Setup said it was done, or it goes again.
        self.settings_file_changed();
        self.setup_check();
    }

    /// The app's banner on its starting screen, as its tile has it.
    fn set_app_banner(&self, ui: &AppWindow, id: &str) {
        let tile = self.apps.tiles.iter().find(|(t, _)| t == id).map(|(_, e)| e);
        ui.set_app_has_banner(tile.is_some_and(|e| e.has_picture));
        ui.set_app_banner(tile.map(|e| e.picture.clone()).unwrap_or_default());
    }

    /// The app on top changed: show its last frame.
    fn after_apps_changed(&mut self) {
        if let (Some(ui), Some(r)) = (self.ui.upgrade(), self.apps.running.last()) {
            ui.set_app_has_frame(r.frame.is_some());
            ui.set_app_frame(r.frame.clone().unwrap_or_default());
            if let Some(a) = self.apps.registry.get(&r.id) {
                ui.set_app_name(a.manifest.name.as_str().into());
                ui.set_app_color(data::rgb(a.manifest.color));
            }
            self.set_app_banner(&ui, &r.id);
        }
        self.audio_follow_top();
        self.system_news();
    }

    /// An app's process ended.
    pub(super) fn app_exited(&mut self, generation: u64, ok: bool, how: String) {
        if self.background_exited(generation, ok, &how) {
            return;
        }
        let Some(k) = self
            .apps
            .running
            .iter()
            .position(|r| r.generation == generation)
        else {
            return;
        };
        let name = self
            .apps
            .registry
            .get(&self.apps.running[k].id)
            .map(|a| a.manifest.name.clone())
            .unwrap_or_default();
        // It and whatever was opened over it go.
        self.leave_overlays();
        self.nav.back_to_app(k);
        for mut r in self.apps.running.drain(k + 1..) {
            r.stop(self.apps.stop_timeout);
        }
        self.apps.running.pop();
        self.nav.close_app();
        if !ok {
            self.toast(format!("{name} stopped unexpectedly ({how})"), 2);
        } else {
            log::info!("apps: {name} exited by itself");
        }
        self.after_apps_changed();
        self.settings_file_changed();
        self.setup_check();
    }

    /// A frame from an app.
    pub(super) fn app_frame(
        &mut self,
        generation: u64,
        frame: slint::SharedPixelBuffer<slint::Rgba8Pixel>,
    ) {
        let top = self.apps.running.last().map(|r| r.generation);
        let Some(r) = self
            .apps
            .running
            .iter_mut()
            .chain(self.live.background.iter_mut())
            .find(|r| r.generation == generation)
        else {
            return;
        };
        let image = slint::Image::from_rgba8_premultiplied(frame);
        if r.frame.is_none() {
            log::info!("apps: {} drew its first frame", r.id);
        }
        r.frame = Some(image.clone());
        if top == Some(generation) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_app_frame(image);
                ui.set_app_has_frame(true);
            }
        }
    }

    /// A frame an app's GPU drew (decision 0044): its buffer as an image
    /// (imported the first time). The buffer it replaces goes back to the
    /// app, and the next frame is asked for, once the screen shows this
    /// one ([`Self::apps_presented`]); at once when it isn't on screen.
    pub(super) fn app_gpu_frame(
        &mut self,
        generation: u64,
        buffer: u32,
        import: Option<std::sync::Arc<crate::app::AppBuffer>>,
    ) {
        let top = self.apps.running.last().map(|r| r.generation);
        let image = self.host.app_buffer(generation, buffer, import.as_deref());
        let Some(r) = self
            .apps
            .running
            .iter_mut()
            .chain(self.live.background.iter_mut())
            .find(|r| r.generation == generation)
        else {
            return;
        };
        let image = match image {
            Ok(i) => i,
            Err(e) => {
                log::warn!("apps: {}: its GPU frame can't be shown: {e}", r.id);
                r.send(&AppEvent::Release { buffer });
                r.send(&AppEvent::FrameDone);
                return;
            }
        };
        if r.frame.is_none() {
            log::info!("apps: {} drew its first frame (on the GPU)", r.id);
        }
        r.frame = Some(image.clone());
        let old = r.gpu_buffer.replace(buffer).filter(|&b| b != buffer);
        if top == Some(generation) {
            if let Some(ui) = self.ui.upgrade() {
                ui.set_app_frame(image);
                ui.set_app_has_frame(true);
            }
            self.apps.gpu_pending.push((generation, old));
        } else {
            if let Some(b) = old {
                r.send(&AppEvent::Release { buffer: b });
            }
            r.send(&AppEvent::FrameDone);
        }
    }

    /// A frame is on screen: GPU frames put up before it are shown, the
    /// buffers they replaced are the apps' again, and their next frame is
    /// due.
    pub fn apps_presented(&mut self) {
        for (generation, old) in std::mem::take(&mut self.apps.gpu_pending) {
            if let Some(r) = self
                .apps
                .running
                .iter()
                .chain(self.live.background.iter())
                .find(|r| r.generation == generation)
            {
                if let Some(b) = old {
                    r.send(&AppEvent::Release { buffer: b });
                }
                r.send(&AppEvent::FrameDone);
            }
        }
    }

    /// What an app asks.
    pub(super) fn app_request(&mut self, generation: u64, req: AppRequest) {
        let Some(r) = self.running(generation) else {
            return;
        };
        if r.stopping {
            return;
        }
        let id = r.id.clone();
        let top = self
            .apps
            .running
            .last()
            .is_some_and(|t| t.generation == generation);
        // A run without a screen (live TV) publishes and answers; it has
        // nothing to show, play or ask.
        let background = self
            .live
            .background
            .iter()
            .any(|r| r.generation == generation);
        if background
            && !matches!(
                req,
                AppRequest::Publish { .. }
                    | AppRequest::Unpublish { .. }
                    | AppRequest::PublishLineup { .. }
                    | AppRequest::PublishGuide { .. }
                    | AppRequest::ChannelResolved { .. }
                    | AppRequest::LineupRefreshed { .. }
            )
        {
            if !matches!(req, AppRequest::Hello { .. } | AppRequest::Frame { .. }) {
                log::info!("apps: {id} runs without a screen: {req:?} ignored");
            }
            return;
        }
        match req {
            AppRequest::Hello { .. } | AppRequest::Frame { .. } | AppRequest::GpuFrame { .. } => {}
            AppRequest::Close if top => self.close_top(),
            AppRequest::Close => log::info!("apps: {id} asked to close while not on top; ignored"),
            // Installing is the viewer's choice: only the shell's own
            // setup hand-off opens `store:install/` (issue #82).
            AppRequest::OpenUri { uri } if uri.trim_start().starts_with("store:install") => {
                log::warn!("apps: {id} asked to install apps ({uri}); refused")
            }
            AppRequest::OpenUri { uri } => self.open_uri(&uri),
            AppRequest::Play(p) if top => self.app_play(generation, p),
            AppRequest::Play(_) => {
                log::info!("apps: {id} asked to play while not on screen; ignored")
            }
            AppRequest::Publish { channel } => match self.apps.content.publish(&id, channel) {
                Ok(true) => self.content_changed(),
                Ok(false) => {}
                Err(e) => log::warn!("apps: {id}: channel refused: {e}"),
            },
            AppRequest::Unpublish { id: channel } => {
                match self.apps.content.unpublish(&id, &channel) {
                    Ok(true) => self.content_changed(),
                    Ok(false) => {}
                    Err(e) => log::warn!("apps: {id}: {e}"),
                }
            }
            AppRequest::Notify {
                text,
                tone,
                history,
            } => {
                let tone = match tone {
                    Tone::Success => 0,
                    Tone::Info => 1,
                    Tone::Warning => 2,
                };
                self.app_toast(&id, text, tone, history);
            }
            AppRequest::TextInput(t) if top => self.open_text_input(generation, t),
            AppRequest::TextInput(t) => {
                if let Some(r) = self.running(generation) {
                    r.send(&AppEvent::TextEntered {
                        id: t.id,
                        text: None,
                    });
                }
            }
            AppRequest::System(s) => self.system_request(generation, s),
            req @ (AppRequest::PublishLineup { .. } | AppRequest::PublishGuide { .. }) => {
                self.live_publish(&id, req)
            }
            req @ (AppRequest::ChannelResolved { .. } | AppRequest::LineupRefreshed { .. }) => {
                self.live_answer(&id, req)
            }
            AppRequest::Audio(a) => self.app_audio(generation, top, a),
        }
    }

    /// The system keyboard, for the app on top.
    fn open_text_input(&mut self, generation: u64, request: TextRequest) {
        self.keyboard = KeyboardView {
            app: Some(generation),
            text: request.initial.clone(),
            request,
            ..Default::default()
        };
        self.nav.open_keyboard();
    }

    /// The keyboard closed: the app gets the text, or nothing.
    pub(super) fn text_entered(&mut self, text: Option<String>) {
        let kb = std::mem::take(&mut self.keyboard);
        if let Some(r) = kb.app.and_then(|g| self.running(g)) {
            r.send(&AppEvent::TextEntered {
                id: kb.request.id,
                text,
            });
        }
    }

    /// Play for an app, with the system player.
    fn app_play(&mut self, generation: u64, p: PlayRequest) {
        // Something plays already: it stops, and its app hears where.
        if self.player.state.is_some() {
            self.stop_playback();
        }
        self.player.owner = Some((generation, p.url.clone()));
        log::info!(
            "player: the app gave {}, {} chapters",
            if p.about.is_some() {
                "an About"
            } else {
                "no About"
            },
            p.chapters.len()
        );
        // A file URI is escaped (`%20`); the player opens the path as it is.
        let url = match matte_app::uri::file_path(&p.url) {
            Some(path) => format!("file://{}", path.display()),
            None => p.url,
        };
        let mut skip = p.skip;
        skip.sort_by_key(|r| r.start_ms);
        let input = play_input(url, p.headers, p.audio, p.subtitles);
        if !self.start_playback_input(
            input,
            p.start_ms,
            NowPlaying {
                title: p.title,
                subtitle: p.subtitle,
                about: p.about,
                chapters: p.chapters,
                trickplay: trickplay::sorted(p.trickplay),
                skip,
            },
        ) {
            self.playback_ended(false, Some("The player service isn't running".into()));
        }
    }

    /// Where playback the app of `owner` asked for is, as the playback
    /// says (opened, plays or pauses, every 10 s while it plays): for an
    /// app whose server keeps the viewer's place.
    pub(super) fn playback_progress(&mut self, position_ms: u64, duration_ms: u64, paused: bool) {
        let Some((generation, url)) = self.player.owner.clone() else {
            return;
        };
        if let Some(r) = self.running(generation) {
            r.send(&AppEvent::PlaybackProgress(PlaybackProgress {
                url,
                position_ms,
                duration_ms,
                paused,
            }));
        }
    }

    /// Playback the app of `owner` asked for ended: tell it where.
    pub(super) fn playback_ended(&mut self, finished: bool, error: Option<String>) {
        let Some((generation, url)) = self.player.owner.take() else {
            return;
        };
        let duration_ms = self.player.info.as_ref().map_or(0, |i| i.duration_ms);
        let position_ms = if finished {
            duration_ms
        } else {
            self.player.position_ms
        };
        if let Some(r) = self.running(generation) {
            r.send(&AppEvent::PlaybackEnded(PlaybackResult {
                url,
                position_ms,
                duration_ms,
                finished,
                error,
            }));
        }
    }

    /// What apps publish changed: Home's rows, and its featured titles if
    /// theirs changed.
    fn content_changed(&mut self) {
        self.home_rows_changed();
        let order = self.app_order();
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let featured: Vec<_> = self
            .apps
            .content
            .featured(&order)
            .into_iter()
            .map(|(a, i)| (a.to_string(), i.clone()))
            .collect();
        if featured != self.apps_featured {
            self.apps_featured = featured;
            self.load_featured();
        }
        self.system_news();
    }

    /// Rebuild Home's rows from what is published, decoding pictures not
    /// seen yet (off the UI thread: the cards show without them meanwhile).
    pub(super) fn home_rows_changed(&mut self) {
        // Live TV's On now row, after Continue watching.
        let on_now = self.on_now_row();
        let order = self.app_order();
        let order: Vec<&str> = order.iter().map(String::as_str).collect();
        let mut rows = self.apps.content.rows(&order);
        if let Some(c) = &on_now {
            let at = rows
                .iter()
                .take_while(|(_, r)| r.kind == ChannelKind::ContinueWatching)
                .count();
            rows.insert(at, (TV_APP, c));
        }
        let mut missing = Vec::new();
        let mut model = Vec::new();
        self.apps.rows.clear();
        for (app, channel) in rows {
            let entry = self.apps.registry.get(app);
            let color = entry.map_or(slint::Color::from_rgb_u8(0x3A, 0x40, 0x4A), |a| {
                data::rgb(a.manifest.color)
            });
            let title = match channel.kind {
                ChannelKind::ContinueWatching if channel.title.is_empty() => {
                    "Continue watching".to_string()
                }
                ChannelKind::UpNext if channel.title.is_empty() => "Up next".to_string(),
                ChannelKind::Trending if channel.title.is_empty() => "Trending".to_string(),
                _ => channel.title.clone(),
            };
            let cards: Vec<HomeCard> = channel
                .items
                .iter()
                .map(|i| {
                    let picture = i
                        .image
                        .as_ref()
                        .and_then(|p| match self.apps.pictures.get(p) {
                            Some(img) => img.clone(),
                            None => {
                                missing.push(p.clone());
                                None
                            }
                        });
                    HomeCard {
                        title: i.title.as_str().into(),
                        subtitle: i.subtitle.as_str().into(),
                        has_picture: picture.is_some(),
                        picture: picture.unwrap_or_default(),
                        progress: i.progress.map_or(-1.0, |p| p.clamp(0.0, 1.0)),
                        color,
                    }
                })
                .collect();
            self.apps.rows.push((
                app.to_string(),
                channel.items.iter().map(|i| i.uri.clone()).collect(),
            ));
            model.push(HomeRow {
                title: title.into(),
                app: entry
                    .map(|a| a.manifest.name.as_str())
                    .unwrap_or(app)
                    .into(),
                cards: ModelRc::new(VecModel::from(cards)),
            });
        }
        self.m_home_rows.set_vec(model);
        missing.sort();
        missing.dedup();
        if !missing.is_empty() {
            for p in &missing {
                // Decoding: not asked for again meanwhile.
                self.apps.pictures.insert(p.clone(), None);
            }
            let scale = self.picture_scale();
            std::thread::Builder::new()
                .name("cards".into())
                .spawn(move || {
                    let decoded: Vec<(String, Option<slint::SharedPixelBuffer<slint::Rgb8Pixel>>)> =
                        missing
                            .into_iter()
                            .map(|p| {
                                let img = fill_picture(&p, CARD, scale);
                                (p, img)
                            })
                            .collect();
                    on_ui(move |s| {
                        for (p, img) in decoded {
                            s.apps.pictures.insert(p, img.map(slint::Image::from_rgb8));
                        }
                        s.home_rows_changed();
                    });
                })
                .ok();
        }
    }

    /// Tell apps what changed for them: whether they are seen, the
    /// preferences, the size to draw at. Called on every sync.
    pub(super) fn sync_apps(&mut self) {
        let seen = self
            .apps
            .running
            .last()
            .map(|r| (r.generation, self.nav.screen == Screen::App && !self.asleep));
        if seen != self.apps.visible {
            // The one that was seen, now under another app.
            if let Some((old, true)) = self
                .apps
                .visible
                .filter(|v| seen.is_none_or(|s| s.0 != v.0))
            {
                if let Some(r) = self.running(old) {
                    r.send(&AppEvent::Visible { visible: false });
                }
            }
            if let Some((g, v)) = seen {
                if let Some(r) = self.running(g) {
                    r.send(&AppEvent::Visible { visible: v });
                }
            }
            self.apps.visible = seen;
        }
        let prefs = self.preferences();
        if self.apps.preferences.as_ref() != Some(&prefs) {
            if self.apps.preferences.is_some() {
                for r in &self.apps.running {
                    r.send(&AppEvent::Preferences(prefs.clone()));
                }
            }
            self.apps.preferences = Some(prefs);
        }
        self.apps_resized();
        if self.picture_scale() != self.apps.pictures_scale {
            self.rescale_pictures();
        }
        self.send_system_news();
    }

    /// The screen's resolution changed: apps draw at the new scale.
    pub(super) fn apps_resized(&mut self) {
        let size = self.app_size();
        if self.apps.size == Some(size) {
            return;
        }
        let first = self.apps.size.is_none();
        self.apps.size = Some(size);
        if !first {
            for r in &self.apps.running {
                r.send(&AppEvent::Resize {
                    width: size.0,
                    height: size.1,
                    scale: size.2,
                });
            }
        }
    }
}

/// The picture at `path` filling `size` (logical pixels) at `scale`,
/// cropped in the middle.
pub(super) fn fill_picture(
    path: &str,
    size: (f32, f32),
    scale: f32,
) -> Option<slint::SharedPixelBuffer<slint::Rgb8Pixel>> {
    let img = match matte_picture::open(std::path::Path::new(path)) {
        Ok(i) => i.into_rgb8(),
        Err(e) => {
            log::warn!("apps: {path}: {e}");
            return None;
        }
    };
    let img = matte_picture::cover_rgb(&img, matte_picture::px(size, scale));
    Some(matte_picture::rgb_buffer(&img))
}

/// What the player opens for an app's `Play`: its URL as a container, or,
/// with sound or subtitles of their own, the URL as the video and each of
/// them as a source (decision 0052). The headers go to every source: they
/// are the same server's.
pub(super) fn play_input(
    url: String,
    headers: Vec<(String, String)>,
    audio: Vec<matte_ipc::app::PlayAudio>,
    subtitles: Vec<matte_ipc::app::PlaySubtitle>,
) -> PlayerInput {
    if audio.is_empty() && subtitles.is_empty() {
        return PlayerInput::container(url, headers);
    }
    let source = |uri: String| SourceSpec {
        headers: headers.clone(),
        ..SourceSpec::new(uri)
    };
    let name = |n: String| (!n.is_empty()).then_some(n);
    let audio = if audio.is_empty() {
        // Subtitles alone: the sound is the URL's own.
        vec![AudioSpec {
            source: source(url.clone()),
            language: None,
            title: None,
            default: true,
        }]
    } else {
        audio
            .into_iter()
            .map(|a| AudioSpec {
                source: source(a.url),
                language: a.language,
                title: name(a.name),
                default: a.default,
            })
            .collect()
    };
    PlayerInput::Custom(CustomInput {
        title: None,
        duration_ms: None,
        live: false,
        video: Some(source(url)),
        audio,
        subtitles: subtitles
            .into_iter()
            .map(|t| SubtitleSpec {
                source: source(t.url),
                language: t.language,
                title: name(t.name),
                default: t.default,
                forced: t.forced,
                hearing_impaired: false,
                audio: vec![],
            })
            .collect(),
    })
}

#[cfg(test)]
mod play_input_tests {
    use super::*;
    use matte_ipc::app::{PlayAudio, PlaySubtitle};

    #[test]
    fn a_plain_url_is_a_container() {
        let h = vec![("Authorization".to_string(), "t".to_string())];
        assert_eq!(
            play_input("https://a/v.mkv".into(), h.clone(), vec![], vec![]),
            PlayerInput::container("https://a/v.mkv", h)
        );
    }

    #[test]
    fn separate_sound_and_subtitles_are_sources_of_their_own() {
        let h = vec![("User-Agent".to_string(), "ua".to_string())];
        let PlayerInput::Custom(c) = play_input(
            "https://g/video".into(),
            h.clone(),
            vec![
                PlayAudio {
                    url: "https://g/en".into(),
                    language: Some("en".into()),
                    name: "English".into(),
                    default: false,
                },
                PlayAudio {
                    url: "https://g/fr".into(),
                    language: Some("fr".into()),
                    name: String::new(),
                    default: true,
                },
            ],
            vec![PlaySubtitle {
                url: "https://g/en.vtt".into(),
                language: Some("en".into()),
                ..Default::default()
            }],
        ) else {
            panic!("a custom input");
        };
        let video = c.video.unwrap();
        assert_eq!(
            (video.uri.as_str(), &video.headers),
            ("https://g/video", &h)
        );
        assert_eq!(c.audio.len(), 2);
        assert_eq!(c.audio[0].title.as_deref(), Some("English"));
        assert_eq!(c.audio[1].title, None);
        assert!(c.audio[1].default && c.audio[1].source.headers == h);
        assert_eq!(c.subtitles[0].source.uri, "https://g/en.vtt");
        assert!(!c.live && c.duration_ms.is_none());
    }

    #[test]
    fn subtitles_alone_keep_the_urls_sound() {
        let PlayerInput::Custom(c) = play_input(
            "https://a/v.mp4".into(),
            vec![],
            vec![],
            vec![PlaySubtitle {
                url: "https://a/v.srt".into(),
                ..Default::default()
            }],
        ) else {
            panic!("a custom input");
        };
        assert_eq!(c.audio.len(), 1);
        assert_eq!(c.audio[0].source.uri, "https://a/v.mp4");
        assert!(c.audio[0].default);
    }
}
