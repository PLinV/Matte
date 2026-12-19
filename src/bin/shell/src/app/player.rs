use super::*;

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

/// How far into a skip range playback may be heard first and still pass
/// over it: a little over one position report (4 a second) and a stall.
const SKIP_REACH_MS: u64 = 3000;
/// A skip range ending sooner than this after the playhead is played out.
const SKIP_MIN_LEFT_MS: u64 = 1000;

/// The skip range playback went into between `last` and `at`, the
/// positions it was heard at (decision 0052). Gone into by playing, not by
/// a jump; never one about to end anyway.
fn skip_reached(
    ranges: &[matte_ipc::app::SkipRange],
    last: Option<u64>,
    at: u64,
) -> Option<&matte_ipc::app::SkipRange> {
    ranges.iter().find(|r| {
        let entered = match last {
            Some(l) => l < r.start_ms && at >= r.start_ms,
            // The title opened in it, at its very start (one that starts
            // at 0).
            None => at >= r.start_ms,
        };
        entered && at - r.start_ms < SKIP_REACH_MS && at + SKIP_MIN_LEFT_MS < r.end_ms
    })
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

/// One line of the player's information panel.
#[derive(Debug, Clone, PartialEq)]
pub struct InfoLine {
    pub header: &'static str,
    pub label: &'static str,
    pub value: String,
    /// Something isn't as good as it could be (late frames, HDR shown as SDR...).
    pub warn: bool,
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
        "wrapped_avframe" | "rawvideo" => "Raw video".into(),
        "aac" => "AAC".into(),
        "ac3" => "AC-3".into(),
        "eac3" => "E-AC-3".into(),
        "truehd" | "mlp" => "TrueHD".into(),
        "dts" => "DTS".into(),
        "flac" => "FLAC".into(),
        "opus" => "Opus".into(),
        "vorbis" => "Vorbis".into(),
        "mp3" => "MP3".into(),
        c if c.starts_with("pcm_") => "PCM".into(),
        "hdmv_pgs_subtitle" => "PGS".into(),
        "dvd_subtitle" => "DVD".into(),
        "dvb_subtitle" => "DVB".into(),
        "subrip" | "srt" => "SRT".into(),
        "ass" | "ssa" => "ASS".into(),
        "webvtt" => "WebVTT".into(),
        "mov_text" => "MP4 text".into(),
        other => other.to_uppercase(),
    }
}

/// The passthrough format name audiod uses for a codec, if it has one.
pub(super) fn passthrough_format(codec: &str, profile: &str) -> Option<&'static str> {
    match codec {
        "ac3" => Some("ac3"),
        "eac3" => Some("eac3"),
        "truehd" | "mlp" => Some("truehd"),
        "dts" if profile.contains("MA") || profile.contains("HRA") => Some("dtshd-ma"),
        "dts" => Some("dts"),
        _ => None,
    }
}

pub(super) fn kbps_text(k: u32) -> String {
    if k >= 1000 {
        format!("{:.1} Mb/s", k as f64 / 1000.0)
    } else {
        format!("{k} kb/s")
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
            self.toast("The player service isn't running", 2);
            return false;
        }
        // Full screen now: the preview gives up the player.
        self.preview_yield();
        // One player: an app's sound stops for this.
        self.audio_stop(Some("Something else is playing".into()));
        self.stream_stop(Some("Something else is playing".into()), false);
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

    /// Pass over the skip range playback just went into, if any (decision
    /// 0052): on to its end, and the viewer told. Called with every
    /// position the playback reports (4 a second).
    pub(super) fn pass_skips(&mut self) {
        let at = self.player.position_ms;
        let last = self.player.skip_last.replace(at);
        if self.live.session.is_some()
            || self.player.seeking.scrub.is_some()
            || self.player.state != Some(PlaybackState::Playing)
        {
            return;
        }
        let Some(now) = &self.player.now else { return };
        let reached = skip_reached(&now.skip, last, at);
        let Some(r) = reached.cloned() else { return };
        let duration = self.player.info.as_ref().map_or(0, |i| i.duration_ms);
        let to = if duration > 0 {
            r.end_ms.min(duration)
        } else {
            r.end_ms
        };
        log::info!("player: passing over {}..{} ms", r.start_ms, to);
        self.player.position_ms = to;
        self.player.skip_last = Some(to);
        self.services
            .player(PlayerCommand::Seek { position_ms: to });
        let label = if r.label.is_empty() {
            "Skipped".to_string()
        } else {
            r.label
        };
        self.flash(label, 1);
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
        if self.hdr_on {
            // Menus are SDR: the TV goes back at once.
            if let Err(e) = self.host.set_hdr(None) {
                log::warn!("display: can't go back to SDR: {e}");
            }
            self.hdr_on = false;
        }
        if self.vrr_on {
            // No blackout to avoid: back to the fixed refresh rate at once.
            if let Err(e) = self.set_vrr(false) {
                log::warn!("display: can't turn VRR off: {e}");
            }
            self.vrr_on = false;
        }
        if self.mode_switched {
            // Stay in the playback mode for a moment: the next episode may start.
            let linger = self.player.linger_secs.unwrap_or(8);
            self.revert_mode_at = Some(Instant::now() + Duration::from_secs(linger as u64));
        }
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
            PlayerEvent::Opened { info, title } => {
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
            PlayerEvent::Next { info, title } => self.music_followed(info, title),
            // What the display should do for it, decided by the playback:
            // done here, which owns the display.
            PlayerEvent::DisplayPlan { plan, title } => {
                if title != self.player.title || self.player.info.is_none() || !self.title_wanted()
                {
                    return;
                }
                self.apply_display_plan(plan);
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
                    // A recording still growing: its length with it.
                    if let Some(i) = self.player.info.as_mut().filter(|i| i.duration_ms > 0) {
                        i.duration_ms = i.duration_ms.max(duration_ms);
                    }
                    self.playback_progress(position_ms, duration_ms, paused);
                    self.music_progress(position_ms, duration_ms, paused);
                }
            }
            PlayerEvent::State { state } => {
                if state == PlaybackState::Ended
                    && self.live_player_failed("The channel stopped broadcasting".into(), None)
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
            PlayerEvent::Error { message, plain } if self.live.session.is_some() => {
                self.live_player_failed(message, plain);
            }
            PlayerEvent::LookedUp { id, tags, cover } => self.music_looked_up(id, tags, cover),
            PlayerEvent::Probed {
                id,
                tags,
                duration_ms,
            } => self.music_probed(id, tags, duration_ms),
            PlayerEvent::Error { message, .. } if self.music_on() => {
                log::warn!("music: can't play: {message}");
                self.music_failed(matte_settings::reason_or(
                    message,
                    "Couldn't play this piece.",
                ))
            }
            PlayerEvent::Error { message, plain } => {
                log::warn!("player: {message}");
                // The player's words for the viewer, when it has some
                // (decision 0062: what they can act on shows as it is).
                self.toast(
                    plain.unwrap_or_else(|| {
                        matte_settings::reason_or(&message, "Couldn't play this video.")
                    }),
                    2,
                );
                if self.nav.screen == Screen::Player {
                    self.player.error = Some(message);
                    self.stop_playback();
                }
            }
        }
    }

    /// Do what the playback decided the display should do for this video
    /// (decision 0004 for the rate, 0013 for HDR; the decision itself is
    /// `matte-playback`'s): the notes say what happened. The rate and the
    /// signal change together, so the TV resyncs once; frames are made for
    /// the signal it gets.
    fn apply_display_plan(&mut self, plan: DisplayPlan) {
        use matte_display::hdr::{Eotf, Mastering};
        self.player.linger_secs = Some(plan.linger_secs);
        let Some(info) = self.player.info.clone() else {
            return;
        };
        self.player.display_note = plan.rate_note;
        self.player.signal_note = plan.signal_note;
        if info.width > 0 {
            if let Some(v) = plan.vrr {
                self.start_vrr(&info, v);
            }
            let hdr = plan.hdr.map(|h| {
                let eotf = if h.signal == DynamicRange::Hlg {
                    Eotf::Hlg
                } else {
                    Eotf::Pq
                };
                let m = h.mastering;
                let mastering = Mastering {
                    primaries: m.primaries,
                    white: m.white,
                    max_nits: m.max_nits,
                    min_nits: m.min_nits,
                    max_cll: m.max_cll,
                    max_fall: m.max_fall,
                };
                (eotf, mastering, h.name)
            });
            let mode = plan
                .mode
                .map(|m| matte_display::Mode::new(m.width, m.height, m.refresh));
            self.display_changed();
            let (m, h) = self
                .host
                .switch_output(mode, hdr.as_ref().map(|(e, m, _)| (*e, *m)));
            if let Some(mode) = mode {
                self.mode_switched(&info, mode, m);
            }
            self.player.signal =
                self.hdr_switched(&info, hdr.as_ref().map(|(_, _, name)| name.as_str()), h);
            self.send_output();
        }
    }

    /// Seamless matching: VRR on, the mode stays.
    fn start_vrr(&mut self, info: &MediaInfo, v: VrrPlan) {
        let mode = self.display().map(|d| d.mode.label()).unwrap_or_default();
        match self.set_vrr(true) {
            Ok(()) => {
                log::info!(
                    "display: seamless: {:.3} fps content at {:.3} Hz with VRR (each frame x{}), mode stays {mode}",
                    info.frame_rate(),
                    v.refresh,
                    v.repeat
                );
                self.vrr_on = true;
                self.player.display_note =
                    format!("VRR · {:.3} Hz · each frame ×{}", v.refresh, v.repeat);
            }
            Err(e) => {
                log::warn!("display: VRR failed, staying at {mode}: {e}");
                self.player.display_note = format!("VRR failed{}", matte_settings::why(&e));
            }
        }
    }

    /// How switching to the HDR signal `name` went (None: none was asked
    /// for): the signal frames are made for.
    fn hdr_switched(
        &mut self,
        info: &MediaInfo,
        name: Option<&str>,
        r: Result<(), String>,
    ) -> DynamicRange {
        let Some(name) = name else {
            return DynamicRange::Sdr;
        };
        match r {
            Ok(()) => {
                self.hdr_on = true;
                self.player.signal_note = format!("{name} · 10-bit BT.2020 RGB, as the video is");
                info.dynamic_range
            }
            Err(e) => {
                log::warn!("display: can't switch the TV to {name}: {e}");
                let tone = self.store.get().tone_mapping.label();
                log::info!("display: HDR video shown in SDR (switching to {name} failed), tone-mapped: {tone}");
                self.player.signal_note = format!(
                    "SDR · 8-bit RGB · HDR video tone-mapped: switching to {name} failed{}",
                    matte_settings::why(&e)
                );
                DynamicRange::Sdr
            }
        }
    }

    /// How switching to `mode` for this video went.
    fn mode_switched(
        &mut self,
        info: &MediaInfo,
        mode: matte_display::Mode,
        r: Result<(), String>,
    ) {
        let fps = info.frame_rate();
        match r {
            Ok(()) => {
                log::info!("display: {fps:.3} fps content -> {}", mode.label());
                self.mode_switched = true;
                self.player.display_note = format!("Switched to {}", mode.rate_label());
            }
            Err(e) => {
                log::warn!("display: mode switch failed: {e}");
                self.player.display_note = format!(
                    "Switch to {} failed{}",
                    mode.rate_label(),
                    matte_settings::why(&e)
                );
            }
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

    /// The information panel's lines: values only.
    pub(super) fn player_info_lines(&self) -> Vec<InfoLine> {
        let mut out = Vec::new();
        let mut line = |header: &'static str, label: &'static str, value: String, warn: bool| {
            out.push(InfoLine {
                header,
                label,
                value,
                warn,
            });
        };
        let p = &self.player;
        let Some(st) = &p.stats else {
            line("PLAYBACK", "Status", "Waiting for the player".into(), false);
            return out;
        };
        let disp = self.display();
        let music = self.music_look();
        let many = p.info.as_ref().is_some_and(|i| i.audio_tracks.len() > 1);

        match &st.video {
            Some(v) => {
                let codec = if v.profile.is_empty() {
                    codec_name(&v.codec)
                } else {
                    format!("{} · {}", codec_name(&v.codec), v.profile)
                };
                line("VIDEO", "Codec", codec, false);
                line(
                    "VIDEO",
                    "Picture",
                    format!("{} × {} · {:.3} fps", v.width, v.height, v.frame_rate)
                        .replace(".000 fps", " fps"),
                    false,
                );
                let transfer = match v.transfer.as_str() {
                    "smpte2084" => "PQ",
                    "arib-std-b67" => "HLG",
                    "" => "",
                    t => t,
                };
                let mut fmt = vec![format!("{}-bit", v.bit_depth), v.pixel_format.clone()];
                if !v.primaries.is_empty() {
                    fmt.push(v.primaries.to_uppercase().replace("BT", "BT."));
                }
                if !transfer.is_empty() {
                    fmt.push(transfer.into());
                }
                if !v.range.is_empty() {
                    fmt.push(v.range.clone());
                }
                line("VIDEO", "Format", fmt.join(" · "), false);
                if let Some(k) = v.bitrate_kbps.or(st.bitrate_kbps) {
                    line("VIDEO", "Bitrate", kbps_text(k), false);
                }
                let decoder = if v.gpu {
                    let mut d = vec!["VA-API".to_string()];
                    if !v.gpu_driver.is_empty() {
                        d.push(v.gpu_driver.trim_end_matches(" ()").to_string());
                    }
                    if !v.kernel_driver.is_empty() {
                        d.push(v.kernel_driver.clone());
                    }
                    d.join(" · ")
                } else {
                    match v.threads.max(1) {
                        1 => "Software · 1 thread".to_string(),
                        n => format!("Software · {n} threads"),
                    }
                };
                line("VIDEO", "Decoder", decoder, false);
                if v.plane {
                    line(
                        "VIDEO",
                        "Conversion",
                        format!(
                            "{} on a display plane, to {} × {} by the display (no copy)",
                            v.frame_format, v.output_width, v.output_height
                        ),
                        false,
                    );
                } else {
                    let to = if self.hdr_on { "XRGB2101010" } else { "BGRX" };
                    let why = if !self.player.plane_refused.is_empty() {
                        format!(
                            " · the display refused its plane: {}",
                            self.player.plane_refused
                        )
                    } else if !v.plane_note.is_empty() {
                        format!(" · {}", v.plane_note)
                    } else {
                        String::new()
                    };
                    line(
                        "VIDEO",
                        "Conversion",
                        format!(
                            "{} → {to} {} × {} (CPU{why})",
                            v.frame_format, v.output_width, v.output_height
                        ),
                        false,
                    );
                }
                if !v.tone_mapping.is_empty() {
                    line(
                        "VIDEO",
                        "HDR",
                        format!("Tone-mapped to SDR · {}", v.tone_mapping),
                        false,
                    );
                }
                match self.host.video_totals() {
                    Some(t) => {
                        line(
                            "VIDEO",
                            "Frames",
                            match v.frames_skipped {
                                0 => format!(
                                    "{} shown · {} dropped · {} queued",
                                    t.shown, t.dropped, v.frames_queued
                                ),
                                s => format!(
                                    "{} shown · {} dropped · {s} skipped (late) · {} queued",
                                    t.shown, t.dropped, v.frames_queued
                                ),
                            },
                            t.dropped + v.frames_skipped > t.shown / 100,
                        );
                        let avg = t.late_us_sum.checked_div(t.shown).unwrap_or(0) / 1000;
                        line("VIDEO", "Lateness", format!("{avg} ms average"), avg > 20);
                    }
                    None => line(
                        "VIDEO",
                        "Frames",
                        format!("{} decoded", v.frames_decoded),
                        false,
                    ),
                }
            }
            None if music => {}
            None => line("VIDEO", "Video", "None".into(), false),
        }

        if music {
            // Music has nothing to do with the display.
        } else if let Some(d) = &disp {
            let tv = d.tv_name.clone().unwrap_or_else(|| "Unknown".into());
            line(
                "DISPLAY",
                "Output",
                format!("{} · {tv}", d.connector),
                false,
            );
            line("DISPLAY", "Mode", d.mode.label(), false);
            if !p.display_note.is_empty() {
                line("DISPLAY", "Rate match", p.display_note.clone(), false);
            }
            let vrr = match (self.vrr_on, d.tv_vrr, d.vrr_capable) {
                (true, Some((lo, hi)), _) => format!("On · {lo:.0}–{hi:.0} Hz"),
                (true, None, _) => "On".into(),
                (false, Some((lo, hi)), true) => format!("Off · {lo:.0}–{hi:.0} Hz available"),
                (false, Some(_), false) => "Off · not supported by the GPU driver".into(),
                (false, None, _) => "Off · not supported by the TV".into(),
            };
            line("DISPLAY", "VRR", vrr, false);
            let signal = if p.signal_note.is_empty() {
                "SDR · 8-bit RGB".to_string()
            } else {
                p.signal_note.clone()
            };
            line("DISPLAY", "Signal", signal, false);
            let tv_hdr = match (d.hdr_pq, d.hdr_hlg) {
                (true, true) => "HDR10 · HLG",
                (true, false) => "HDR10",
                (false, true) => "HLG",
                _ => "None",
            };
            line("DISPLAY", "TV HDR", tv_hdr.into(), false);
        } else {
            line("DISPLAY", "Output", "None".into(), false);
        }

        match &st.audio {
            Some(a) => {
                let mut t = vec![codec_name(&a.codec)];
                if !a.profile.is_empty() && !codec_name(&a.codec).contains(&a.profile) {
                    t.push(a.profile.clone());
                }
                t.push(if a.layout.is_empty() {
                    format!("{} ch", a.channels)
                } else {
                    a.layout.clone()
                });
                t.push(matte_settings::labels::rate(a.sample_rate));
                if let Some(k) = a.bitrate_kbps {
                    t.push(kbps_text(k));
                }
                if let Some(which) = self.audio_track_summary().filter(|_| !music || many) {
                    line("AUDIO", "Language", which, false);
                }
                if let Some(i) = p.info.as_ref().filter(|i| i.sample_bits > 0) {
                    t.push(format!("{}-bit", i.sample_bits));
                }
                line("AUDIO", "Track", t.join(" · "), false);
                let out = self.audio.as_ref().and_then(|s| {
                    s.outputs
                        .iter()
                        .find(|o| o.pcm.is_some() && o.pcm == a.device)
                });
                match (&a.device, out) {
                    (Some(dev), Some(o)) => {
                        let name = self.store.get().audio_name(&o.id, &o.name);
                        line(
                            "AUDIO",
                            "Device",
                            format!(
                                "{name} · {} · {dev}",
                                matte_settings::labels::output_kind(o.kind)
                            ),
                            false,
                        )
                    }
                    (Some(dev), None) => line("AUDIO", "Device", dev.clone(), false),
                    (None, _) => line("AUDIO", "Device", "None".into(), true),
                }
                let passing = a.output_format.starts_with("IEC 61937");
                if passing {
                    line(
                        "AUDIO",
                        "Decoding",
                        format!(
                            "None: sent as is, {} · {} ch · {}",
                            a.output_format,
                            a.output_channels,
                            matte_settings::labels::rate(a.output_rate)
                        ),
                        false,
                    );
                } else {
                    let mut dec = format!(
                        "Software → PCM {} · {} ch · {}",
                        a.output_format,
                        a.output_channels,
                        matte_settings::labels::rate(a.output_rate)
                    );
                    if a.output_channels < a.channels {
                        dec.push_str(&format!(" · downmix from {} ch", a.channels));
                    }
                    line("AUDIO", "Decoding", dec, false);
                }
                let pass = match (passthrough_format(&a.codec, &a.profile), out) {
                    (None, _) => "n/a",
                    _ if passing => "Yes: the device decodes it",
                    (Some(_), None) => "No",
                    (Some(f), Some(o)) if o.passthrough.iter().any(|x| x == f) => "Starting",
                    (Some(f), Some(o)) if o.supported_passthrough.iter().any(|x| x == f) => {
                        "Off in device settings"
                    }
                    (Some(_), Some(_)) => "Not supported by the device",
                };
                if !music || pass != "n/a" {
                    line("AUDIO", "Passthrough", pass.into(), false);
                }
                if a.device.is_some() {
                    line(
                        "AUDIO",
                        "Buffer",
                        format!("{} ms", a.device_delay_ms),
                        false,
                    );
                    if !music {
                        line("AUDIO", "Lip-sync", format!("{} ms", a.lipsync_ms), false);
                    }
                }
            }
            None => line("AUDIO", "Track", "None".into(), false),
        }

        line(
            "PLAYBACK",
            "Clock",
            if st.clock == "sound" {
                "Audio"
            } else {
                "System"
            }
            .into(),
            false,
        );
        let source = p
            .info
            .as_ref()
            .map(|i| i.uri.trim_start_matches("file://").to_string())
            .unwrap_or_default();
        if !source.is_empty() {
            line("PLAYBACK", "Source", source, false);
        }
        let mut c = st.container.clone();
        if let Some(k) = st.bitrate_kbps {
            c.push_str(&format!(" · {}", kbps_text(k)));
        }
        line("PLAYBACK", "Container", c, false);
        if let Some(subs) = self.subtitle_summary() {
            line("PLAYBACK", "Subtitles", subs, false);
        }
        out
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

    /// The player controls are up: paused (unless Back hid them), just
    /// touched, or focus on its buttons (and their panels).
    pub(super) fn player_controls_shown(&self) -> bool {
        let p = &self.player;
        self.nav.player_button.is_some()
            || self.music_look()
            || self.nav.live_guide.is_some()
            || self.live_error().is_some()
            || p.seeking.scrub.is_some()
            || (p.state != Some(PlaybackState::Playing) && !p.controls_hidden)
            || p.controls_until.is_some_and(|t| Instant::now() < t)
    }

    pub(super) fn sync_player_controls(&self, ui: &AppWindow) {
        let shown = self.player_controls_shown();
        ui.set_player_controls(shown);
        self.sync_player_time(ui, shown);
    }

    /// How far the music is, on its card in Quick settings: only while the
    /// panel is open.
    pub(super) fn sync_quick_music_progress(&self, ui: &AppWindow) {
        if !self.nav.quick_open || !self.music_on() {
            return;
        }
        let p = &self.player;
        let dur = p.info.as_ref().map(|i| i.duration_ms).unwrap_or(0);
        let at = if dur == 0 {
            0.0
        } else {
            p.position_ms as f32 / dur as f32
        };
        ui.set_quick_music_progress(at.clamp(0.0, 1.0));
        let on = if dur > 0 { p.position_ms.min(dur) } else { p.position_ms };
        ui.set_quick_music_elapsed(data::fmt_duration(on).into());
        ui.set_quick_music_duration(if dur > 0 {
            data::fmt_duration(dur).into()
        } else {
            "".into()
        });
    }

    /// The time and progress bar, only while the controls show them
    /// (hidden, they'd be redrawn for nothing; they're set again when the
    /// controls come up).
    pub(super) fn sync_player_time(&self, ui: &AppWindow, shown: bool) {
        let p = &self.player;
        let Some(_) = &p.now else { return };
        if !shown || self.nav.screen != Screen::Player {
            return;
        }
        if self.live.session.is_some() {
            return self.sync_live_time(ui);
        }
        let known = p.info.as_ref().map(|i| i.duration_ms).unwrap_or(0);
        let dur = known.max(1);
        // Seeking: the time where the viewer takes it, its picture, and
        // the fill where it plays.
        let scrub = p.seeking.scrub.map(|s| s.to_ms);
        let at = scrub.unwrap_or(p.position_ms);
        ui.set_player_scrubbing(scrub.is_some());
        ui.set_player_head((at as f32 / dur as f32).clamp(0.0, 1.0));
        let trick = scrub.and(p.seeking.shown.as_ref()).map(|s| s.1.clone());
        ui.set_player_has_trick(trick.is_some());
        if let Some(t) = trick {
            ui.set_player_trick(t);
        }
        let left = dur.saturating_sub(at);
        ui.set_player_elapsed(data::fmt_duration(at).into());
        ui.set_player_remaining(if known > 0 {
            format!("-{}", data::fmt_duration(left)).into()
        } else {
            "".into()
        });
        ui.set_player_progress((p.position_ms as f32 / dur as f32).clamp(0.0, 1.0));
        // When it ends, played from here at its pace (a stream never ends).
        let ends = if known > 0 {
            let tm = local_time(unix_now() + (left / 1000) as i64);
            format!("Ends at {:02}:{:02}", tm.tm_hour, tm.tm_min)
        } else {
            String::new()
        };
        ui.set_player_ends_at(ends.into());
        // The chapter in use moves with playback.
        if self.nav.player_panel && self.nav.player_button == Some(PlayerButton::Chapters) {
            self.sync_player_list(PlayerButton::Chapters);
        }
    }

    /// After the player's position or figures: its controls and its Info
    /// panel, nothing else.
    pub(super) fn sync_player_light(&mut self) {
        if self.asleep {
            return;
        }
        let Some(ui) = self.ui.upgrade() else { return };
        self.sync_player_controls(&ui);
        self.sync_quick_music_progress(&ui);
        self.lyrics_follow();
        if self.nav.screen == Screen::Player {
            self.sync_lyrics(&ui);
        }
        if self.info_panel_open() {
            self.sync_player_info();
        }
    }

    /// The lyrics in place of the cover, if they are.
    pub(super) fn sync_lyrics(&self, ui: &AppWindow) {
        let v = self.lyrics_view();
        ui.set_player_lyrics_on(v.is_some());
        if let Some(v) = v {
            update_model(&self.m_player.lyrics, v.rows);
            ui.set_player_lyrics_scroll(v.scroll);
        }
    }

    pub(super) fn info_panel_open(&self) -> bool {
        self.nav.screen == Screen::Player
            && self.nav.player_panel
            && self.nav.player_button == Some(PlayerButton::Info)
    }

    /// The Info panel's rows: video and display on the left, sound and the
    /// rest on the right.
    pub(super) fn sync_player_info(&self) {
        let (mut left, mut right) = (Vec::new(), Vec::new());
        let music = self.music_look();
        let mut last = "";
        for l in self.player_info_lines() {
            let header = if l.header != last { l.header } else { "" };
            last = l.header;
            let row = InfoRow {
                header: header.into(),
                label: l.label.into(),
                value: l.value.into(),
                warn: l.warn,
            };
            if matches!(l.header, "VIDEO" | "DISPLAY") || (music && l.header == "AUDIO") {
                left.push(row)
            } else {
                right.push(row)
            }
        }
        update_model(&self.m_player.info_left, left);
        update_model(&self.m_player.info_right, right);
    }

    /// A list panel's rows.
    pub(super) fn sync_player_list(&self, b: PlayerButton) {
        let rows = self
            .panel_lines(b)
            .into_iter()
            .map(|l| PanelRow {
                label: l.label.into(),
                detail: l.detail.into(),
                selected: l.selected,
            })
            .collect();
        update_model(&self.m_player.list, rows);
    }

    /// The player screen: what plays, its buttons, the open panel.
    pub(super) fn sync_player(&self, ui: &AppWindow) {
        let p = &self.player;
        let screen = self.nav.screen;
        let m = &self.m_player;
        if let Some(now) = &p.now {
            ui.set_player_title(now.title.as_str().into());
            ui.set_player_subtitle(now.subtitle.as_str().into());
            update_model(
                &m.badges,
                self.player_badges()
                    .into_iter()
                    .map(SharedString::from)
                    .collect(),
            );
            let dur = p.info.as_ref().map_or(0, |i| i.duration_ms);
            update_model(
                &m.segments,
                tracks::bar_segments(&now.chapters, dur)
                    .into_iter()
                    .map(|(start, end)| BarSegment { start, end })
                    .collect(),
            );
            match &now.about {
                Some(a) => {
                    ui.set_player_about_title(
                        if a.title.is_empty() {
                            now.title.as_str()
                        } else {
                            a.title.as_str()
                        }
                        .into(),
                    );
                    ui.set_player_about_details(tracks::about_details(a).into());
                    ui.set_player_about_overview(a.overview.as_str().into());
                    update_model(
                        &m.credits,
                        a.credits
                            .iter()
                            .map(|(role, name)| InfoRow {
                                header: "".into(),
                                label: role.into(),
                                value: name.into(),
                                warn: false,
                            })
                            .collect(),
                    );
                }
                None => update_model(&m.credits, vec![]),
            }
            let music = self.music_look();
            let art = self.music.art.as_ref().filter(|_| music);
            // The app's own picture, else the cover.
            let poster = p.poster.as_ref().or(art.map(|a| &a.about));
            ui.set_player_about_has_poster(poster.is_some());
            ui.set_player_about_poster(poster.cloned().unwrap_or_default());
            ui.set_player_about_square(p.poster.is_none() && art.is_some());
            ui.set_player_music(music);
            ui.set_player_has_cover(art.is_some());
            ui.set_player_thumb(art.map(|a| a.quick.clone()).unwrap_or_default());
            ui.set_player_cover(art.map(|a| a.cover.clone()).unwrap_or_default());
            ui.set_player_backdrop(art.map(|a| a.backdrop.clone()).unwrap_or_default());
        }
        ui.set_player_video(p.video && screen == Screen::Player);
        ui.set_player_playing(p.state == Some(PlaybackState::Playing));
        ui.set_player_opening(p.state == Some(PlaybackState::Opening));
        self.sync_player_controls(ui);
        self.sync_lyrics(ui);

        let buttons = self.player_buttons();
        let kind = |b: PlayerButton| match b {
            PlayerButton::About => 0,
            PlayerButton::Subtitles => 1,
            PlayerButton::Audio => 2,
            PlayerButton::Chapters => 3,
            PlayerButton::Info => 4,
            PlayerButton::Live => 5,
            PlayerButton::Previous => 6,
            PlayerButton::Next => 7,
            PlayerButton::Shuffle => 8,
            PlayerButton::Repeat => match self.music.session.as_ref().map(|s| s.queue.repeat) {
                Some(Repeat::One) => 10,
                _ => 9,
            },
            PlayerButton::Queue => 11,
            PlayerButton::Lyrics => 12,
        };
        let queue = self.music.session.as_ref().map(|s| &s.queue);
        ui.set_player_shuffle(queue.is_some_and(|q| q.shuffle));
        ui.set_player_repeat(queue.is_some_and(|q| q.repeat != Repeat::Off));
        update_model(&m.buttons, buttons.iter().map(|b| kind(*b)).collect());
        let focus = self
            .nav
            .player_button
            .and_then(|b| buttons.iter().position(|x| *x == b));
        // In the lyrics: neither a button nor the progress bar (-1) has it.
        ui.set_player_button_focus(match self.nav.player_lyrics {
            Some(_) => buttons.len() as i32,
            None => focus.map_or(-1, |i| i as i32),
        });
        let open = self.nav.player_panel && screen == Screen::Player;
        ui.set_player_panel_open(open);
        ui.set_player_list_focus(self.nav.player_row as i32);
        ui.set_player_scroll(self.nav.player_row as i32);
        match self.nav.player_button {
            Some(PlayerButton::Info) if open => self.sync_player_info(),
            Some(b) if open && b.is_list() => self.sync_player_list(b),
            _ => {}
        }
    }
}

#[cfg(test)]
mod skip_tests {
    use super::*;
    use matte_ipc::app::SkipRange;

    fn ranges() -> Vec<SkipRange> {
        vec![
            SkipRange {
                start_ms: 0,
                end_ms: 8_000,
                label: "Intro skipped".into(),
            },
            SkipRange {
                start_ms: 60_000,
                end_ms: 90_000,
                label: String::new(),
            },
        ]
    }

    #[test]
    fn playing_into_a_range_passes_over_it() {
        let r = ranges();
        assert_eq!(
            skip_reached(&r, Some(59_800), 60_050).unwrap().end_ms,
            90_000
        );
        assert!(skip_reached(&r, Some(59_000), 59_250).is_none(), "not yet");
        // A title that starts in its first range, at 0.
        assert_eq!(skip_reached(&r, None, 120).unwrap().end_ms, 8_000);
    }

    #[test]
    fn a_seek_into_a_range_plays_it() {
        let r = ranges();
        // The seek left `last` where it landed: inside.
        assert!(skip_reached(&r, Some(70_000), 70_250).is_none());
        // Opened well into it (resumed there).
        assert!(skip_reached(&r, None, 75_000).is_none());
        // A jump over its start, from before it, isn't playing into it.
        assert!(skip_reached(&r, Some(10_000), 65_000).is_none());
    }

    #[test]
    fn a_range_about_to_end_plays_out() {
        let short = vec![SkipRange {
            start_ms: 1_000,
            end_ms: 1_800,
            label: String::new(),
        }];
        assert!(skip_reached(&short, Some(900), 1_100).is_none());
    }
}
