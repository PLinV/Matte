//! Video and sound a sandboxed app feeds,
//! played by the system player under the app's UI (Starboard's punch-out).
//!
//! The app downloads and demuxes; it writes compressed video (IVF) and
//! sound (ADTS) into pipes (`dev.mattetv.player.v1.OpenStream`). The shell
//! opens the player on them as a live custom input and shows its frames
//! under the UI the way the player screen does (a display plane, or drawn
//! by the GPU), with the app's screen left transparent: the app's own
//! frame shows the video wherever it is transparent. The app drives it
//! (play, pause, a new stream to seek) and hears where it is.
//!
//! Like an app's audio stream (decision 0041), it belongs to the app on
//! top: it ends when that app stops it, closes its pipes, leaves the top,
//! or when anything else plays.

use super::*;
use crate::apps::stream_pipes;
use matte_ipc::app::{PlaybackProgress, PlaybackResult, StreamRequest};

/// The stream that plays, if any.
#[derive(Debug)]
pub(super) struct AppStream {
    /// The app's run.
    generation: u64,
    /// The player's title id for it.
    title: u64,
    /// Its named pipes.
    paths: Vec<String>,
    /// The app asked to play.
    playing: bool,
    /// The player can play it (`DisplayPlan`).
    opened: bool,
    /// Its frames are under the UI.
    video: bool,
    bounds: Option<[u32; 4]>,
    position_ms: u64,
    /// The app gave the video's frame rate: the display follows it.
    pub(super) follow_rate: bool,
    info: Option<MediaInfo>,
}

impl AppStream {
    /// One that plays, of the app of run `generation`.
    #[cfg(test)]
    pub(super) fn playing(generation: u64) -> Self {
        Self {
            generation,
            title: 1,
            paths: vec![],
            playing: true,
            opened: true,
            video: true,
            bounds: None,
            position_ms: 0,
            follow_rate: false,
            info: None,
        }
    }

    /// It plays, without a picture.
    pub(super) fn sound_only(&self) -> bool {
        self.playing && !self.video
    }

    /// App streams consume their own player events, so the regular player's
    /// watching() check cannot see them. Only moving video counts as activity.
    fn progress(&mut self, position_ms: u64, paused: bool, now: Instant, last_input: &mut Instant) {
        if self.video && self.playing && !paused && position_ms > self.position_ms {
            *last_input = now;
        }
        self.position_ms = position_ms;
    }
}

/// The player's input for an app's stream.
pub(super) fn stream_input(
    video: Option<&str>,
    audio: Option<&str>,
    audio_offset_ms: i64,
    frame_rate: Option<(u32, u32)>,
) -> PlayerInput {
    PlayerInput::Custom(CustomInput {
        live: true,
        video: video.map(|v| SourceSpec {
            format: Some("ivf".into()),
            frame_rate,
            ..SourceSpec::new(v)
        }),
        audio: audio
            .map(|a| AudioSpec {
                source: SourceSpec {
                    format: Some("aac".into()),
                    offset_ms: audio_offset_ms,
                    ..SourceSpec::new(a)
                },
                language: None,
                title: None,
                default: true,
            })
            .into_iter()
            .collect(),
        ..Default::default()
    })
}

impl Shell {
    /// What an app asks of its stream.
    pub(super) fn app_stream(&mut self, generation: u64, top: bool, req: StreamRequest) {
        let mine = self
            .app_stream
            .as_ref()
            .is_some_and(|s| s.generation == generation);
        match req {
            StreamRequest::Start {
                video,
                audio,
                audio_offset_ms,
                frame_rate,
            } => self.stream_start(generation, top, (video, audio), audio_offset_ms, frame_rate),
            StreamRequest::Bounds { rect } => {
                if let Some(s) = self
                    .app_stream
                    .as_mut()
                    .filter(|s| s.generation == generation && top)
                {
                    s.bounds = Some(rect);
                    if s.video {
                        self.host.stream_bounds(rect);
                    }
                }
            }
            StreamRequest::Play if mine => {
                let opened = self.app_stream.as_mut().map(|s| {
                    s.playing = true;
                    s.opened
                });
                if opened == Some(true) {
                    self.services.player(PlayerCommand::Play);
                }
            }
            StreamRequest::Pause if mine => {
                if let Some(s) = self.app_stream.as_mut() {
                    s.playing = false;
                }
                self.services.player(PlayerCommand::Pause);
            }
            StreamRequest::Stop if mine => self.stream_stop(None, false),
            StreamRequest::Play | StreamRequest::Pause | StreamRequest::Stop => {}
        }
    }

    fn stream_refused(&mut self, generation: u64, paths: &[&str], why: String) {
        log::info!("stream: refused: {why}");
        stream_pipes::remove(paths);
        if let Some(r) = self.running(generation) {
            r.send(&AppEvent::PlaybackEnded(PlaybackResult {
                url: matte_api::player::STREAM_URL.into(),
                position_ms: 0,
                duration_ms: 0,
                finished: false,
                error: Some(why.to_string()),
            }));
        }
    }

    fn stream_start(
        &mut self,
        generation: u64,
        top: bool,
        (video, audio): (Option<String>, Option<String>),
        audio_offset_ms: i64,
        frame_rate: Option<(u32, u32)>,
    ) {
        let paths: Vec<String> = video.iter().chain(audio.iter()).cloned().collect();
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        if !top || self.nav.screen != Screen::App {
            return self.stream_refused(generation, &refs, tr!("Only the app on screen can play"));
        }
        // On the app's screen nothing else plays full screen: a preview or
        // an app's sound stop below. (Not `player.state`: a stream that
        // ended leaves the player's last state there.)
        if !self.player.connected && !self.try_player() {
            return self.stream_refused(generation, &refs, tr!("The player service isn't running"));
        }
        // A new stream replaces the old one (a seek): its frames stay
        // under the UI until the new one's come.
        if self.app_stream.is_some() {
            self.stream_stop(None, true);
        }
        self.audio_stop(Some(tr!("Something else is playing")));
        self.preview_yield();
        self.player.title = self.player.title.wrapping_add(1).max(1);
        let title = self.player.title;
        log::info!(
            "stream: app run {generation}: video {}, sound {} (offset {audio_offset_ms} ms)",
            video.is_some(),
            audio.is_some()
        );
        if frame_rate.is_some() {
            // The rate the one before left may be this one's too (a seek).
            self.revert_mode_at = None;
        }
        // Full screen, as the player screen asks: planes or the GPU.
        self.send_output();
        self.services.player(PlayerCommand::Open {
            input: stream_input(
                video.as_deref(),
                audio.as_deref(),
                audio_offset_ms,
                frame_rate,
            ),
            start_ms: 0,
            title,
            muted: false,
        });
        self.app_stream = Some(AppStream {
            generation,
            title,
            paths,
            playing: false,
            opened: false,
            video: false,
            bounds: None,
            position_ms: 0,
            follow_rate: frame_rate.is_some(),
            info: None,
        });
    }

    /// End the stream, telling its app why (`error`) if it is still there.
    /// `replaced`: a new one follows at once (the video stays shown).
    pub(super) fn stream_stop(&mut self, error: Option<String>, replaced: bool) {
        let Some(s) = self.app_stream.take() else {
            return;
        };
        log::info!("stream: the stream of app run {} ends", s.generation);
        self.services.player(PlayerCommand::Stop);
        self.stream_left = Some(s.title);
        self.player.state = None;
        let refs: Vec<&str> = s.paths.iter().map(String::as_str).collect();
        stream_pipes::remove(&refs);
        self.display_left();
        if !replaced {
            self.host.video(None);
            if let Some(ui) = self.ui.upgrade() {
                ui.set_app_video(false);
            }
        }
        if let Some(r) = self.running(s.generation) {
            r.send(&AppEvent::PlaybackEnded(PlaybackResult {
                url: matte_api::player::STREAM_URL.into(),
                position_ms: s.position_ms,
                duration_ms: 0,
                finished: error.is_none() && !replaced,
                error,
            }));
        }
    }

    /// The player opened `title` after the shell left it. An app's stream
    /// can end while the player still opens it (an app closes a preview at
    /// once): the Stop sent then is lost and the player would go on with a
    /// dead stream, holding the screen's planes and the sound. Stopped
    /// unless something was opened since.
    pub(super) fn stream_opened_late(&mut self, title: u64) {
        if self.stream_left == Some(title)
            && self.player.title == title
            && self.app_stream.is_none()
        {
            log::info!("stream: the player opened an ended stream; stopping it");
            self.services.player(PlayerCommand::Stop);
            self.stream_left = None;
        }
    }

    /// The apps on screen changed: a stream whose app isn't on top ends.
    pub(super) fn stream_follow_top(&mut self) {
        let top = self.apps.running.last().map(|r| r.generation);
        if self
            .app_stream
            .as_ref()
            .is_some_and(|s| Some(s.generation) != top)
        {
            self.stream_stop(None, false);
        }
    }

    /// The player's news while a stream plays: whether it was the stream's.
    pub(super) fn stream_player_event(&mut self, ev: &PlayerEvent) -> bool {
        let Some(s) = self.app_stream.as_mut() else {
            return false;
        };
        match ev {
            PlayerEvent::Opened { info, title } if *title == s.title => {
                s.info = Some(info.clone());
            }
            PlayerEvent::DisplayPlan { plan, title } if *title == s.title => {
                s.opened = true;
                let playing = s.playing;
                // The refresh rate follows a video whose rate the app gave.
                // No HDR: the app draws its UI over it.
                if let Some(info) = s.info.take().filter(|_| s.follow_rate) {
                    let plan = DisplayPlan {
                        hdr: None,
                        ..plan.clone()
                    };
                    self.apply_display_plan(plan, &info);
                }
                // Only now: TVs blank while they resync.
                if playing {
                    self.services.player(PlayerCommand::Play);
                }
            }
            PlayerEvent::Video { path, .. } => {
                s.video = true;
                self.host.video(Some(path));
                if let Some(rect) = s.bounds {
                    self.host.stream_bounds(rect);
                }
                if let Some(ui) = self.ui.upgrade() {
                    ui.set_app_video(true);
                }
            }
            PlayerEvent::Progress {
                position_ms,
                duration_ms,
                paused,
                title,
            } if *title == s.title || *title == 0 => {
                s.progress(*position_ms, *paused, Instant::now(), &mut self.last_input);
                let generation = s.generation;
                let dropped_frames = if s.video && s.bounds.is_some() {
                    self.host.video_totals().map(|t| t.dropped)
                } else {
                    None
                };
                let p = PlaybackProgress {
                    dropped_frames,
                    url: matte_api::player::STREAM_URL.into(),
                    position_ms: *position_ms,
                    duration_ms: *duration_ms,
                    paused: *paused,
                };
                if let Some(r) = self.running(generation) {
                    r.send(&AppEvent::PlaybackProgress(p));
                }
            }
            _ => match audio_stream::stream_over(ev, s.title, s.opened) {
                Some(None) => self.stream_stop(None, false),
                Some(Some(message)) => {
                    log::warn!("stream: {message}");
                    self.stream_stop(Some(message), false);
                }
                None => {}
            },
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_advancing_app_video_defers_the_screen_saver() {
        let start = Instant::now();
        let mut last = start;
        let mut s = AppStream::playing(1);
        let timeout = Duration::from_secs(600);
        for sec in (10..=2400).step_by(10) {
            let now = start + Duration::from_secs(sec);
            assert!(now.duration_since(last) < timeout);
            s.progress(sec * 1000, false, now, &mut last);
        }
        let end = last;
        let later = end + timeout;
        s.progress(2_400_000, false, later, &mut last); // stalled
        s.progress(2_401_000, true, later, &mut last); // paused by the player
        s.playing = false;
        s.progress(2_402_000, false, later, &mut last); // pending pause
        s.playing = true;
        s.video = false;
        s.progress(2_403_000, false, later, &mut last); // audio only
        assert_eq!(last, end);
        assert!(later.duration_since(last) >= timeout);
    }

    #[test]
    fn the_stream_is_ivf_video_and_adts_sound_on_one_timeline() {
        let PlayerInput::Custom(c) = stream_input(
            Some("/run/matte/v.ivf"),
            Some("/run/matte/a.aac"),
            40,
            Some((25, 1)),
        ) else {
            panic!("custom");
        };
        assert!(c.live);
        let v = c.video.unwrap();
        assert_eq!(v.uri, "/run/matte/v.ivf");
        assert_eq!(v.format.as_deref(), Some("ivf"));
        assert_eq!(v.frame_rate, Some((25, 1)));
        assert_eq!(c.audio.len(), 1);
        assert_eq!(c.audio[0].source.format.as_deref(), Some("aac"));
        assert_eq!(c.audio[0].source.offset_ms, 40);
    }

    #[test]
    fn sound_alone_has_no_video_source() {
        let PlayerInput::Custom(c) = stream_input(None, Some("/a.aac"), 0, None) else {
            panic!("custom");
        };
        assert!(c.video.is_none());
        assert_eq!(c.audio.len(), 1);
    }
}
