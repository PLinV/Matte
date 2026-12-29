//! Apps on screen (decision 0022): starting them, the stack of those open,
//! what they draw, the actions and events they get, what they ask, and
//! what they publish for Home.
//!
//! Their pictures, their frames, what they ask, what they play and Home's
//! rows are modules of their own.

use super::*;
use crate::apps::content::Content;
use crate::apps::process::{Running, Start};
use crate::apps::Registry;
use crate::{HomeCard, HomeRow};
use matte_ipc::app::{
    AppInfo, AppRequest, ChannelKind, PlayRequest, PlaybackProgress, PlaybackResult, Preferences,
    TextRequest, Tone,
};

mod frames;
mod home;
mod pictures;
mod play;
mod requests;

pub(super) use pictures::fill_picture;

/// Card pictures on Home: 16:9, at the size of a focused card (400x225
/// grown 5%; home.slint): smaller unfocused, the card shows less of it
/// rather than scale it.
const CARD: (f32, f32) = (420.0, 237.0);
/// App tile pictures, at the size of a focused tile (`AppTile` shows less
/// of them unfocused): on Home 208x117 grown 10%; in the Apps tab a sixth of
/// the row less the gaps, 16:9, grown 8% (allapps.slint).
pub(super) const HOME_TILE: (f32, f32) = (208.0 * 1.1, 117.0 * 1.1);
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
    /// Load the apps and what they published; fill Home and the Apps tab.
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

    /// The apps on Home, in its order, then those without an icon: their
    /// rows and featured titles follow it (an app taken off Home shows
    /// none).
    pub(super) fn app_order(&self) -> Vec<String> {
        let hidden = &self.store.get().home_hidden;
        let rest = self
            .apps
            .registry
            .apps
            .iter()
            .filter(|a| !a.manifest.launcher)
            .map(|a| &a.manifest.id)
            .filter(|id| !hidden.contains(id));
        self.home_ids.iter().chain(rest).cloned().collect()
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

    /// Settings > System > Apps' list: every app, and the folders that failed.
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
                    launcher: m.launcher,
                    uris: m.uris.iter().map(|p| p.to_string()).collect(),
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
                launcher: false,
                uris: vec![],
                default_for: vec![],
                running: false,
                channels: 0,
                live_tv: false,
                live_channels: 0,
                // Settings shows it, plain or not (decision 0062).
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
            language: self.store.get().language.clone().unwrap_or_default(),
        }
    }

    /// Start app `i` of the Apps tab.
    pub(super) fn launch_index(&mut self, i: usize) {
        let app = self.apps.registry.launchable().nth(i);
        if let Some(id) = app.map(|a| a.manifest.id.clone()) {
            self.launch(&id, Intent::Launch);
        }
    }

    /// Show app `id` with `intent`: the one already open, back on top (as
    /// it was, for `Launch`), else a new one.
    pub(super) fn launch(&mut self, id: &str, intent: Intent) {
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
            if intent != Intent::Launch {
                self.apps.running[k].send(&AppEvent::Open { intent });
            }
            self.after_apps_changed();
            return;
        }
        let Some(entry) = self.apps.registry.get(id).cloned() else {
            return self.toast(tr!("{} isn't installed", id), 2);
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
                r.send(&AppEvent::Open { intent });
                self.apps.running.push(r);
                self.audio_follow_top();
                self.stream_follow_top();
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
                self.toast(start_failure(&entry.manifest.name, &e), 2);
            }
        }
    }

    /// The player and the keyboard close (an app comes over them, or the
    /// app under them goes): playback stops and tells its app where; the
    /// app that asked for text gets none.
    ///
    /// A stream an app feeds is no overlay: it is under its app's screen,
    /// and goes on until its app leaves the top (`stream_follow_top`,
    /// `audio_follow_top`, which tell it). `player.state` says nothing of
    /// it: it may be what the last stream left there.
    fn leave_overlays(&mut self) {
        if self.nav.screen == Screen::Keyboard {
            self.nav.close_keyboard();
            self.text_entered(None);
        }
        if self.music_on() {
            // It goes on behind what comes.
            self.nav.leave_player();
        } else if self.player.state.is_some()
            && self.app_stream.is_none()
            && self.app_audio.is_none()
        {
            self.stop_playback();
        }
    }

    /// Every intent but `Launch` goes through here (decision 0068), whoever sends it:
    /// the app that accepts it opens with it. A channel's URI (`tv://`) is
    /// the shell's own: the Live tab.
    pub(super) fn send_intent(&mut self, intent: Intent) {
        let Intent::Uri { uri } = &intent else {
            // Only an icon launches: it says which app.
            return log::warn!("apps: a launch intent without an app; ignored");
        };
        if let Some(c) = matte_live::parse_uri(uri) {
            return self.open_channel(c);
        }
        let app = self.apps.registry.resolve(&intent);
        match app.map(|a| a.manifest.id.clone()) {
            Some(id) => self.launch(&id, intent),
            None => {
                let scheme = uri.split(':').next().unwrap_or(uri);
                self.flash(tr!("No app opens {} links", scheme), 1);
            }
        }
    }

    pub(super) fn open_uri(&mut self, uri: &str) {
        self.send_intent(Intent::uri(uri));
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
        self.stream_follow_top();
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
        self.stream_follow_top();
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
            log::warn!("apps: {name} stopped unexpectedly ({how})");
            self.toast(
                tr!("{} stopped unexpectedly{}", name, matte_settings::why(&how)),
                2,
            );
        } else {
            log::info!("apps: {name} exited by itself");
        }
        self.after_apps_changed();
        self.settings_file_changed();
        self.setup_check();
    }

    /// Tell apps what changed for them: whether they are seen, the
    /// preferences, the size to draw at. Called on every sync.
    pub(super) fn sync_apps(&mut self) {
        let seen = self
            .apps
            .running
            .last()
            .map(|r| (r.generation, self.nav.screen == Screen::App && !self.unseen()));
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

/// What the viewer reads when app `name` can't start.
fn start_failure(name: &str, e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::StorageFull => tr!("{} couldn't start: the storage is full", name),
        _ => tr!("{} couldn't start", name),
    }
}

#[cfg(test)]
mod tests;
