//! Live TV (decision 0034): what channel providers publish, the provider
//! runs without a screen (to say where a channel plays, or to publish
//! again), watching a channel with the system player (zapping, the banner,
//! the channel list) and Home's On now row.
//!
//! The shell keeps what providers publish in `matte_live::Store`, and is
//! the only one to write there; the TV app reads it.

use super::*;
use crate::apps::process::Running;
use crate::LiveRow;
use std::collections::{HashMap, VecDeque};
use matte_ipc::app::{
    AppRequest, ChannelRef, ChannelSource, LiveChannel, LiveStream, PlayAbout, Programme,
};
use matte_live::time;

/// A provider has this long to say where a channel plays.
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);
/// And this long to publish again.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(60);
/// The TV app: it opens `tv://` links (Home's On now row is its).
pub(super) const TV_APP: &str = "matte.tv";
/// Cards in Home's On now row.
const ON_NOW_CARDS: usize = 12;
/// Channel logos, at their largest (the banner's), fitted in their box.
const LOGO: (f32, f32) = (160.0, 90.0);

/// A question to a provider, waiting for its answer.
struct Call {
    id: u32,
    provider: String,
    kind: CallKind,
    deadline: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum CallKind {
    /// For tune number `tune` of the session, or of the preview.
    Resolve {
        tune: u64,
        preview: bool,
    },
    Refresh,
}

/// Live TV on screen.
pub(super) struct Session {
    /// The app that asked (its run): told where it stopped.
    owner: u64,
    /// The channels zapped through, in order, and the one on.
    zap: Vec<ChannelRef>,
    at: usize,
    /// The channel on, as its provider published it.
    channel: LiveChannel,
    /// Bumped by every tune: an answer for an older one is dropped.
    tune: u64,
    /// Its provider is being asked where it plays.
    resolving: bool,
    /// It can't play: why (the banner says it).
    error: Option<String>,
    /// The programme on and the next, as last looked up.
    on: Option<Programme>,
    next: Option<Programme>,
}

pub(super) struct LiveView {
    pub(super) store: matte_live::Store,
    /// Bumped whenever what is kept changes: the TV app reads it again.
    pub(super) revision: u64,
    /// Provider runs started without a screen, for `calls`.
    pub(super) background: Vec<Running>,
    calls: Vec<Call>,
    next_call: u32,
    /// Providers to ask to publish again, one after the other.
    refresh_queue: VecDeque<String>,
    pub(super) session: Option<Session>,
    /// The TV app's preview (`preview.rs`).
    pub(super) preview: PreviewView,
    /// Logos, decoded, by path (`None`: it didn't load, or is loading).
    logos: HashMap<String, Option<slint::Image>>,
    /// The minute Home's On now row was made at (its progress bars move
    /// each minute).
    on_now_minute: i64,
}

impl Default for LiveView {
    fn default() -> Self {
        Self {
            store: matte_live::Store::open_default(),
            revision: 1,
            background: Vec::new(),
            calls: Vec::new(),
            next_call: 0,
            refresh_queue: VecDeque::new(),
            session: None,
            preview: PreviewView::default(),
            logos: HashMap::new(),
            on_now_minute: 0,
        }
    }
}

/// "−2:31": how far behind live.
fn behind_text(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("−{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("−{}:{:02}", s / 60, s % 60)
    }
}

/// How far into a programme `now` is, 0 to 1.
fn elapsed(p: &Programme, now: i64) -> f32 {
    ((now - p.start) as f32 / (p.end - p.start).max(1) as f32).clamp(0.0, 1.0)
}

/// The About panel for a programme.
fn about(p: &Programme, channel: &LiveChannel) -> PlayAbout {
    let mut genres = p.categories.clone();
    genres.truncate(3);
    PlayAbout {
        title: if p.subtitle.is_empty() {
            String::new()
        } else {
            format!("{} · {}", p.title, p.subtitle)
        },
        runtime_min: Some(((p.end - p.start) / 60) as u32),
        rating: (!p.rating.is_empty()).then(|| p.rating.clone()),
        genres,
        overview: p.description.clone(),
        credits: vec![
            ("Channel".into(), channel.name.clone()),
            (
                "On".into(),
                format!(
                    "{} · {}",
                    time::day(p.start, time::now()),
                    time::span(p.start, p.end)
                ),
            ),
        ],
        ..Default::default()
    }
}

impl Shell {
    pub(super) fn live_init(&mut self) {
        self.live_forget_removed_providers();
    }

    /// Something kept changed: the TV app (system news) and Home follow.
    pub(super) fn live_changed(&mut self) {
        self.live.revision += 1;
        self.live.on_now_minute = 0;
        self.home_rows_changed();
        self.system_news();
    }

    /// Many guides come one after the other: the TV app hears once they
    /// have (`system_news` compares at the next sync), Home at its next
    /// minute.
    fn live_changed_soon(&mut self) {
        self.live.revision += 1;
        self.live.on_now_minute = 0;
        self.system_news();
    }

    /// What providers no longer installed published goes.
    pub(super) fn live_forget_removed_providers(&mut self) {
        let mut changed = false;
        for p in self.live.store.providers() {
            let known = self
                .apps
                .registry
                .get(&p)
                .is_some_and(|a| a.manifest.live_tv());
            if !known {
                log::info!("live: {p} is no longer a channel provider: its channels go");
                match self.live.store.remove_provider(&p) {
                    Ok(c) => changed |= c,
                    Err(e) => log::warn!("live: {p}: {e}"),
                }
            }
        }
        if changed {
            self.live.revision += 1;
        }
    }

    /// The `LiveTv` news: the revision and who is publishing again.
    pub(super) fn live_news(&self) -> (u64, Vec<String>) {
        let mut refreshing: Vec<String> = self
            .live
            .calls
            .iter()
            .filter(|c| c.kind == CallKind::Refresh)
            .map(|c| c.provider.clone())
            .collect();
        refreshing.extend(self.live.refresh_queue.iter().cloned());
        (self.live.revision, refreshing)
    }

    pub(super) fn live_channels_of(&self, id: &str) -> usize {
        self.live.store.lineup(id).map_or(0, |l| l.channels.len())
    }

    /// What a provider publishes.
    pub(super) fn live_publish(&mut self, id: &str, req: AppRequest) {
        if !self
            .apps
            .registry
            .get(id)
            .is_some_and(|a| a.manifest.live_tv())
        {
            log::warn!(
                "live: {id} published channels without `provides = [\"live-tv\"]` in its manifest: refused"
            );
            return;
        }
        let now = time::now();
        let r = match req {
            AppRequest::PublishLineup { channels } => {
                let n = channels.len();
                let r = self.live.store.publish_lineup(id, channels, now);
                if r.is_ok() {
                    log::info!("live: {id} published {n} channels");
                }
                r
            }
            AppRequest::PublishGuide {
                channel,
                programmes,
            } => self.live.store.publish_guide(id, &channel, programmes, now),
            _ => return,
        };
        match r {
            Ok(true) => self.live_changed_soon(),
            Ok(false) => {}
            Err(e) => log::warn!("live: {id}: refused: {e}"),
        }
    }

    // ------------------------------------------------ provider runs ----

    /// The run of app `id` that can be asked something: on screen or
    /// under it, else one without a screen.
    fn provider_run(&self, id: &str) -> Option<&Running> {
        self.apps
            .running
            .iter()
            .chain(self.live.background.iter())
            .find(|r| r.id == id && !r.stopping)
    }

    /// Ask provider `id` something (`event` gets the call's id); it is
    /// started without a screen if it doesn't run. False if it can't be.
    fn call_provider(
        &mut self,
        id: &str,
        kind: CallKind,
        event: impl FnOnce(u32) -> AppEvent,
    ) -> bool {
        let Some(entry) = self
            .apps
            .registry
            .get(id)
            .filter(|a| a.manifest.live_tv())
            .cloned()
        else {
            log::warn!("live: {id} isn't a channel provider");
            return false;
        };
        if self.provider_run(id).is_none() {
            let start = self.app_start(id);
            match Running::spawn(&entry, start, crate::service_sink()) {
                Ok(r) => {
                    log::info!("live: {id} started without a screen");
                    self.live.background.push(r);
                }
                Err(e) => {
                    log::error!("live: can't start {id}: {e}");
                    return false;
                }
            }
        }
        self.live.next_call = self.live.next_call.wrapping_add(1).max(1);
        let call = self.live.next_call;
        if let Some(r) = self.provider_run(id) {
            r.send(&event(call));
        }
        let timeout = match kind {
            CallKind::Resolve { .. } => RESOLVE_TIMEOUT,
            CallKind::Refresh => REFRESH_TIMEOUT,
        };
        self.live.calls.push(Call {
            id: call,
            provider: id.into(),
            kind,
            deadline: Instant::now() + timeout,
        });
        true
    }

    /// A run without a screen that has nothing left to answer stops.
    fn stop_idle_background(&mut self) {
        let calls = &self.live.calls;
        let timeout = self.apps.stop_timeout;
        for r in self.live.background.iter_mut() {
            if !r.stopping && !calls.iter().any(|c| c.provider == r.id) {
                log::info!("live: {} answered: stopped", r.id);
                r.stop(timeout);
            }
        }
    }

    /// A provider answered.
    pub(super) fn live_answer(&mut self, provider: &str, req: AppRequest) {
        let id = match &req {
            AppRequest::ChannelResolved { id, .. } | AppRequest::LineupRefreshed { id, .. } => *id,
            _ => return,
        };
        let Some(k) = self
            .live
            .calls
            .iter()
            .position(|c| c.id == id && c.provider == provider)
        else {
            log::info!("live: {provider} answered {id}, which nobody waits for");
            return;
        };
        let call = self.live.calls.remove(k);
        match (call.kind, req) {
            (
                CallKind::Resolve { tune, preview },
                AppRequest::ChannelResolved { stream, error, .. },
            ) => {
                let r = stream.ok_or_else(|| {
                    error.unwrap_or_else(|| "The channel's app gave no stream".into())
                });
                if preview {
                    self.preview_resolved(tune, r);
                } else {
                    self.resolved(tune, r);
                }
            }
            (CallKind::Refresh, AppRequest::LineupRefreshed { error, .. }) => {
                if let Some(e) = error {
                    log::warn!("live: {provider} couldn't publish again: {e}");
                }
                self.next_refresh();
            }
            (kind, _) => {
                log::warn!("live: {provider} answered {id} ({kind:?}) with another kind")
            }
        }
        self.stop_idle_background();
        self.system_news();
    }

    /// Calls not answered in time, the programme on that changed, Home's
    /// row each minute. Whether the screen changed.
    pub(super) fn live_tick(&mut self, now: Instant) -> bool {
        let (late, keep): (Vec<Call>, Vec<Call>) = std::mem::take(&mut self.live.calls)
            .into_iter()
            .partition(|c| now >= c.deadline);
        self.live.calls = keep;
        for c in &late {
            log::warn!("live: {} didn't answer {:?} in time", c.provider, c.kind);
            match c.kind {
                CallKind::Resolve {
                    tune,
                    preview: true,
                } => self.preview_resolved(tune, Err("The channel's app didn't answer".into())),
                CallKind::Resolve { tune, .. } => {
                    self.resolved(tune, Err("The channel's app didn't answer".into()))
                }
                CallKind::Refresh => self.next_refresh(),
            }
        }
        if !late.is_empty() {
            self.stop_idle_background();
            self.system_news();
        }
        let programme = self.live_programmes();
        let home = self.nav.screen == Screen::Home && time::now() / 60 != self.live.on_now_minute;
        if home {
            self.home_rows_changed();
        }
        !late.is_empty() || programme || home
    }

    /// When `live_tick` has something to do next: a call's deadline, the
    /// programme on ending.
    pub(super) fn live_next_tick(&self) -> Option<Instant> {
        let calls = self.live.calls.iter().map(|c| c.deadline).min();
        let t = time::now();
        let ends = self.live.session.as_ref().and_then(|s| {
            let at = match (&s.on, &s.next) {
                (Some(p), _) => p.end,
                (None, Some(p)) => p.start,
                _ => return None,
            };
            Some(Instant::now() + Duration::from_secs((at - t).max(1) as u64))
        });
        [calls, ends].into_iter().flatten().min()
    }

    /// Run `generation` ended: if it was one of ours, its calls fail.
    /// Whether it was.
    pub(super) fn background_exited(&mut self, generation: u64, ok: bool, how: &str) -> bool {
        let Some(k) = self
            .live
            .background
            .iter()
            .position(|r| r.generation == generation)
        else {
            return false;
        };
        let r = self.live.background.remove(k);
        if !ok {
            log::warn!("live: {} stopped unexpectedly ({how})", r.id);
        }
        // Another run of it may still answer.
        if self.provider_run(&r.id).is_none() {
            let (gone, keep): (Vec<Call>, Vec<Call>) = std::mem::take(&mut self.live.calls)
                .into_iter()
                .partition(|c| c.provider == r.id);
            self.live.calls = keep;
            for c in gone {
                match c.kind {
                    CallKind::Resolve {
                        tune,
                        preview: true,
                    } => self.preview_resolved(tune, Err("The channel's app stopped".into())),
                    CallKind::Resolve { tune, .. } => {
                        self.resolved(tune, Err("The channel's app stopped".into()))
                    }
                    CallKind::Refresh => self.next_refresh(),
                }
            }
        }
        self.system_news();
        true
    }

    /// A run without a screen of app `id`, now wanted on screen: it is
    /// the one shown (it has started already).
    pub(super) fn take_background(&mut self, id: &str) -> Option<Running> {
        let k = self
            .live
            .background
            .iter()
            .position(|r| r.id == id && !r.stopping)?;
        Some(self.live.background.remove(k))
    }

    /// `SystemRequest::RefreshLive`: providers whose lineup is old (or
    /// that never published) publish again, one at a time.
    pub(super) fn refresh_live(&mut self) {
        let now = time::now();
        let stale: Vec<String> = self
            .apps
            .registry
            .apps
            .iter()
            .filter(|a| a.manifest.live_tv())
            .map(|a| a.manifest.id.clone())
            .filter(|id| self.live.store.stale(id, now))
            .filter(|id| {
                !self.live.refresh_queue.contains(id)
                    && !self
                        .live
                        .calls
                        .iter()
                        .any(|c| c.provider == *id && c.kind == CallKind::Refresh)
            })
            .collect();
        if stale.is_empty() {
            return;
        }
        log::info!("live: publishing again: {}", stale.join(", "));
        let idle = !self.live.calls.iter().any(|c| c.kind == CallKind::Refresh);
        self.live.refresh_queue.extend(stale);
        if idle {
            self.next_refresh();
        }
        self.system_news();
    }

    fn next_refresh(&mut self) {
        while let Some(id) = self.live.refresh_queue.pop_front() {
            if self.call_provider(&id, CallKind::Refresh, |id| AppEvent::RefreshLineup { id }) {
                return;
            }
        }
        // All done: what they published shows.
        self.live_changed();
    }

    // ---------------------------------------------------- watching ----

    /// Ask provider `id` where `channel` plays, for preview `tune`.
    pub(super) fn ask_provider_for_preview(
        &mut self,
        id: &str,
        tune: u64,
        channel: String,
    ) -> bool {
        self.call_provider(
            id,
            CallKind::Resolve {
                tune,
                preview: true,
            },
            |id| AppEvent::ResolveChannel { id, channel },
        )
    }

    /// `SystemRequest::Watch`, from the app of run `owner`.
    pub(super) fn watch(&mut self, owner: u64, channel: ChannelRef, mut zap: Vec<ChannelRef>) {
        // Full screen now: the preview gives up the player.
        self.preview_yield();
        zap.dedup();
        let at = match zap.iter().position(|c| *c == channel) {
            Some(i) => i,
            None => {
                zap.insert(0, channel);
                0
            }
        };
        // Something else plays: it stops, and its app hears where.
        if self.player.state.is_some() {
            self.stop_playback();
        }
        self.live.session = Some(Session {
            owner,
            zap,
            at,
            channel: LiveChannel::default(),
            tune: 0,
            resolving: false,
            error: None,
            on: None,
            next: None,
        });
        self.tune(at);
    }

    /// Live TV plays: its channel list's size and the channel on.
    pub(super) fn live_counts(&self) -> Option<(usize, usize)> {
        self.live
            .session
            .as_ref()
            .filter(|_| self.nav.screen == Screen::Player)
            .map(|s| (s.zap.len(), s.at))
    }

    /// The next channel (1) or the one before (-1), round the list.
    pub(super) fn zap(&mut self, d: i32) {
        let Some(s) = &self.live.session else { return };
        let n = s.zap.len() as i64;
        if n <= 1 {
            self.show_controls();
            return;
        }
        let at = (s.at as i64 + d as i64).rem_euclid(n) as usize;
        self.tune(at);
    }

    /// Tune to channel `at` of the session's list.
    pub(super) fn tune(&mut self, at: usize) {
        let Some(s) = self.live.session.as_mut() else {
            return;
        };
        let Some(c) = s.zap.get(at).cloned() else {
            return;
        };
        s.at = at;
        s.tune += 1;
        s.error = None;
        s.resolving = false;
        s.on = None;
        s.next = None;
        let (owner, tune) = (s.owner, s.tune);
        let channel = self.live.store.channel(&c);
        s.channel = channel.clone().unwrap_or_else(|| LiveChannel {
            id: c.channel.clone(),
            name: c.channel.clone(),
            ..Default::default()
        });
        log::info!("live: tuning to {} of {}", s.channel.name, c.provider);
        self.live_programmes();
        if let Err(e) = self.live.store.watched(&c, time::now()) {
            log::warn!("live: {e}");
        }
        self.live_changed();
        // Whatever played stops; the screen stays.
        if self.player.state.is_some() {
            self.services.player(PlayerCommand::Stop);
        }
        self.host.video(None);
        self.player.video = false;
        self.player.owner = Some((owner, matte_live::uri(&c)));
        self.live_screen();
        let Some(ch) = channel else {
            return self.live_failed(tune, "This channel isn't available any more".into());
        };
        match ch.source {
            ChannelSource::Stream(stream) => self.resolved(tune, Ok(stream)),
            ChannelSource::Resolve => {
                if let Some(s) = self.live.session.as_mut() {
                    s.resolving = true;
                }
                let channel = c.channel.clone();
                if !self.call_provider(
                    &c.provider,
                    CallKind::Resolve {
                        tune,
                        preview: false,
                    },
                    |id| AppEvent::ResolveChannel { id, channel },
                ) {
                    self.live_failed(tune, "The channel's app can't be started".into());
                }
            }
        }
    }

    /// The player screen for the channel being tuned to: up, its banner
    /// shown, nothing playing yet.
    fn live_screen(&mut self) {
        self.player.now = Some(self.live_now_playing());
        self.player.poster = None;
        self.player.stats = None;
        self.player.display_note = String::new();
        self.player.signal_note = String::new();
        self.player.info = None;
        self.player.tracks = (None, None);
        self.player.state = Some(PlaybackState::Opening);
        self.player.position_ms = 0;
        self.player.error = None;
        self.player.seeking.reset();
        if self.nav.screen != Screen::Player {
            self.revert_mode_at = None;
            self.nav.open_player();
        } else {
            self.nav.close_player_panel();
            self.nav.player_button = None;
        }
        self.show_controls();
    }

    /// Where tune `tune` plays, or why it can't.
    fn resolved(&mut self, tune: u64, r: Result<LiveStream, String>) {
        let Some(s) = self.live.session.as_mut().filter(|s| s.tune == tune) else {
            return; // zapped on meanwhile
        };
        s.resolving = false;
        match r {
            Ok(stream) => {
                let now = self.live_now_playing();
                if !self.start_playback_input(PlayerInput::live(stream.url, stream.headers), 0, now)
                {
                    self.live_failed(tune, "The player service isn't running".into());
                }
            }
            Err(e) => self.live_failed(tune, e),
        }
    }

    /// The channel can't play: the banner says why, and the viewer can
    /// zap on.
    fn live_failed(&mut self, tune: u64, why: String) {
        let Some(s) = self.live.session.as_mut().filter(|s| s.tune == tune) else {
            return;
        };
        log::warn!("live: {}: {why}", s.channel.name);
        s.error = Some(matte_settings::reason_or(
            &why,
            "Couldn't play this channel.",
        ));
        s.resolving = false;
        self.player.state = Some(PlaybackState::Paused);
        self.show_controls();
    }

    /// The player failed while live TV plays: the session stays (whether
    /// to zap on is the viewer's to decide). True if it was live.
    /// `plain`: the player's words for the viewer, shown as they are
    /// (decision 0062).
    pub(super) fn live_player_failed(&mut self, why: String, plain: Option<String>) -> bool {
        let Some(tune) = self.live.session.as_ref().map(|s| s.tune) else {
            return false;
        };
        self.services.player(PlayerCommand::Stop);
        self.host.video(None);
        self.player.video = false;
        self.live_failed(tune, why);
        if let (Some(plain), Some(s)) = (plain, self.live.session.as_mut()) {
            s.error = Some(plain);
        }
        true
    }

    /// Live TV stopped (Back, Home, another title).
    pub(super) fn live_stopped(&mut self) {
        if self.live.session.take().is_some() {
            log::info!("live: stopped");
        }
    }

    pub(super) fn live_error(&self) -> Option<&str> {
        self.live.session.as_ref()?.error.as_deref()
    }

    /// Live TV kept for pausing: where the playhead is in what is kept,
    /// and its length (ms); at its end, it plays live.
    pub(super) fn live_span(&self) -> Option<(u64, u64)> {
        self.live.session.as_ref()?;
        let t = self.player.timeshift?;
        Some((t.window_ms.saturating_sub(t.behind_ms), t.window_ms))
    }

    /// Back to live (Go to live, or the end of what is kept), playing.
    pub(super) fn go_live(&mut self) {
        if let Some(t) = self.player.timeshift.as_mut() {
            t.behind_ms = 0;
        }
        self.player.seeking.scrub = None;
        self.services
            .player(PlayerCommand::SeekLive { behind_ms: 0 });
        if self.player.state != Some(PlaybackState::Playing) {
            self.services.player(PlayerCommand::Play);
        }
        // Its button goes: back to the bar.
        self.nav.player_button = None;
        self.nav.close_player_panel();
        self.live_programmes_at_playhead();
        self.show_controls();
    }

    /// The wall time at the playhead: now, minus how far behind live.
    fn live_playhead_time(&self) -> i64 {
        let behind = self.player.timeshift.map_or(0, |t| t.behind_ms);
        time::now() - (behind / 1000) as i64
    }

    /// The playhead moved (behind live, or back): the programme there.
    pub(super) fn live_programmes_at_playhead(&mut self) {
        if self.live_programmes() {
            self.sync();
        }
    }

    /// The programme on and the next, at the playhead (behind live, what
    /// was on then), for the channel on; the player's title and About
    /// follow. Whether they changed.
    fn live_programmes(&mut self) -> bool {
        let t = self.live_playhead_time();
        let Some(s) = self.live.session.as_mut() else {
            return false;
        };
        let Some(c) = s.zap.get(s.at) else {
            return false;
        };
        let known = s.on.is_some() || s.next.is_some();
        let due = s.on.as_ref().is_some_and(|p| t >= p.end || t < p.start)
            || s.next.as_ref().is_some_and(|p| t >= p.start);
        if known && !due {
            return false;
        }
        let guide = self.live.store.guide(c);
        let (on, next) = matte_live::now_next(&guide, t);
        let (on, next) = (on.cloned(), next.cloned());
        if (&on, &next) == (&s.on, &s.next) {
            return false;
        }
        s.on = on;
        s.next = next;
        let now = self.live_now_playing();
        if let Some(p) = self.player.now.as_mut() {
            *p = now;
        }
        true
    }

    /// What the player's controls say: the programme, on its channel.
    fn live_now_playing(&self) -> NowPlaying {
        let Some(s) = &self.live.session else {
            return NowPlaying::default();
        };
        let (title, subtitle) = match &s.on {
            Some(p) if !p.subtitle.is_empty() => (p.title.clone(), p.subtitle.clone()),
            Some(p) => (p.title.clone(), p.episode.clone()),
            None => (s.channel.name.clone(), String::new()),
        };
        NowPlaying {
            title,
            subtitle,
            about: s.on.as_ref().map(|p| about(p, &s.channel)),
            ..Default::default()
        }
    }

    /// The player's time line while live: the programme's, from its start
    /// to its end, filled up to now. Paused or behind live (or moving the
    /// playhead): what is kept, the playhead in it, the time it shows on
    /// the left and how far behind live on the right.
    pub(super) fn sync_live_time(&self, ui: &AppWindow) {
        let Some(s) = &self.live.session else { return };
        let span = self.live_span();
        let shifted = span.is_some_and(|(at, len)| {
            at < len
                || self.player.state != Some(PlaybackState::Playing)
                || self.player.seeking.scrub.is_some()
        });
        ui.set_player_live_shift(shifted);
        ui.set_player_live_behind(
            span.filter(|(at, len)| len - at >= 1000)
                .map_or(String::new(), |(at, len)| behind_text(len - at))
                .into(),
        );
        if let (true, Some((at, len))) = (shifted, span) {
            let scrub = self.player.seeking.scrub.map(|s| s.to_ms.min(len));
            let head = scrub.unwrap_or(at);
            let frac = |ms: u64| (ms as f32 / len.max(1) as f32).clamp(0.0, 1.0);
            ui.set_player_scrubbing(scrub.is_some());
            ui.set_player_has_trick(false);
            ui.set_player_head(if len == 0 { 1.0 } else { frac(head) });
            ui.set_player_progress(if len == 0 { 1.0 } else { frac(at) });
            // Under the playhead, the time it shows (Live at the end); on
            // the right, how far behind live that is.
            let head_behind = len.saturating_sub(head);
            let at_end = head_behind < 1000;
            ui.set_player_elapsed(
                if at_end {
                    "Live".to_string()
                } else {
                    time::hm(time::now() - (head_behind / 1000) as i64)
                }
                .into(),
            );
            ui.set_player_remaining(
                if at_end {
                    String::new()
                } else {
                    behind_text(head_behind)
                }
                .into(),
            );
            ui.set_player_ends_at("".into());
            return;
        }
        let now = time::now();
        let (progress, from, to, left) = match &s.on {
            Some(p) => (
                elapsed(p, now),
                time::hm(p.start),
                time::hm(p.end),
                time::left(p.end - now),
            ),
            None => (0.0, String::new(), String::new(), String::new()),
        };
        ui.set_player_scrubbing(false);
        ui.set_player_has_trick(false);
        ui.set_player_head(progress);
        ui.set_player_progress(progress);
        ui.set_player_elapsed(from.into());
        ui.set_player_remaining(to.into());
        ui.set_player_ends_at(left.into());
    }

    /// The banner (the channel, what is next, what is wrong) and the
    /// channel list.
    pub(super) fn sync_live(&mut self, ui: &AppWindow) {
        let Some(logo) = self.live.session.as_ref().map(|s| s.channel.logo.clone()) else {
            ui.set_player_live(false);
            ui.set_player_live_guide_open(false);
            return;
        };
        let logo = self.live_logo(logo);
        let Some(s) = &self.live.session else { return };
        ui.set_player_live(true);
        ui.set_player_live_number(s.channel.number.as_str().into());
        ui.set_player_live_name(s.channel.name.as_str().into());
        ui.set_player_live_has_logo(logo.is_some());
        ui.set_player_live_logo(logo.unwrap_or_default());
        let next = s
            .next
            .as_ref()
            .map(|p| format!("Next  {}  {}", time::hm(p.start), p.title))
            .unwrap_or_default();
        ui.set_player_live_next(next.into());
        let status = match (&s.error, s.resolving, self.player.state) {
            (Some(e), _, _) => e.clone(),
            (None, true, _) | (None, _, Some(PlaybackState::Opening)) => "Tuning…".into(),
            _ => String::new(),
        };
        ui.set_player_live_status(status.into());
        ui.set_player_live_failed(s.error.is_some());

        let open = self
            .nav
            .live_guide
            .filter(|_| self.nav.screen == Screen::Player);
        ui.set_player_live_guide_open(open.is_some());
        ui.set_player_live_guide_focus(open.map_or(-1, |i| i as i32));
        if open.is_some() {
            let rows = self.live_rows();
            update_model(&self.m_live_rows, rows);
        }
    }

    /// The channel list's rows: every channel zapped through, what is on.
    fn live_rows(&mut self) -> Vec<LiveRow> {
        let Some(s) = &self.live.session else {
            return vec![];
        };
        let now = time::now();
        let (zap, on) = (s.zap.clone(), s.at);
        let mut lineups: HashMap<String, Option<matte_live::Lineup>> = HashMap::new();
        let mut rows = Vec::with_capacity(zap.len());
        for (i, c) in zap.iter().enumerate() {
            let ch = lineups
                .entry(c.provider.clone())
                .or_insert_with(|| self.live.store.lineup(&c.provider))
                .as_ref()
                .and_then(|l| l.channels.iter().find(|x| x.id == c.channel))
                .cloned();
            let guide = self.live.store.guide(c);
            let (p, _) = matte_live::now_next(&guide, now);
            let logo = self.live_logo(ch.as_ref().and_then(|ch| ch.logo.clone()));
            rows.push(LiveRow {
                number: ch.as_ref().map_or("", |c| c.number.as_str()).into(),
                name: ch
                    .as_ref()
                    .map_or(c.channel.as_str(), |c| c.name.as_str())
                    .into(),
                has_logo: logo.is_some(),
                logo: logo.unwrap_or_default(),
                title: p.map_or("", |p| p.title.as_str()).into(),
                time: p
                    .map(|p| time::span(p.start, p.end))
                    .unwrap_or_default()
                    .into(),
                progress: p.map_or(-1.0, |p| elapsed(p, now)),
                on: i == on,
            });
        }
        rows
    }

    /// A channel's logo, fitted in its box; decoded on a thread the first
    /// time (`None` meanwhile).
    fn live_logo(&mut self, path: Option<String>) -> Option<slint::Image> {
        let path = path?;
        if let Some(l) = self.live.logos.get(&path) {
            return l.clone();
        }
        // Asked for once: `None` until it is decoded.
        self.live.logos.insert(path.clone(), None);
        let scale = self.picture_scale();
        std::thread::Builder::new()
            .name("logo".into())
            .spawn(move || {
                let img = matte_picture::open(std::path::Path::new(&path))
                    .map_err(|e| log::warn!("live: {path}: {e}"))
                    .ok()
                    .map(|i| {
                        let i = i.into_rgba8();
                        let size = matte_picture::contain_size(
                            (i.width(), i.height()),
                            matte_picture::px(LOGO, scale),
                            true,
                        );
                        matte_picture::rgba_buffer(&matte_picture::resize_rgba(&i, size))
                    });
                on_ui(move |s| {
                    s.live.logos.insert(path, img.map(matte_picture::rgba_image));
                });
            })
            .ok();
        None
    }

    /// The window's scale changed: logos are made again for it.
    pub(super) fn live_rescale(&mut self) {
        self.live.logos.clear();
    }

    /// Live TV as if it played (headless renders): channels and a guide in
    /// the store, the second channel on, its banner up. No player.
    pub fn live_demo(&mut self) {
        use matte_ipc::app::LiveStream;
        let now = time::now();
        let base = now - now.rem_euclid(1800);
        let names = [
            ("1", "Northwind One"),
            ("2", "Harbour News"),
            ("3", "Copper Sport"),
            ("4", "Atlas Cinema"),
        ];
        let shows = [
            ["Morning Coast", "The Long Table"],
            ["News at Six", "World Desk"],
            ["Match Day Live", "Goals Review"],
            ["Arrival at Dawn", "Copper Coast"],
        ];
        let channels: Vec<LiveChannel> = names
            .iter()
            .map(|(n, name)| LiveChannel {
                id: name.to_lowercase().replace(' ', "-"),
                number: (*n).into(),
                name: (*name).into(),
                source: ChannelSource::Stream(LiveStream {
                    url: format!("http://demo.invalid/{n}.ts"),
                    headers: vec![],
                }),
                ..Default::default()
            })
            .collect();
        let p = "matte.iptv";
        if let Err(e) = self.live.store.publish_lineup(p, channels.clone(), now) {
            log::warn!("live demo: {e}");
        }
        for (k, c) in channels.iter().enumerate() {
            let start = base - 1200 + k as i64 * 300;
            let guide = vec![
                Programme {
                    start,
                    end: base + 1800,
                    title: shows[k][0].into(),
                    description: "What is on now, as the guide says it.".into(),
                    categories: vec!["News".into()],
                    episode: "S2 E4".into(),
                    ..Default::default()
                },
                Programme {
                    start: base + 1800,
                    end: base + 5400,
                    title: shows[k][1].into(),
                    ..Default::default()
                },
            ];
            let _ = self.live.store.publish_guide(p, &c.id, guide, now);
        }
        let zap: Vec<ChannelRef> = channels
            .iter()
            .map(|c| ChannelRef {
                provider: p.into(),
                channel: c.id.clone(),
            })
            .collect();
        self.live.session = Some(Session {
            owner: 0,
            channel: channels[1].clone(),
            zap,
            at: 1,
            tune: 1,
            resolving: false,
            error: None,
            on: None,
            next: None,
        });
        self.live_programmes();
        self.player.now = Some(self.live_now_playing());
        self.player.state = Some(PlaybackState::Playing);
        self.nav.open_player();
        self.show_controls();
        self.sync();
    }

    /// `live_demo`, paused 2:31 behind live with 8 minutes kept.
    pub fn live_demo_paused(&mut self) {
        self.live_demo();
        self.player.timeshift = Some(super::player::Timeshift {
            behind_ms: 151_000,
            window_ms: 480_000,
        });
        self.player.state = Some(PlaybackState::Paused);
        self.live_programmes();
        self.show_controls();
        self.sync();
    }

    // ------------------------------------------------------- Home ----

    /// Home's On now row (a row of the TV app's, made by the shell: the
    /// app doesn't run to keep it up to date): what is on the channels
    /// watched last, then the favourites, then the others. None
    /// while the TV app isn't on Home, or nothing is on.
    pub(super) fn on_now_row(&mut self) -> Option<matte_ipc::app::Channel> {
        use matte_ipc::app::{Channel, ChannelKind, ContentItem};
        if !self.home_ids.iter().any(|id| id == TV_APP) {
            return None;
        }
        let now = time::now();
        self.live.on_now_minute = now / 60;
        let viewer = self.live.store.viewer();
        let mut channels: Vec<ChannelRef> =
            viewer.recent.iter().map(|w| w.channel.clone()).collect();
        for f in &viewer.favourites {
            if !channels.contains(f) {
                channels.push(f.clone());
            }
        }
        // Then the others, in their order, to fill the row.
        for p in self.live.store.providers() {
            if channels.len() >= ON_NOW_CARDS {
                break;
            }
            if let Some(l) = self.live.store.lineup(&p) {
                for c in l.channels {
                    let r = ChannelRef {
                        provider: p.clone(),
                        channel: c.id,
                    };
                    if !channels.contains(&r) {
                        channels.push(r);
                    }
                }
            }
        }
        let mut items = Vec::new();
        for c in channels {
            if items.len() >= ON_NOW_CARDS {
                break;
            }
            let Some(ch) = self.live.store.channel(&c) else {
                continue; // gone since
            };
            let guide = self.live.store.guide(&c);
            let (p, _) = matte_live::now_next(&guide, now);
            items.push(ContentItem {
                id: matte_live::uri(&c),
                title: p.map_or(ch.name.clone(), |p| p.title.clone()),
                subtitle: match p {
                    Some(p) => format!("{} · {}", ch.name, time::left(p.end - now)),
                    None => ch.name.clone(),
                },
                uri: matte_live::uri(&c),
                image: p.and_then(|p| p.image.clone()),
                progress: p.map(|p| elapsed(p, now)),
                featured: None,
            });
        }
        (!items.is_empty()).then(|| Channel {
            id: "on-now".into(),
            kind: ChannelKind::Other,
            title: "On now".into(),
            items,
        })
    }
}
