//! The Video Playback API: one `Playback` plays one title at a time, told
//! with `PlayerCommand`s and telling with `PlayerEvent`s.
//!
//! It has no screen and no controls. It understands the protocol of the
//! title (a file, a server), finds the pipeline (GPU or software decoding,
//! passthrough or PCM), keeps the clock and the sound, draws subtitles into
//! the frames, follows the sound output and its volume, and says what the
//! display should do for the video (`PlayerEvent::DisplayPlan`). Whoever shows
//! the frames (`PlayerEvent::Video`) and owns the display does the rest.

use super::*;

/// What follows without a gap is opened this long before the end: not as a
/// title starts (a CD drive would go back and forth), in time for a server.
const PRELOAD_BEFORE_MS: u64 = 15_000;

/// Where it is is told this often while playing.
const PROGRESS_EVERY: Duration = Duration::from_secs(10);

struct Inner {
    emit: Emit,
    session: Mutex<Option<Session>>,
    /// The screen's size and signal, kept for the next title.
    out_size: Mutex<Option<OutSize>>,
    /// What the display can do, for the plan of the next title.
    caps: Mutex<Option<DisplayCaps>>,
    /// When `Progress` is next told, while it plays.
    progress_at: Mutex<Option<std::time::Instant>>,
    alive: AtomicBool,
    /// What follows without a gap, to open near the end (`Preload`): its
    /// place in the commands, the input and its id.
    preload: Mutex<Option<(u64, PlayerInput, u64)>>,
    titles: Arc<AtomicU64>,
    /// Counts `LookUp`s, `Open`s and `Stop`s: an older look-up asks nothing
    /// more.
    looking_up: AtomicU64,
}

impl Inner {
    fn send(&self, ev: PlayerEvent) {
        (self.emit)(ev);
    }

    /// Tell where the title is (`paused`: it isn't playing), and again in
    /// `PROGRESS_EVERY` if it is.
    /// Live TV that can be paused: where it is.
    fn timeshift(&self, s: &Session) {
        if let Some((behind_ms, window_ms)) = s.timeshift_status() {
            self.send(PlayerEvent::Timeshift {
                behind_ms,
                window_ms,
            });
        }
    }

    fn progress(&self, s: &Session, paused: bool) {
        *self.progress_at.lock().unwrap() =
            (!paused).then(|| std::time::Instant::now() + PROGRESS_EVERY);
        self.send(PlayerEvent::Progress {
            position_ms: s.position_ms(),
            duration_ms: s.info.duration_ms,
            paused,
            title: s.title,
        });
    }
}

/// A playback: the engine behind one connection. Commands go in through
/// [`Playback::submit`] (from any thread, never blocks on a title being
/// opened), events come out through the function given to
/// [`Playback::new`], from several threads.
pub struct Playback {
    inner: Arc<Inner>,
    /// Counts `Open`s and `Stop`s (and the end): a title is closed when it
    /// no longer is the count it was opened at.
    titles: Arc<AtomicU64>,
    tx: Option<std::sync::mpsc::Sender<(u64, PlayerCommand)>>,
    worker: Option<JoinHandle<()>>,
    ticker: Option<JoinHandle<()>>,
}

/// The codecs the board's V4L2 M2M decoder takes (video-decoders.toml,
/// decision 0053), for every title opened from now on. A policy that can't
/// be read leaves them to the GPU's decoders and the CPU.
fn use_m2m_decoders() {
    match matte_policy::VideoDecoderPolicy::load() {
        Ok(p) if p.v4l2_m2m.is_empty() => {}
        Ok(p) => {
            log::info!(
                "video decoders: V4L2 M2M first for {}",
                p.v4l2_m2m
                    .iter()
                    .map(|d| format!("{} (up to {}x{})", d.codec, d.max_width, d.max_height))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
            matte_av::set_m2m_codecs(
                p.v4l2_m2m
                    .into_iter()
                    .map(|d| matte_av::M2mCodec {
                        codec: d.codec,
                        max_width: d.max_width,
                        max_height: d.max_height,
                    })
                    .collect(),
            );
        }
        Err(e) => log::warn!("video decoders: {e}; the GPU's and the CPU's only"),
    }
}

impl Playback {
    pub fn new(emit: impl Fn(PlayerEvent) + Send + Sync + 'static) -> Self {
        let titles = Arc::new(AtomicU64::new(0));
        let inner = Arc::new(Inner {
            emit: Arc::new(emit),
            session: Mutex::new(None),
            out_size: Mutex::new(None),
            caps: Mutex::new(None),
            progress_at: Mutex::new(None),
            alive: AtomicBool::new(true),
            preload: Mutex::new(None),
            titles: titles.clone(),
            looking_up: AtomicU64::new(0),
        });
        follow_audiod();
        use_m2m_decoders();
        let (tx, rx) = std::sync::mpsc::channel();
        let ticker = {
            let inner = inner.clone();
            std::thread::Builder::new()
                .name("tick".into())
                .spawn(move || tick_loop(inner))
                .ok()
        };
        let worker = {
            let (inner, titles) = (inner.clone(), titles.clone());
            std::thread::Builder::new()
                .name("commands".into())
                .spawn(move || command_loop(inner, titles, rx))
                .ok()
        };
        Self {
            inner,
            titles,
            tx: Some(tx),
            worker,
            ticker,
        }
    }

    /// Hand a command over. `Open` and `Stop` close the title being opened
    /// or read at once, even when the worker is held up by a server that
    /// doesn't answer; the command itself runs in order.
    pub fn submit(&self, cmd: PlayerCommand) {
        if matches!(cmd, PlayerCommand::Open { .. } | PlayerCommand::Stop) {
            self.titles.fetch_add(1, Ordering::SeqCst);
            self.inner.looking_up.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(tx) = &self.tx {
            let _ = tx.send((self.titles.load(Ordering::SeqCst), cmd));
        }
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        self.titles.fetch_add(1, Ordering::SeqCst);
        self.inner.alive.store(false, Ordering::Relaxed);
        self.tx = None;
        for t in [self.worker.take(), self.ticker.take()]
            .into_iter()
            .flatten()
        {
            let _ = t.join();
        }
        *self.inner.session.lock().unwrap() = None;
    }
}

/// Position reports (4 Hz while playing), end detection, progress, and
/// following the active audio output (as audiod says it changed), the
/// volume and the tone mapping setting.
fn tick_loop(inner: Arc<Inner>) {
    let mut tick = 0u32;
    // Settings > Picture > Tone mapping, re-read when the file
    // changes (the tick looks anyway: nothing to wake).
    let mut settings = matte_settings::Reader::watched(|| {});
    while inner.alive.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(250));
        tick += 1;
        let out = AUDIOD_NEW
            .swap(false, Ordering::AcqRel)
            .then(|| AUDIOD.lock().unwrap().clone().flatten());
        let mut g = inner.session.lock().unwrap();
        let Some(s) = g.as_mut() else { continue };
        if let Some(out) = out {
            let sink = out.as_ref().map(|o| o.sink.clone());
            let mut cur = s.sh.sink.lock().unwrap();
            if *cur != sink {
                log::info!("sound: output now {:?}", sink.as_ref().map(|s| &s.pcm));
                *cur = sink;
            }
            drop(cur);
            // Another device, or its settings changed (passthrough
            // formats, Surround sound, PCM): choose the format again,
            // from where it is.
            let decides = |o: &Option<ActiveOutput>| {
                o.clone().map(|mut o| {
                    o.sink.delay_ms = 0;
                    o
                })
            };
            let changed = decides(&s.sh.output.lock().unwrap()) != decides(&out);
            *s.sh.output.lock().unwrap() = out;
            if changed && s.sh.fmt().channels > 0 {
                s.select(TrackReq::Output);
            }
        }
        // The volume, as the shell saved it; one it sent
        // (`PlayerCommand::Volume`) and hasn't saved yet wins.
        let (saved, id) = match s.sh.output.lock().unwrap().as_ref() {
            Some(o) => (
                o.volume(settings.get(), s.sh.volume_policy.as_ref()),
                Some(o.id.clone()),
            ),
            None => (None, None),
        };
        let volume = volume_now(
            saved,
            id.as_deref(),
            &mut s.sh.sent_volume.lock().unwrap(),
            std::time::Instant::now(),
        );
        s.sh.set_volume(volume);
        if tick.is_multiple_of(4) {
            let t = tone_mapping(settings.get().tone_mapping) as u8;
            if s.sh.tone_mapping.swap(t, Ordering::Relaxed) != t {
                log::info!("video: tone mapping now {:?}", tone_mapping_from(t));
            }
            if s.sh.playing.load(Ordering::Relaxed) {
                s.pushed_forward();
            }
            inner.timeshift(s);
            let stats = s.stats();
            // Development builds: what the information panel shows, every
            // 10 s of playback, for reading back afterwards.
            if matte_ipc::logger::development()
                && tick.is_multiple_of(40)
                && s.sh.playing.load(Ordering::Relaxed)
            {
                log::info!("playback: {}", summary(&stats));
            }
            inner.send(PlayerEvent::Stats { stats });
        }
        preload(&inner, s);
        if s.take_over() {
            let (info, title) = (s.info.clone(), s.title);
            let (audio, subtitle) = s.selected;
            log::info!("now {}", info.uri);
            inner.send(PlayerEvent::Next { info, title });
            inner.send(PlayerEvent::Tracks { audio, subtitle });
            inner.progress(s, false);
        }
        if s.check_ended() {
            let p = s.position_ms();
            *inner.progress_at.lock().unwrap() = None;
            drop(g);
            inner.send(PlayerEvent::Position { position_ms: p });
            inner.send(PlayerEvent::State {
                state: PlaybackState::Ended,
            });
        } else if s.sh.playing.load(Ordering::Relaxed) {
            let p = s.position_ms();
            let due = inner
                .progress_at
                .lock()
                .unwrap()
                .is_some_and(|t| std::time::Instant::now() >= t);
            if due {
                inner.progress(s, false);
            }
            drop(g);
            inner.send(PlayerEvent::Position { position_ms: p });
        }
    }
}

/// Near the end of a title, open what follows it, on a thread of its own.
fn preload(inner: &Arc<Inner>, s: &Session) {
    let left = match s.info.duration_ms {
        0 => return,
        d => d.saturating_sub(s.position_ms()),
    };
    if left > PRELOAD_BEFORE_MS {
        return;
    }
    let Some((count, input, title)) = inner.preload.lock().unwrap().take() else {
        return;
    };
    let (sh, titles) = (s.sh.clone(), inner.titles.clone());
    let closed: Cancel = Arc::new(move || titles.load(Ordering::SeqCst) != count);
    let spawned =
        std::thread::Builder::new()
            .name("preload".into())
            .spawn(move || match open_next(&input, title, closed.clone()) {
                Ok(n) if !closed() && sh.next_wanted.load(Ordering::SeqCst) == title => {
                    *sh.next.lock().unwrap() = Some(n)
                }
                Ok(_) => {}
                // Said when its turn comes and it is opened as any other.
                Err(e) => log::info!("{}: not ahead of time: {e}", input.uri()),
            });
    if let Err(e) = spawned {
        log::warn!("preload: {e}");
    }
}

/// Commands are run in the order they came; closing a title is known at
/// once (see `Playback::submit`).
fn command_loop(
    inner: Arc<Inner>,
    titles: Arc<AtomicU64>,
    rx: std::sync::mpsc::Receiver<(u64, PlayerCommand)>,
) {
    for (title, cmd) in rx {
        match cmd {
            PlayerCommand::Open {
                input,
                start_ms,
                title: id,
                muted,
            } => open(&inner, &titles, title, input, start_ms, id, muted),
            PlayerCommand::Preload { input, title: id } => {
                let wanted = if input.is_some() { id } else { 0 };
                *inner.preload.lock().unwrap() = input.map(|i| (title, i, id));
                if let Some(s) = inner.session.lock().unwrap().as_mut() {
                    s.want_next(wanted);
                }
            }
            PlayerCommand::LookUp {
                id,
                uri,
                tags,
                has_cover,
                duration_ms,
            } => look_up(&inner, id, uri, tags, has_cover, duration_ms),
            // On its own thread: a slow drive holds up no other command.
            PlayerCommand::Probe { id, uri } => probe(&inner, id, uri),
            PlayerCommand::Output {
                width,
                height,
                signal,
                planes,
                gpu_compose,
            } => {
                let out = (width, height, signal, planes, gpu_compose);
                *inner.out_size.lock().unwrap() = Some(out);
                if let Some(s) = inner.session.lock().unwrap().as_ref() {
                    *s.sh.out_size.lock().unwrap() = Some(out);
                }
            }
            PlayerCommand::DisplayCaps { caps } => {
                // The shell's GPU decodes from the next title on, and its
                // KMS card allocates linear buffers for software planes.
                matte_av::set_hw_device(caps.render_node.as_deref());
                matte_av::set_plane_device(caps.card_node.as_deref(), &caps.plane_formats);
                *inner.caps.lock().unwrap() = Some(caps)
            }
            PlayerCommand::Play => play(&inner),
            PlayerCommand::Pause => pause(&inner),
            PlayerCommand::Seek { position_ms } => {
                let mut g = inner.session.lock().unwrap();
                if let Some(s) = g.as_mut() {
                    s.seek(position_ms);
                    let p = s.position_ms();
                    drop(g);
                    inner.send(PlayerEvent::Position { position_ms: p });
                }
            }
            PlayerCommand::SeekLive { behind_ms } => {
                if let Some(s) = inner.session.lock().unwrap().as_mut() {
                    s.seek_live(behind_ms);
                    inner.timeshift(s);
                }
            }
            PlayerCommand::Stop => {
                *inner.session.lock().unwrap() = None;
                *inner.progress_at.lock().unwrap() = None;
                inner.send(PlayerEvent::State {
                    state: PlaybackState::Idle,
                });
            }
            PlayerCommand::SelectAudio { index } => select_audio(&inner, index),
            PlayerCommand::SelectSubtitle { index } => {
                if let Some(s) = inner.session.lock().unwrap().as_mut() {
                    s.select(TrackReq::Subtitle(index));
                }
            }
            PlayerCommand::SetSubtitles { subtitles } => {
                // No seek: the list changes under the picture.
                if let Some(s) = inner.session.lock().unwrap().as_ref() {
                    s.sh.track_req
                        .lock()
                        .unwrap()
                        .push(TrackReq::Subtitles(subtitles));
                }
            }
            PlayerCommand::Volume { output, percent } => set_volume(&inner, output, percent),
            PlayerCommand::Decoders => {
                let (video, audio) = super::decoders::decoders();
                inner.send(PlayerEvent::Decoders { video, audio });
            }
        }
    }
    *inner.session.lock().unwrap() = None;
    log::info!("playback closed");
}

/// Look `uri` up (`PlayerCommand::LookUp`) on a thread of its own; an
/// older look-up still running asks nothing more.
fn look_up(
    inner: &Arc<Inner>,
    id: u64,
    uri: String,
    tags: MusicTags,
    has_cover: bool,
    duration_ms: u64,
) {
    let inner = inner.clone();
    let turn = inner.looking_up.fetch_add(1, Ordering::SeqCst) + 1;
    let spawned = std::thread::Builder::new()
        .name("lookup".into())
        .spawn(move || {
            let wanted = || inner.looking_up.load(Ordering::SeqCst) == turn;
            music::look_up(
                &uri,
                &tags,
                has_cover,
                duration_ms,
                &wanted,
                |tags, cover| inner.send(PlayerEvent::LookedUp { id, tags, cover }),
            );
        });
    if let Err(e) = spawned {
        log::warn!("lookup: {e}");
    }
}

/// Read the tags of `uri` (`PlayerCommand::Probe`) on a thread of its own.
fn probe(inner: &Arc<Inner>, id: u64, uri: String) {
    let inner = inner.clone();
    let spawned = std::thread::Builder::new()
        .name("probe".into())
        .spawn(move || {
            let (tags, duration_ms) = music::probe(&uri).unwrap_or_else(|e| {
                log::info!("tags of {uri}: {e}");
                Default::default()
            });
            inner.send(PlayerEvent::Probed {
                id,
                tags,
                duration_ms,
            });
        });
    if let Err(e) = spawned {
        log::warn!("tags: {e}");
    }
}

/// Play: the state said, and where it is if it was paused.
fn play(inner: &Arc<Inner>) {
    let mut g = inner.session.lock().unwrap();
    if let Some(s) = g.as_mut() {
        let was = s.sh.playing.load(Ordering::Relaxed);
        s.play();
        if !was {
            inner.progress(s, false);
            if let Some((behind, _)) = s.timeshift_status().filter(|t| t.0 > 0) {
                log::info!("live: plays {:.1} s behind live", behind as f64 / 1000.0);
            }
        }
        inner.timeshift(s);
        drop(g);
        inner.send(PlayerEvent::State {
            state: PlaybackState::Playing,
        });
    }
}

/// Pause (not a live channel that can't be): the state and where it is
/// said.
fn pause(inner: &Arc<Inner>) {
    let mut g = inner.session.lock().unwrap();
    if let Some(s) = g.as_mut() {
        if !s.can_pause() {
            log::info!("live: this channel can't be paused");
            return;
        }
        let was = s.sh.playing.load(Ordering::Relaxed);
        s.pause();
        let p = s.position_ms();
        if was {
            inner.progress(s, true);
        }
        inner.timeshift(s);
        drop(g);
        inner.send(PlayerEvent::State {
            state: PlaybackState::Paused,
        });
        inner.send(PlayerEvent::Position { position_ms: p });
    }
}

/// Switch to audio track `index`.
fn select_audio(inner: &Arc<Inner>, index: usize) {
    // A custom input's source is opened here, before anything
    // is held: its server may be slow, and neither the decode
    // thread nor the session should wait on it.
    let source = inner
        .session
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|s| s.audio_source(index));
    let opened =
        source.map(|(spec, closed)| (pipeline::open_audio(&spec, &closed), closed));
    let mut g = inner.session.lock().unwrap();
    let Some(s) = g.as_mut() else { return };
    match opened {
        // Another title meanwhile: what was opened isn't its.
        Some((_, closed)) if closed() => {}
        Some((media, _)) => s.select(TrackReq::Audio(index, Some(media))),
        None => s.select(TrackReq::Audio(index, None)),
    }
}

/// The volume the shell sent for `output`, when its samples are scaled
/// here.
fn set_volume(inner: &Arc<Inner>, output: String, percent: u32) {
    if let Some(s) = inner.session.lock().unwrap().as_ref() {
        let ours =
            s.sh.output
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|o| o.id == output && o.software_volume);
        if ours {
            *s.sh.sent_volume.lock().unwrap() = Some(SentVolume {
                output,
                percent,
                at: std::time::Instant::now(),
            });
            s.sh.set_volume(Some(percent));
        }
    }
}

fn open(
    inner: &Arc<Inner>,
    titles: &Arc<AtomicU64>,
    title: u64,
    input: PlayerInput,
    start_ms: u64,
    id: u64,
    muted: bool,
) {
    let uri = input.uri();
    let closed: Cancel = {
        let titles = titles.clone();
        Arc::new(move || titles.load(Ordering::SeqCst) != title)
    };
    *inner.session.lock().unwrap() = None; // stops the previous title
    *inner.preload.lock().unwrap() = None;
    *inner.progress_at.lock().unwrap() = None;
    inner.send(PlayerEvent::State {
        state: PlaybackState::Opening,
    });
    let emit = inner.emit.clone();
    match Session::open_muted(&input, closed.clone(), emit, muted) {
        Ok(mut s) => {
            s.title = id;
            s.sh.title.store(id, Ordering::Relaxed);
            let i = &s.info;
            log::info!(
                "opened {} ({}x{}, {:.3} fps, {} ms, {:?}, video {}, audio {:?})",
                i.title,
                i.width,
                i.height,
                i.frame_rate(),
                i.duration_ms,
                i.dynamic_range,
                if i.decoder.is_empty() {
                    "none"
                } else {
                    &i.decoder
                },
                i.audio_tracks.first().map(|t| (&t.codec, t.channels))
            );
            *s.sh.out_size.lock().unwrap() = *inner.out_size.lock().unwrap();
            let info = s.info.clone();
            let (audio, subtitle) = s.selected;
            *inner.session.lock().unwrap() = Some(s);
            inner.send(PlayerEvent::Opened {
                info: info.clone(),
                title: id,
            });
            inner.send(PlayerEvent::Tracks { audio, subtitle });
            inner.send(PlayerEvent::State {
                state: PlaybackState::Paused,
            });
            // From where the viewer stopped last time, before anything is
            // said about where it is or what the display does.
            let mut g = inner.session.lock().unwrap();
            let Some(s) = g.as_mut() else { return };
            if start_ms > 0 {
                s.seek(start_ms);
                inner.send(PlayerEvent::Position {
                    position_ms: s.position_ms(),
                });
            }
            let policy = match matte_policy::DisplayPolicy::load() {
                Ok(p) => Some(p),
                Err(e) => {
                    log::error!("display: {e}; no refresh rate matching");
                    None
                }
            };
            let settings = crate::display::Settings::from(matte_settings::Reader::new().get());
            let plan = crate::display::plan(
                &info,
                inner.caps.lock().unwrap().as_ref(),
                policy.as_ref(),
                settings,
            );
            inner.progress(s, true);
            inner.timeshift(s);
            drop(g);
            // The display is switched before it plays: TVs blank while they
            // resync.
            inner.send(PlayerEvent::DisplayPlan { plan, title: id });
        }
        Err(_) if closed() => log::info!("closed while opening {uri}"),
        Err(message) => {
            log::warn!("cannot open {uri}: {message}");
            inner.send(PlayerEvent::State {
                state: PlaybackState::Idle,
            });
            inner.send(cant_play(&message, id));
        }
    }
}
