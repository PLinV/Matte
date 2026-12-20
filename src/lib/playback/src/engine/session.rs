//! A title being played: the threads around it, and what it is asked
//! (play, pause, seek, tracks, live). Where it is read from is `source`.

use super::*;

/// The times of pictures this far from where they are read have jumped.
pub(super) const ANCHOR_JUMP_MS: f64 = 30_000.0;
/// A seek this close to live is one to live.
pub(super) const LIVE_SNAP_MS: f64 = 1000.0;
/// Paused longer than what is kept: it plays from this far after the
/// oldest part kept (or a quarter of it), so as not to be pushed again.
pub(super) const PUSHED_MARGIN_MS: f64 = 10_000.0;

pub(super) struct Session {
    pub(super) sh: Arc<Shared>,
    pub(super) threads: Vec<JoinHandle<()>>,
    pub(super) info: MediaInfo,
    pub(super) duration_us: Option<i64>,
    pub(super) ended: bool,
    /// Tracks in use at open (later changes come from the decode thread).
    pub(super) selected: (Option<usize>, Option<usize>),
    /// The consumer's id for it (`PlayerCommand::Open::title`).
    pub(super) title: u64,
    /// A custom input's audio sources, by track: opened before a switch
    /// is handed to the decode thread (`audio_source`).
    pub(super) audio_sources: Vec<SourceSpec>,
    /// Raw video: a seek starts over from its first frame.
    pub(super) no_timestamps: bool,
    /// The cover art copied out for the shell: goes with the title.
    pub(super) _cover: Option<music::Cover>,
}

impl Session {
    /// `closed`: the title was closed meanwhile, give up.
    #[cfg(test)]
    pub(super) fn open(input: &PlayerInput, closed: Cancel, send: Emit) -> Result<Self, String> {
        Self::open_muted(input, closed, send, false)
    }

    /// `muted`: no sound decoded nor played, no device opened; the clock
    /// is the system's (a preview, decision 0034).
    pub(super) fn open_muted(
        input: &PlayerInput,
        closed: Cancel,
        send: Emit,
        muted: bool,
    ) -> Result<Self, String> {
        let keep = if muted { None } else { timeshift_config() };
        Self::open_kept(input, closed, send, muted, keep)
    }

    /// `keep`: how a live channel is kept to be paused (None: it can't be).
    pub(super) fn open_kept(
        input: &PlayerInput,
        closed: Cancel,
        send: Emit,
        muted: bool,
        keep: Option<timeshift::Config>,
    ) -> Result<Self, String> {
        let uri = input.uri();
        let uri = uri.as_str();
        // HLS plays as live: from its first picture, seeking only in what
        // is kept.
        let mut live = matches!(input, PlayerInput::Container { live: true, .. });
        let (mut media, timeshift) = open_media(input, uri, &closed, &keep, &mut live)?;
        start_tracks(&mut media, input);
        let policy = matte_policy::AudioPolicy::load().ok();
        let volume_policy = policy.as_ref().map(|p| p.volume.clone());
        let pcm_rates = policy.map(|p| p.pcm_rates);
        let sink = match active_sink() {
            _ if muted => None,
            Ok(s) => s,
            Err(e) => {
                log::warn!("sound: audiod unavailable ({e})");
                None
            }
        };
        let audio_format = if muted {
            log::info!("sound: muted");
            AudioFormat::default()
        } else {
            choose_audio(&mut media, sink.as_ref(), pcm_rates.as_deref())?
        };
        if audio_format.channels > 0 && sink.is_none() {
            send(PlayerEvent::Notice {
                message: "No audio output: playing without sound".into(),
            });
        }
        let Description {
            info,
            duration_us,
            selected,
            cover,
            ..
        } = describe(
            &media,
            uri,
            live || matches!(input, PlayerInput::Custom(c) if c.live),
        );
        let has_video = info.width > 0;
        let settings = matte_settings::Reader::new().get().clone();
        let volume = sink
            .as_ref()
            .and_then(|o| o.volume(&settings, volume_policy.as_ref()));
        let gain = match (volume, &volume_policy) {
            (Some(p), Some(v)) => v.gain(p),
            _ => 1.0,
        };
        log::info!(
            "sound: volume {}",
            volume
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "full (not ours)".into())
        );
        let sh = Arc::new(Shared {
            send,
            title: AtomicU64::new(0),
            closed,
            ring: Mutex::new(None),
            out_size: Mutex::new(None),
            clock: Mutex::new(ClockPoint {
                media_ns: 0,
                mono_ns: mono_ns(),
                rate: 0,
            }),
            playing: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            reopen_audio: AtomicBool::new(false),
            seek_to: Mutex::new(None),
            stop: AtomicBool::new(false),
            eof: AtomicBool::new(false),
            audio_done: AtomicBool::new(false),
            audio_clock: AtomicBool::new(false),
            last_video_pts: AtomicI64::new(0),
            audio: Mutex::new(AudioQueue {
                chunks: VecDeque::new(),
                queued_us: 0,
            }),
            audio_cv: Condvar::new(),
            audio_ahead_us: audio_ahead_us(input),
            sink: Mutex::new(sink.as_ref().map(|s| s.sink.clone())),
            audio_format: Mutex::new(audio_format),
            pcm_rates,
            volume_policy,
            gain: AtomicU32::new(gain.to_bits()),
            output: Mutex::new(sink.clone()),
            has_video,
            live,
            timeshift: timeshift.filter(|_| keep.is_some()),
            anchor: Mutex::new(None),
            anchor_base: Mutex::new(None),
            at_live: AtomicBool::new(true),
            details: Mutex::new(None),
            pcm_delay_us: AtomicI64::new(0),
            pcm_open: AtomicBool::new(false),
            frames_skipped: AtomicU64::new(0),
            plane: Mutex::new((false, String::new())),
            tone_mapping: AtomicU8::new(tone_mapping(settings.tone_mapping) as u8),
            track_req: Mutex::new(Vec::new()),
            sent_volume: Mutex::new(None),
            sound_end_us: AtomicI64::new(0),
            base_us: AtomicI64::new(0),
            next: Mutex::new(None),
            next_wanted: AtomicU64::new(0),
            handover: Mutex::new(None),
        });
        let no_timestamps = media.video_has_no_timestamps();
        let audio_sources = match input {
            PlayerInput::Custom(c) => c.audio.iter().map(|a| a.source.clone()).collect(),
            PlayerInput::Container { .. } => Vec::new(),
        };
        let threads = spawn_threads(&sh, media, audio_format.channels > 0);
        Ok(Self {
            sh,
            threads,
            info,
            duration_us,
            ended: false,
            selected,
            title: 0,
            audio_sources,
            no_timestamps,
            _cover: cover,
        })
    }

    /// The source of audio track `index` if it is a custom input's, and
    /// what tells that the title was closed: for the caller to open it
    /// (`pipeline::open_audio`) before `select`, without holding anything.
    pub(super) fn audio_source(&self, index: usize) -> Option<(SourceSpec, Cancel)> {
        let spec = self.audio_sources.get(index)?.clone();
        Some((spec, self.sh.closed.clone()))
    }

    pub(super) fn position_ms(&self) -> u64 {
        let base = self.sh.base_us.load(Ordering::Relaxed);
        let p = (self.sh.now_us() - base).max(0) as u64 / 1000;
        match self.duration_us {
            Some(d) => p.min(d as u64 / 1000),
            None => p,
        }
    }

    /// Play from what is decoded already, without a seek: at open, the
    /// start of the title (or of a seek made while paused); after a pause,
    /// what the device hadn't played yet, then the queue. With sound, the
    /// sound thread starts the clock from what it writes; else the system
    /// clock runs from where it stands.
    pub(super) fn play(&mut self) {
        if self.sh.playing.load(Ordering::Relaxed) {
            return;
        }
        self.pushed_forward();
        self.sh.playing.store(true, Ordering::Release);
        if self.ended {
            return;
        }
        let sound = self.sh.fmt().channels > 0
            && self.sh.sink.lock().unwrap().is_some()
            && self.sh.pcm_open.load(Ordering::Relaxed);
        if !sound {
            // (A seek pending sets it again, from its target.)
            self.sh.run_system_clock(None);
        }
        self.sh.audio_cv.notify_all();
    }

    /// Whether it can be paused: a live channel only with a time-shift
    /// buffer.
    pub(super) fn can_pause(&self) -> bool {
        !self.sh.live || self.sh.timeshift.is_some()
    }

    /// Stop the clock where it is, under its lock so the sound thread
    /// can't start it again with what it was writing (see run_clock_if).
    /// Live, what comes from then on is kept.
    pub(super) fn pause(&mut self) {
        if let Some(ts) = &self.sh.timeshift {
            ts.arm();
            self.sh.at_live.store(false, Ordering::Relaxed);
        }
        let mut clock = self.sh.clock.lock().unwrap();
        self.sh.playing.store(false, Ordering::Release);
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        let now = mono_ns();
        let c = ClockPoint {
            media_ns: clock.at(now),
            mono_ns: now,
            rate: 0,
        };
        self.sh.publish_clock(&mut clock, c);
    }

    /// Switch a track; the decode thread does it, then picks up the
    /// position again so sound and subtitles start from there.
    ///
    /// Raw video would start over from its first frame for a seek: a
    /// switch that reads nothing again (subtitles off, or a subtitle read
    /// whole) doesn't seek it; the frames already made carry the old
    /// subtitles for a moment.
    pub(super) fn select(&mut self, req: TrackReq) {
        let reads_nothing = match req {
            TrackReq::Subtitle(None) | TrackReq::Subtitles(_) => true,
            TrackReq::Subtitle(Some(id)) => id >= matte_av::EXTERNAL,
            TrackReq::Audio(..) | TrackReq::Output | TrackReq::PcmFallback(..) => false,
        };
        // Live: nothing to seek back to; the new track follows from what is
        // decoded next.
        let seek = !(self.no_timestamps && reads_nothing) && !self.sh.live;
        // Two different tracks can both be stereo PCM at the Bluetooth
        // link's one rate. Reusing the same BlueALSA handle after a drop
        // can leave the headset silent even as writes keep succeeding.
        if seek
            && matches!(req, TrackReq::Audio(..))
            && self
                .sh
                .output
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|o| o.kind == OutputKind::Bluetooth)
        {
            self.sh.reopen_audio.store(true, Ordering::Release);
        }
        self.sh.track_req.lock().unwrap().push(req);
        if seek {
            let pos = self.position_ms();
            self.seek(pos);
        }
    }

    pub(super) fn seek(&mut self, ms: u64) {
        if self.sh.live {
            log::info!("live: seeks by time behind live only");
            return;
        }
        let to = match self.duration_us {
            Some(d) => (ms as i64 * 1000).min(d),
            None => ms as i64 * 1000,
        } + self.sh.base_us.load(Ordering::Relaxed);
        self.ended = false;
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        *self.sh.seek_to.lock().unwrap() = Some(to);
        let rate = self.sh.playing.load(Ordering::Relaxed) as i64;
        self.sh.set_clock(ClockPoint {
            media_ns: to * 1000,
            mono_ns: mono_ns(),
            rate: if self.sh.fmt().channels > 0 { 0 } else { rate },
        });
    }

    /// Live: play `behind_ms` behind live, within what is kept (0, or
    /// near enough: live). What is sent from then on is kept.
    pub(super) fn seek_live(&mut self, behind_ms: u64) {
        let Some(ts) = self.sh.timeshift.clone() else {
            log::info!("live: this channel can't be paused");
            return;
        };
        ts.arm();
        let w = ts.window();
        let live_t = w.edge_ms - ts.lag();
        let want = live_t - behind_ms as f64;
        let to_live = want >= live_t - LIVE_SNAP_MS;
        let t = if to_live {
            live_t
        } else {
            want.max(w.start_ms)
        };
        self.seek_line(&ts, t, to_live);
    }

    /// To `t` on the time line (`to_live`: that is live).
    pub(super) fn seek_line(&mut self, ts: &Timeshift, t: f64, to_live: bool) {
        let offset = ts.offset_at(t);
        log::info!(
            "live: {} (byte {offset})",
            if to_live {
                "back to live".to_string()
            } else {
                format!(
                    "to {:.1} s behind live",
                    (ts.window().edge_ms - ts.lag() - t) / 1000.0
                )
            }
        );
        self.sh.at_live.store(to_live, Ordering::Relaxed);
        self.sh.audio_clock.store(false, Ordering::Relaxed);
        // Until the first picture there: where the clock holds.
        *self.sh.anchor.lock().unwrap() = Some((self.sh.now_us(), t));
        *self.sh.seek_to.lock().unwrap() = Some(offset as i64);
        let playing = self.sh.playing.load(Ordering::Relaxed);
        let mut clock = self.sh.clock.lock().unwrap();
        let now = mono_ns();
        let c = ClockPoint {
            media_ns: clock.at(now),
            mono_ns: now,
            rate: if self.sh.fmt().channels > 0 {
                0
            } else {
                playing as i64
            },
        };
        self.sh.publish_clock(&mut clock, c);
    }

    /// Paused longer than what is kept, the reader was moved forward: it
    /// plays from a little after the oldest part kept, and says so.
    pub(super) fn pushed_forward(&mut self) -> bool {
        let Some(ts) = self.sh.timeshift.clone() else {
            return false;
        };
        if !ts.take_pushed() {
            return false;
        }
        let w = ts.window();
        let span = (w.edge_ms - ts.lag() - w.start_ms).max(0.0);
        let t = w.start_ms + (span / 4.0).min(PUSHED_MARGIN_MS);
        log::info!("live: paused longer than what is kept");
        self.seek_line(&ts, t, false);
        (self.sh.send)(PlayerEvent::Notice {
            message: "Paused longer than Matte keeps: playing from the oldest part kept".into(),
        });
        true
    }

    /// Live with a time-shift buffer: how far behind live it plays, and
    /// how much is kept to move in (ms).
    pub(super) fn timeshift_status(&self) -> Option<(u64, u64)> {
        let ts = self.sh.timeshift.as_ref()?;
        let w = ts.window();
        let live_t = w.edge_ms - ts.lag();
        let window = (live_t - w.start_ms).max(0.0);
        let behind = match *self.sh.anchor.lock().unwrap() {
            _ if self.sh.at_live.load(Ordering::Relaxed) => 0.0,
            Some((pts, t)) => {
                let playhead = t + (self.sh.now_us() - pts) as f64 / 1000.0;
                (live_t - playhead).clamp(0.0, window)
            }
            None => 0.0,
        };
        Some((behind as u64, window as u64))
    }

    /// What the information panel shows from the player's side.
    pub(super) fn stats(&self) -> PlaybackStats {
        let Some(i) = self.sh.details.lock().unwrap().clone() else {
            return PlaybackStats::default();
        };
        let d = &i.details;
        let kbps = |b: Option<u64>| b.map(|b| (b / 1000) as u32);
        let out = *self.sh.out_size.lock().unwrap();
        let queued = self
            .sh
            .ring
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.queued() as u32)
            .unwrap_or(0);
        let sink = self.sh.sink.lock().unwrap().clone();
        // One lock, released at once: the decode thread takes it per frame.
        let plane = self.sh.plane.lock().unwrap().clone();
        let sound = self.sh.audio_clock.load(Ordering::Relaxed);
        PlaybackStats {
            container: d.container.clone(),
            bitrate_kbps: kbps(d.bitrate),
            video: i.video.map(|(w, h)| VideoStats {
                codec: i.video_codec.clone(),
                profile: d.video_profile.clone(),
                width: w,
                height: h,
                frame_rate: self.info.frame_rate(),
                pixel_format: d.pixel_format.clone(),
                bit_depth: d.bit_depth,
                primaries: d.primaries.clone(),
                transfer: d.transfer.clone(),
                range: d.range.clone(),
                bitrate_kbps: kbps(d.video_bitrate),
                gpu: i.hw,
                gpu_driver: d.hw_driver.clone(),
                // The render node's driver decodes with VA-API; the Pis'
                // V4L2 decoders (decision 0045) are named by `gpu_driver`.
                kernel_driver: if i.hw && !d.hw_driver.starts_with("V4L2") {
                    gpu_kernel_driver()
                } else {
                    String::new()
                },
                threads: d.decode_threads,
                frame_format: if d.frame_format == "vaapi" || d.frame_format == "drm_prime" {
                    d.frame_sw_format.clone()
                } else {
                    d.frame_format.clone()
                },
                output_width: out.map(|o| o.0).unwrap_or(0),
                output_height: out.map(|o| o.1).unwrap_or(0),
                frames_decoded: d.frames_decoded,
                frames_skipped: self.sh.frames_skipped.load(Ordering::Relaxed),
                frames_queued: queued,
                tone_mapping: d.tone_map.clone(),
                plane: plane.0,
                plane_note: plane.1,
            }),
            audio: i
                .audio
                .as_ref()
                .map(|(codec, channels, rate, _)| AudioStats {
                    codec: codec.clone(),
                    profile: d.audio_profile.clone(),
                    channels: *channels,
                    layout: d.audio_layout.clone(),
                    sample_rate: *rate,
                    bitrate_kbps: kbps(d.audio_bitrate),
                    output_channels: self.sh.fmt().channels,
                    output_rate: self.sh.fmt().rate,
                    output_format: self.sh.fmt().label(),
                    device: sink.as_ref().map(|s| s.pcm.clone()),
                    device_delay_ms: (self.sh.pcm_delay_us.load(Ordering::Relaxed).max(0) / 1000)
                        as u32,
                    lipsync_ms: sink.as_ref().map(|s| s.delay_ms).unwrap_or(0),
                    queued_ms: (self.sh.audio.lock().unwrap().queued_us.max(0) / 1000) as u32,
                }),
            audio_tracks: d.audio_tracks,
            subtitle_tracks: d.subtitle_tracks,
            clock: if sound { "sound" } else { "system" }.into(),
            position_ms: self.position_ms(),
        }
    }

    /// The music that follows without a gap is heard now: it is this
    /// session's title from here on.
    pub(super) fn take_over(&mut self) -> bool {
        let mut h = self.sh.handover.lock().unwrap();
        if h.as_ref().is_none_or(|(at, _)| self.sh.now_us() < *at) {
            return false;
        }
        let Some((at, d)) = h.take() else {
            return false;
        };
        self.sh.base_us.store(at, Ordering::Relaxed);
        self.info = d.info;
        self.duration_us = d.duration_us;
        self.selected = d.selected;
        self.title = d.title;
        self.sh.title.store(d.title, Ordering::Relaxed);
        self._cover = d.cover;
        true
    }

    /// `title` is what follows from now on (0: nothing). One already being
    /// decoded is let go of, from where it plays.
    pub(super) fn want_next(&mut self, title: u64) {
        self.sh.next_wanted.store(title, Ordering::SeqCst);
        *self.sh.next.lock().unwrap() = None;
        let started = self
            .sh
            .handover
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|(_, d)| d.title != title);
        if started {
            let pos = self.position_ms();
            self.seek(pos);
        }
    }

    /// Ended: everything decoded, heard and shown.
    pub(super) fn check_ended(&mut self) -> bool {
        if self.ended
            || !self.sh.eof.load(Ordering::Relaxed)
            || !self.sh.playing.load(Ordering::Relaxed)
        {
            return false;
        }
        let audio_ok = if !self.sh.has_video && !self.sh.pcm_open.load(Ordering::Relaxed) {
            // No device takes the sound: it lasts as long as it would be
            // heard (a queue of music must not race by).
            self.sh.now_us() >= self.sh.sound_end_us.load(Ordering::Relaxed)
        } else {
            self.sh.fmt().channels == 0
                || self.sh.audio_done.load(Ordering::Relaxed)
                || self.sh.sink.lock().unwrap().is_none()
        };
        let video_ok = !self.sh.has_video
            || self.sh.now_us() >= self.sh.last_video_pts.load(Ordering::Relaxed);
        if audio_ok && video_ok {
            self.ended = true;
            self.pause();
            return true;
        }
        false
    }
}

/// The subtitles' font and look, and the tracks `input` starts with:
/// its own choice, else forced subtitles in the language of the sound.
fn start_tracks(media: &mut Pipeline, input: &PlayerInput) {
    if let Some(font) = subtitle_font() {
        media.set_subtitle_font(&font);
    }
    // The viewer's look for text subtitles, as set when it opens
    // (decision 0050).
    media.set_subtitle_style(&subtitle_style(matte_settings::Reader::new().get()));
    let start = input.start();
    if let Some(stream) = start.audio_stream {
        media.start_audio(stream);
    }
    let tracks = media.tracks();
    // Subtitles start off, except forced ones (foreign-language parts)
    // in the language of the sound.
    let audio_lang = media
        .selected()
        .0
        // Audio and subtitle ids are separate sets: look among the
        // audio tracks only.
        .and_then(|a| tracks.iter().find(|t| t.audio && t.id == a))
        .and_then(|t| t.language.clone())
        .unwrap_or_default();
    let forced = tracks
        .iter()
        .find(|t| {
            !t.audio
                && is_forced(t)
                && t.language
                    .as_deref()
                    .is_some_and(|l| matte_media::lang::same(l, &audio_lang))
        })
        .map(|t| t.id);
    // A custom input's own choice wins.
    let forced = pipeline::start_subtitle(
        start.subtitle,
        &tracks,
        |n| media.external_subtitle(n),
        media.default_subtitle().or(forced),
    );
    if forced.is_some() {
        if let Err(e) = media.select_subtitle(forced) {
            log::warn!("subtitles: {e}");
        }
    }
    let selected = media.selected();
    log::info!(
        "tracks: {} audio, {} subtitles; in use: audio {:?}, subtitles {:?}",
        tracks.iter().filter(|t| t.audio).count(),
        tracks.iter().filter(|t| !t.audio).count(),
        selected.0,
        selected.1
    );
}

/// The decode thread, and the sound thread when there is `sound`.
fn spawn_threads(sh: &Arc<Shared>, media: Pipeline, sound: bool) -> Vec<JoinHandle<()>> {
    let mut threads = Vec::new();
    {
        let sh = sh.clone();
        threads.push(
            std::thread::Builder::new()
                .name("decode".into())
                .spawn(move || decode_loop(sh, media))
                .unwrap(),
        );
    }
    if sound {
        let sh = sh.clone();
        threads.push(
            std::thread::Builder::new()
                .name("sound".into())
                .spawn(move || audio_loop(sh))
                .unwrap(),
        );
    }
    threads
}

impl Drop for Session {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        self.sh.audio_cv.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// The kernel driver of the GPU that VA-API uses: the shell's render node
/// (decision 0044), else libva's default, the first one.
pub(super) fn gpu_kernel_driver() -> String {
    let node = matte_av::hw_device().unwrap_or_else(|| "/dev/dri/renderD128".into());
    matte_display::gpu::node_driver(std::path::Path::new(&node))
}
