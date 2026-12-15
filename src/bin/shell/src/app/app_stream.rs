//! Video and sound a sandboxed app feeds,
//! played by the system player under the app's UI (Starboard's punch-out).
//!
//! The app downloads and demuxes; it writes compressed video (IVF) and
//! sound (ADTS) into pipes (`org.matte.player.v1.OpenStream`). The shell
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
}

/// The player's input for an app's stream.
pub(super) fn stream_input(
    video: Option<&str>,
    audio: Option<&str>,
    audio_offset_ms: i64,
) -> PlayerInput {
    PlayerInput::Custom(CustomInput {
        live: true,
        video: video.map(|v| SourceSpec {
            format: Some("ivf".into()),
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
            } => self.stream_start(generation, top, video, audio, audio_offset_ms),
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

    fn stream_refused(&mut self, generation: u64, paths: &[&str], why: &str) {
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
        video: Option<String>,
        audio: Option<String>,
        audio_offset_ms: i64,
    ) {
        let paths: Vec<String> = video.iter().chain(audio.iter()).cloned().collect();
        let refs: Vec<&str> = paths.iter().map(String::as_str).collect();
        if !top || self.nav.screen != Screen::App {
            return self.stream_refused(generation, &refs, "Only the app on screen can play");
        }
        // On the app's screen nothing else plays full screen: a preview or
        // an app's sound stop below. (Not `player.state`: a stream that
        // ended leaves the player's last state there.)
        if !self.player.connected && !self.try_player() {
            return self.stream_refused(generation, &refs, "The player service isn't running");
        }
        // A new stream replaces the old one (a seek): its frames stay
        // under the UI until the new one's come.
        if self.app_stream.is_some() {
            self.stream_stop(None, true);
        }
        self.audio_stop(Some("Something else is playing".into()));
        self.preview_yield();
        self.player.title = self.player.title.wrapping_add(1).max(1);
        let title = self.player.title;
        log::info!(
            "stream: app run {generation}: video {}, sound {} (offset {audio_offset_ms} ms)",
            video.is_some(),
            audio.is_some()
        );
        // Full screen, as the player screen asks: planes or the GPU.
        self.send_output();
        self.services.player(PlayerCommand::Open {
            input: stream_input(video.as_deref(), audio.as_deref(), audio_offset_ms),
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
            PlayerEvent::DisplayPlan { title, .. } if *title == s.title => {
                // No mode switch, no HDR: it plays as the screen is.
                s.opened = true;
                if s.playing {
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
                s.position_ms = *position_ms;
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
            PlayerEvent::State {
                state: PlaybackState::Ended,
            } => self.stream_stop(None, false),
            PlayerEvent::Error { message, .. } => {
                log::warn!("stream: {message}");
                self.stream_stop(Some(message.clone()), false);
            }
            _ => {}
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stream_is_ivf_video_and_adts_sound_on_one_timeline() {
        let PlayerInput::Custom(c) =
            stream_input(Some("/run/matte/v.ivf"), Some("/run/matte/a.aac"), 40)
        else {
            panic!("custom");
        };
        assert!(c.live);
        let v = c.video.unwrap();
        assert_eq!(v.uri, "/run/matte/v.ivf");
        assert_eq!(v.format.as_deref(), Some("ivf"));
        assert_eq!(c.audio.len(), 1);
        assert_eq!(c.audio[0].source.format.as_deref(), Some("aac"));
        assert_eq!(c.audio[0].source.offset_ms, 40);
    }

    #[test]
    fn sound_alone_has_no_video_source() {
        let PlayerInput::Custom(c) = stream_input(None, Some("/a.aac"), 0) else {
            panic!("custom");
        };
        assert!(c.video.is_none());
        assert_eq!(c.audio.len(), 1);
    }
}
