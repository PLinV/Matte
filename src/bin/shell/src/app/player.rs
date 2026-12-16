//! The system player: the title playing, its controls, and what the
//! playback tells. Its information panel, what the display does for a
//! video, skip ranges and the player screen's sync are modules of their
//! own.

use super::*;

mod display;
mod info;
mod skips;
mod sync;

/// What the player screen says about what plays.
#[derive(Debug, Clone, Default)]
pub(super) struct NowPlaying {
    pub(super) title: String,
    pub(super) subtitle: String,
    /// The app's About for it: the About button and panel.
    pub(super) about: Option<matte_ipc::app::PlayAbout>,
    /// Its chapters: the Chapters button and panel, the progress bar in
    /// pieces.
    pub(super) chapters: Vec<matte_ipc::app::Chapter>,
    /// Its trickplay pictures, in time order: shown while seeking.
    pub(super) trickplay: Vec<matte_ipc::app::TrickplayImage>,
    /// What playback passes over by itself, in time order (decision 0052).
    pub(super) skip: Vec<matte_ipc::app::SkipRange>,
}

/// The About panel's poster: 2:3, at its size on the stage.
const POSTER: (f32, f32) = (208.0, 312.0);

#[derive(Debug, Default)]
pub(super) struct PlayerView {
    pub(super) now: Option<NowPlaying>,
    /// The About panel's poster, once decoded (None meanwhile, or without one).
    pub(super) poster: Option<slint::Image>,
    /// Video frames are on screen (the player sent its frame ring).
    pub(super) video: bool,
    /// The player's latest report, for the information panel.
    pub(super) stats: Option<PlaybackStats>,
    /// What the display did for this video, in words.
    pub(super) display_note: String,
    /// The signal the TV gets for this video, for the information panel.
    pub(super) signal_note: String,
    pub(super) info: Option<MediaInfo>,
    pub(super) state: Option<PlaybackState>,
    pub(super) position_ms: u64,
    pub(super) controls_until: Option<Instant>,
    /// Back hid them: they stay away while paused too, until a key brings
    /// them up.
    pub(super) controls_hidden: bool,
    pub(super) connected: bool,
    /// Tracks in use (`Track::index`): audio, subtitles.
    pub(super) tracks: (Option<usize>, Option<usize>),
    /// The signal frames are made for (sent to the player with the size).
    pub(super) signal: DynamicRange,
    /// The display refused this title's frames on a plane: why.
    pub(super) plane_refused: String,
    /// The app that asked for it (its run) and the URL: told where
    /// playback stopped.
    pub(super) owner: Option<(u64, String)>,
    /// Seconds to stay in the playback mode once it ends, as the playback
    /// said for this title (None: not told yet).
    pub(super) linger_secs: Option<u32>,
    /// Why it stopped, when it failed: for the app that asked.
    pub(super) error: Option<String>,
    /// The id of the title asked for last (`PlayerCommand::Open::title`):
    /// the playback's events for any other are of a title already left.
    pub(super) title: u64,
    /// Seeking on the progress bar, and its pictures (decision 0030).
    pub(super) seeking: super::trickplay::ScrubView,
    /// Where playback was at the last position heard, for skip ranges
    /// (decision 0052): a range is passed over when playback goes from
    /// before it into it. None: nothing heard since the title opened or
    /// the viewer seeked.
    pub(super) skip_last: Option<u64>,
    /// Live TV that can be paused: the player's last word on it.
    pub(super) timeshift: Option<Timeshift>,
}

/// Live TV kept for pausing (`PlayerEvent::Timeshift`), in ms.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Timeshift {
    /// How far behind live it plays (0: live).
    pub(super) behind_ms: u64,
    /// How much is kept to move in.
    pub(super) window_ms: u64,
}

/// A codec's usual name.
pub(super) fn codec_name(c: &str) -> String {
    match c {
        "hevc" => "HEVC".into(),
        "h264" => "H.264".into(),
        "av1" => "AV1".into(),
        "vp9" => "VP9".into(),
        "vp8" => "VP8".into(),
        "mpeg2video" => "MPEG-2".into(),
        "mpeg4" => "MPEG-4".into(),
        "vc1" => "VC-1".into(),
        "wrapped_avframe" | "rawvideo" => tr!("Raw video"),
        "aac" => "AAC".into(),
        "ac3" => "AC-3".into(),
        "eac3" => "E-AC-3".into(),
        "truehd" | "mlp" => tr!("TrueHD"),
        "dts" => "DTS".into(),
        "flac" => tr!("FLAC"),
        "opus" => tr!("Opus"),
        "vorbis" => tr!("Vorbis"),
        "mp3" => "MP3".into(),
        c if c.starts_with("pcm_") => "PCM".into(),
        "hdmv_pgs_subtitle" => "PGS".into(),
        "dvd_subtitle" => "DVD".into(),
        "dvb_subtitle" => "DVB".into(),
        "subrip" | "srt" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "webvtt" => tr!("WebVTT"),
        "mov_text" => "MP4 text".into(),
        other => other.to_uppercase(),
    }
}

impl Shell {
    pub(super) fn show_controls(&mut self) {
        self.player.controls_until = Some(Instant::now() + Duration::from_secs(4));
        self.player.controls_hidden = false;
    }

    pub(super) fn hide_controls(&mut self) {
        self.player.controls_until = None;
        self.player.controls_hidden = true;
    }

    /// Everything that plays goes through here: one player, one screen.
    /// Whether it could start. Headers in `input` go to the server it is
    /// on (credentials): never logged nor shown.
    pub(super) fn start_playback_input(
        &mut self,
        input: PlayerInput,
        start_ms: u64,
        now: NowPlaying,
    ) -> bool {
        if !self.begin_title(input, start_ms, now) {
            return false;
        }
        self.revert_mode_at = None;
        // Zapping: the player is up already, its buttons and panels close.
        if self.nav.screen == Screen::Player {
            self.nav.player_button = None;
            self.nav.close_player_panel();
        } else {
            self.nav.open_player();
        }
        self.show_controls();
        true
    }

    /// Have the player open `input`, whatever screen is up.
    pub(super) fn begin_title(
        &mut self,
        input: PlayerInput,
        start_ms: u64,
        now: NowPlaying,
    ) -> bool {
        if !self.player.connected && !self.try_player() {
            self.toast(tr!("The player service isn't running"), 2);
            return false;
        }
        // Full screen now: the preview gives up the player.
        self.preview_yield();
        // One player: an app's sound stops for this.
        self.audio_stop(Some(tr!("Something else is playing")));
        self.stream_stop(Some(tr!("Something else is playing")), false);
        self.load_poster(now.about.as_ref().and_then(|a| a.poster.clone()));
        self.player.now = Some(now);
        self.player.stats = None;
        self.player.display_note = String::new();
        self.player.signal_note = String::new();
        self.player.info = None;
        self.player.tracks = (None, None);
        self.player.state = Some(PlaybackState::Opening);
        self.player.position_ms = 0;
        self.player.skip_last = None;
        self.player.signal = DynamicRange::Sdr;
        self.player.plane_refused = String::new();
        self.player.linger_secs = None;
        self.player.seeking.reset();
        self.player.timeshift = None;
        self.music_no_preload();
        // Never 0: events without an id aren't this title's.
        self.player.title = self.player.title.wrapping_add(1).max(1);
        // Frames are made at the screen's size, SDR until an HDR video opens.
        self.send_output();
        self.services.player(PlayerCommand::Open {
            input,
            start_ms,
            title: self.player.title,
            muted: false,
        });
        true
    }

    /// The window's scale changed: the poster shown is made again for it.
    pub(super) fn reload_poster(&mut self) {
        if self.player.poster.is_none() {
            return;
        }
        let path = self
            .player
            .now
            .as_ref()
            .and_then(|n| n.about.as_ref())
            .and_then(|a| a.poster.clone());
        self.load_poster(path);
    }

    /// Decode the About panel's poster on a thread; it shows once ready.
    fn load_poster(&mut self, path: Option<String>) {
        self.player.poster = None;
        let Some(path) = path else { return };
        let scale = self.picture_scale();
        std::thread::Builder::new()
            .name("poster".into())
            .spawn(move || {
                let Some(img) = fill_picture(&path, POSTER, scale) else {
                    return;
                };
                on_ui(move |s| {
                    // Still the title it was for.
                    if s.player
                        .now
                        .as_ref()
                        .and_then(|n| n.about.as_ref())
                        .and_then(|a| a.poster.as_deref())
                        == Some(path.as_str())
                    {
                        s.player.poster = Some(slint::Image::from_rgb8(img));
                        s.sync();
                    }
                });
            })
            .ok();
    }

    /// The About panel's poster is in (headless renders wait for it).
    pub fn poster_ready(&self) -> bool {
        self.player.poster.is_some()
    }

    /// Go to `to_ms` in what plays (not past its end). Live TV that is
    /// kept: `to_ms` in what is kept (its end: live).
    pub(super) fn seek_to(&mut self, to_ms: u64) {
        // Nothing to seek in until the title has opened.
        self.player.seeking.scrub = None;
        if let Some((_, len)) = self.live_span() {
            let behind_ms = len.saturating_sub(to_ms);
            if let Some(t) = self.player.timeshift.as_mut() {
                t.behind_ms = behind_ms;
            }
            self.services.player(PlayerCommand::SeekLive { behind_ms });
            self.live_programmes_at_playhead();
            self.show_controls();
            return;
        }
        if let Some(info) = &self.player.info {
            // A length of 0 is unknown (a stream): no end to stop at.
            let to = if info.duration_ms > 0 {
                to_ms.min(info.duration_ms)
            } else {
                to_ms
            };
            self.player.position_ms = to;
            // Seeking into a skip range plays it.
            self.player.skip_last = Some(to);
            self.services
                .player(PlayerCommand::Seek { position_ms: to });
        }
        self.show_controls();
    }

    /// Tell the player the screen its frames are for: size, signal, and
    /// whether GPU frames can go on a display plane as they are.
    pub(super) fn send_output(&self) {
        if let Some(caps) = self.display_caps() {
            self.services.player(PlayerCommand::DisplayCaps { caps });
        }
        if let Some(d) = self.display() {
            // The GPU composes video only while the TV gets SDR (decision
            // 0044): in HDR the CPU converts the UI into the signal. HDR
            // video for the SDR screen goes to it only if it tone-maps
            // (not with OpenGL ES 2: the CPU does, decision 0053).
            let gpu = d.gpu_compose && self.player.signal == DynamicRange::Sdr;
            self.services.player(PlayerCommand::Output {
                width: d.mode.width,
                height: d.mode.height,
                signal: self.player.signal,
                planes: d.video_planes || gpu,
                gpu_compose: gpu && d.gpu_tone_map,
            });
        }
    }

    /// What the display can do, for the playback to decide what it should do
    /// for a video (`PlayerEvent::DisplayPlan`).
    fn display_caps(&self) -> Option<DisplayCaps> {
        let d = self.display()?;
        Some(DisplayCaps {
            offered: d.offered.iter().copied().map(wire).collect(),
            current: wire(d.mode),
            native: d.native,
            vrr: d.vrr(),
            tv_vrr: d.tv_vrr.is_some(),
            gpu_vrr: d.vrr_capable,
            hdr_pq: d.hdr_pq,
            hdr_hlg: d.hdr_hlg,
            hdr_unavailable: self.hdr_unavailable(),
            render_node: d
                .render_node
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            card_node: d
                .card_node
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            plane_formats: d.plane_formats.clone(),
        })
    }

    /// The display refused a frame on its video plane (the host stopped
    /// offering planes for this title): the player converts frames again.
    pub fn video_planes_refused(&mut self, why: String) {
        log::warn!(
            "video: the display refused the video plane: {why}; frames converted by the CPU"
        );
        self.player.plane_refused = why;
        self.send_output();
    }

    /// The player connection is lazy; treat "never tried" as available.
    pub(super) fn try_player(&self) -> bool {
        matte_ipc::socket_path("player").exists()
    }

    pub(super) fn stop_playback(&mut self) {
        // The app that asked hears where it stopped (before what is known
        // of the title is dropped).
        let finished = self.player.state == Some(PlaybackState::Ended);
        if !finished && self.sleep_timer == Some(SleepTimer::WhenEnds) {
            // Stopped before its end: there is no "this" to wait for.
            log::info!("sleep timer: playback stopped, off");
            self.sleep_timer = None;
        }
        let error = self.player.error.take();
        self.playback_ended(finished, error.clone());
        self.music_over(error);
        self.services.player(PlayerCommand::Stop);
        self.host.video(None);
        self.player.video = false;
        self.player.seeking.reset();
        self.player.state = None;
        self.player.info = None;
        self.player.timeshift = None;
        self.live_stopped();
        self.nav.leave_player();
        self.display_left();
    }

    pub(super) fn player_event(&mut self, ev: PlayerEvent) {
        if self.preview_event(&ev) {
            return;
        }
        if self.stream_player_event(&ev) {
            return;
        }
        if self.audio_player_event(&ev) {
            return;
        }
        match ev {
            PlayerEvent::Video { path, .. } => {
                if self.nav.screen == Screen::Player && !self.music_on() {
                    self.host.video(Some(&path));
                    self.player.video = true;
                }
            }
            PlayerEvent::Notice { message } => self.toast(message, 1),
            // The subtitle tracks on offer changed while it plays.
            PlayerEvent::Subtitles { tracks } => {
                if let Some(info) = self.player.info.as_mut() {
                    info.subtitle_tracks = tracks;
                }
            }
            PlayerEvent::Stats { stats } => self.player.stats = Some(stats),
            PlayerEvent::Opened { info, title } => self.player_opened(info, title),
            PlayerEvent::Next { info, title } => self.music_followed(info, title),
            // What the display should do for it, decided by the playback:
            // done here, which owns the display.
            PlayerEvent::DisplayPlan { plan, title } => {
                let info = self.player.info.clone();
                let Some(info) = info.filter(|_| title == self.player.title && self.title_wanted())
                else {
                    return;
                };
                self.apply_display_plan(plan, &info);
                // Start only after the mode switch: TVs blank while they resync.
                self.services.player(PlayerCommand::Play);
            }
            // The app that asked hears where it is (of its title only: one
            // left a moment ago may still be telling).
            PlayerEvent::Progress {
                position_ms,
                duration_ms,
                paused,
                title,
            } => {
                if title == self.player.title {
                    self.playback_progress(position_ms, duration_ms, paused);
                    self.music_progress(position_ms, duration_ms, paused);
                }
            }
            PlayerEvent::State { state } => self.player_state(state),
            PlayerEvent::Position { position_ms } => {
                self.player.position_ms = position_ms;
                self.pass_skips();
            }
            PlayerEvent::Frame => {}
            PlayerEvent::Tracks { audio, subtitle } => self.player.tracks = (audio, subtitle),
            PlayerEvent::Timeshift {
                behind_ms,
                window_ms,
            } => {
                if self.live.session.is_some() && self.player.info.is_some() {
                    self.player.timeshift = Some(Timeshift {
                        behind_ms,
                        window_ms,
                    });
                    self.live_programmes_at_playhead();
                }
            }
            // Live TV: the channel says it can't play, the viewer zaps on.
            PlayerEvent::Error { message, plain, .. } if self.live.session.is_some() => {
                self.live_player_failed(message, plain);
            }
            PlayerEvent::LookedUp { id, tags, cover } => self.music_looked_up(id, tags, cover),
            PlayerEvent::Probed {
                id,
                tags,
                duration_ms,
            } => self.music_probed(id, tags, duration_ms),
            // Asked for apps on connections of their own (decision 0067).
            PlayerEvent::Decoders { .. } => {}
            PlayerEvent::Error { message, .. } if self.music_on() => {
                log::warn!("music: can't play: {message}");
                self.music_failed(matte_settings::reason_or(
                    message,
                    tr!("Couldn't play this piece."),
                ))
            }
            PlayerEvent::Error { message, plain, .. } => self.player_failed(message, plain),
        }
    }

    /// The title asked for opened.
    fn player_opened(&mut self, info: MediaInfo, title: u64) {
        // Only for the title being opened: one the user already
        // left (Back or Home while it opened, or another title
        // since) must not switch the TV's refresh rate or HDR under
        // the menus, nor play.
        if title != self.player.title || self.player.info.is_some() || !self.title_wanted()
        {
            log::info!("player: {} opened after it was left; ignored", info.uri);
            self.stream_opened_late(title);
            return;
        }
        if !self.music_opened(&info) {
            return;
        }
        self.player.info = Some(info);
        self.music_preload();
        // Live: the banner again as the picture comes (tuning took
        // the time it shows for).
        if self.live.session.is_some() {
            self.show_controls();
        }
    }

    /// Playing, paused, ended...: the screen and the sleep timer follow.
    fn player_state(&mut self, state: PlaybackState) {
        if state == PlaybackState::Ended
            && self.live_player_failed(tr!("The channel stopped broadcasting"), None)
        {
            return;
        }
        if self.music_on() {
            match state {
                // Of the piece before, while the next one opens: the
                // viewer skipped as it ended.
                PlaybackState::Ended if self.player.info.is_none() => {}
                PlaybackState::Ended => self.music_ended(),
                s => self.player.state = Some(s),
            }
            return;
        }
        self.player.state = Some(state);
        if state == PlaybackState::Ended && self.nav.screen == Screen::Player {
            self.stop_playback();
        }
        if state == PlaybackState::Ended {
            // "When this ends" (decision 0049).
            self.sleep_timer_title_ended();
        }
    }

    /// The title can't play: the viewer is told, and the player closes.
    fn player_failed(&mut self, message: String, plain: Option<String>) {
        log::warn!("player: {message}");
        // The player's words for the viewer, when it has some
        // (decision 0062: what they can act on shows as it is).
        self.toast(
            plain.unwrap_or_else(|| {
                matte_settings::reason_or(&message, tr!("Couldn't play this video."))
            }),
            2,
        );
        if self.nav.screen == Screen::Player {
            self.player.error = Some(message);
            self.stop_playback();
        }
    }

    /// Show the player screen for a title that isn't playing (headless
    /// renders): paused, its controls up.
    #[allow(clippy::too_many_arguments)]
    pub fn show_player_demo(
        &mut self,
        title: &str,
        subtitle: &str,
        about: Option<matte_ipc::app::PlayAbout>,
        chapters: Vec<matte_ipc::app::Chapter>,
        trickplay: Vec<matte_ipc::app::TrickplayImage>,
        info: MediaInfo,
        stats: PlaybackStats,
        display_note: &str,
    ) {
        self.load_poster(about.as_ref().and_then(|a| a.poster.clone()));
        self.player.now = Some(NowPlaying {
            title: title.into(),
            subtitle: subtitle.into(),
            about,
            chapters,
            trickplay: super::trickplay::sorted(trickplay),
            skip: Vec::new(),
        });
        self.player.seeking.reset();
        self.player.state = Some(PlaybackState::Paused);
        self.player.position_ms = stats.position_ms;
        self.player.info = Some(info);
        self.player.display_note = display_note.into();
        self.player.stats = Some(stats);
        self.nav.open_player();
        self.sync();
    }

    /// Sound without a picture plays: the queue's music, or an app's own.
    pub(super) fn listening(&self) -> bool {
        (self.music_on() && self.player.state == Some(PlaybackState::Playing))
            || self.app_audio.as_ref().is_some_and(|a| !a.paused)
            || self.app_stream.as_ref().is_some_and(|s| s.sound_only())
    }

    /// Something plays, or live TV is paused (what is kept would go with
    /// the screen saver's wait): the screen saver waits.
    pub(super) fn watching(&self) -> bool {
        // Music needs no screen.
        if self.music_on() {
            return false;
        }
        match self.player.state {
            Some(PlaybackState::Playing) => true,
            Some(PlaybackState::Paused) => self.live_span().is_some(),
            _ => false,
        }
    }
}
