//! A title being played: its sources (files, HTTP, HLS, live with timeshift, discs) and the threads around them.

use super::*;

/// A title on a server, read by FFmpeg as if it were a file.
pub(super) struct Remote {
    pub(super) stream: Stream,
    pub(super) error: Option<String>,
}

impl matte_av::Source for Remote {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.stream.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.stream.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.stream.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        self.stream.size()
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

/// A live stream comes at its own pace: buffered this long before it
/// opens, so that frames aren't late from the start and a stall of the
/// network isn't one on screen (decision 0034).
pub(super) const LIVE_PREROLL: Duration = Duration::from_millis(2000);
/// The times of pictures this far from where they are read have jumped.
pub(super) const ANCHOR_JUMP_MS: f64 = 30_000.0;
/// A seek this close to live is one to live.
pub(super) const LIVE_SNAP_MS: f64 = 1000.0;
/// Paused longer than what is kept: it plays from this far after the
/// oldest part kept (or a quarter of it), so as not to be pushed again.
pub(super) const PUSHED_MARGIN_MS: f64 = 10_000.0;

/// Whether a live address answered an HLS playlist (`#EXTM3U`) rather
/// than the stream itself. Read from the start of what it sent, then back
/// there.
pub(super) fn answers_playlist(s: &mut Stream) -> Result<bool, String> {
    let mut head = [0u8; 16];
    let mut n = 0;
    while n < head.len() {
        match s.read(&mut head[n..])? {
            0 => break,
            k => n += k,
        }
    }
    // Back to the start: it is within the buffer.
    s.seek(0);
    Ok(matte_http::hls::is_playlist(&head[..n]))
}

/// An HLS playlist's segments, as one stream (decision 0034), and the
/// buffer they go into.
/// `read`: its playlists, if they were read already.
pub(super) fn open_hls(
    uri: &str,
    read: Option<matte_http::hls::Fetched>,
    headers: &[(String, String)],
    closed: &Cancel,
    keep: timeshift::Config,
) -> Result<(Box<dyn matte_av::Source>, Arc<Timeshift>), String> {
    log::info!("live: HLS");
    let stream = match read {
        Some(read) => {
            matte_http::hls::Stream::open_read(read, headers.to_vec(), closed.clone(), keep)?
        }
        None => matte_http::hls::Stream::open(uri, headers.to_vec(), closed.clone(), keep)?,
    };
    let ts = stream.timeshift();
    Ok((
        Box::new(RemoteHls {
            stream,
            error: None,
        }),
        ts,
    ))
}

/// How a live channel is kept for pausing (`live.toml`): None if it
/// can't be paused (the policy says so, or there is no room).
pub(super) fn timeshift_config() -> Option<timeshift::Config> {
    use matte_policy::TimeshiftStore;
    let p = match matte_policy::LivePolicy::load() {
        Ok(p) => p.timeshift,
        Err(e) => {
            log::warn!("live: {e}; live TV can't be paused");
            return None;
        }
    };
    let max_age = Duration::from_secs(p.max_minutes * 60);
    let ram = || {
        let b = mem_available().and_then(|m| p.ram_bytes(m));
        if b.is_none() {
            log::warn!("live: too little memory to pause live TV");
        }
        Some(timeshift::Config {
            store: timeshift::Store::Ram,
            max_bytes: b?,
            max_age,
        })
    };
    match p.store {
        TimeshiftStore::Off => None,
        TimeshiftStore::Ram => ram(),
        TimeshiftStore::Disk => {
            let _ = std::fs::create_dir_all(&p.disk_dir);
            match free_bytes(&p.disk_dir).and_then(|f| p.disk_bytes(f)) {
                Some(b) => Some(timeshift::Config {
                    store: timeshift::Store::Disk(p.disk_dir.clone()),
                    max_bytes: b,
                    max_age,
                }),
                None => {
                    log::warn!(
                        "live: no room in {} to pause live TV; kept in memory",
                        p.disk_dir.display()
                    );
                    ram()
                }
            }
        }
    }
}

/// The memory the kernel says is available.
pub(super) fn mem_available() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let line = text.lines().find(|l| l.starts_with("MemAvailable:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb << 10)
}

/// The space free for us on `dir`'s partition.
pub(super) fn free_bytes(dir: &std::path::Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some(st.f_bavail as u64 * st.f_frsize as u64)
}

/// An HLS recording, as a file that can be sought in (decision 0034).
pub(super) struct RemoteVod {
    pub(super) vod: matte_http::vod::Vod,
    pub(super) error: Option<String>,
}

impl matte_av::Source for RemoteVod {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.vod.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.vod.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.vod.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        Some(self.vod.size())
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
    fn describe(&self) -> matte_av::Described {
        matte_av::Described {
            duration_us: Some(self.vod.duration_us()),
            ..Default::default()
        }
    }
}

pub(super) struct RemoteHls {
    pub(super) stream: matte_http::hls::Stream,
    pub(super) error: Option<String>,
}

impl matte_av::Source for RemoteHls {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.stream.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.stream.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.stream.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        None
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

/// Let a live stream buffer (its thread reads meanwhile), unless the
/// title is closed.
pub(super) fn live_preroll(closed: &Cancel) -> Result<(), String> {
    let until = std::time::Instant::now() + LIVE_PREROLL;
    while std::time::Instant::now() < until {
        if closed() {
            return Err("stopped".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub(super) fn is_remote(uri: &str) -> bool {
    uri.starts_with("http://") || uri.starts_with("https://")
}

/// A title of a DVD or Blu-ray (`dvd://…`, `bluray://…`): its cells or
/// clips one after the other, as FFmpeg reads a file. The disc's own
/// tables name the tracks' languages and the length.
pub(super) struct DiscTitle {
    pub(super) reader: matte_disc::Reader,
    pub(super) described: matte_av::Described,
    pub(super) error: Option<String>,
}

impl matte_av::Source for DiscTitle {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.reader.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.reader.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.reader.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        Some(self.reader.size())
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
    fn describe(&self) -> matte_av::Described {
        self.described.clone()
    }
}

pub(super) fn open_disc(at: &matte_disc::Location) -> Result<Media, String> {
    let disc = matte_disc::Disc::open(&at.root, at.kind)?;
    if disc.encrypted {
        return Err(format!(
            "This {} is copy-protected: Matte can't play it",
            at.kind.name()
        ));
    }
    let title = disc
        .titles
        .iter()
        .find(|t| t.id == at.title)
        .ok_or_else(|| format!("This {} has no title {}", at.kind.name(), at.title))?;
    let described = matte_av::Described {
        duration_us: (title.duration_ms > 0).then_some(title.duration_ms as i64 * 1000),
        languages: title
            .streams
            .iter()
            .filter_map(|s| Some((s.id, s.language.clone()?)))
            .collect(),
        dvd_palette: title.palette,
    };
    let reader = matte_disc::Reader::open(at)?;
    log::info!(
        "{}: {} title {}, {} bytes",
        at.root.display(),
        at.kind.name(),
        at.title,
        reader.size()
    );
    Media::open_source_with(
        Box::new(DiscTitle {
            reader,
            described,
            error: None,
        }),
        &matte_av::OpenOptions {
            hwaccel: true,
            format: Some(at.kind.format().into()),
            software_video: software_video(),
            ..Default::default()
        },
    )
}

/// An audio CD's track (`cdda://…`), as a WAV file.
pub(super) struct CdTrack {
    reader: matte_cdda::Reader,
    error: Option<String>,
}

impl matte_av::Source for CdTrack {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        let r = self.reader.read(buf);
        self.error = r.as_ref().err().cloned();
        r
    }
    fn position(&self) -> u64 {
        self.reader.position()
    }
    fn seek(&mut self, pos: u64) {
        self.error = None;
        self.reader.seek(pos);
    }
    fn size(&self) -> Option<u64> {
        Some(self.reader.size())
    }
    fn error(&self) -> Option<String> {
        self.error.clone()
    }
}

pub(super) fn open_cd(reader: matte_cdda::Reader) -> Result<Media, String> {
    Media::open_source_with(
        Box::new(CdTrack {
            reader,
            error: None,
        }),
        &matte_av::OpenOptions {
            format: Some("wav".into()),
            ..Default::default()
        },
    )
}

/// What the title opened from `uri` is. `live`: a stream made in real time.
pub(super) fn describe(media: &Pipeline, uri: &str, live: bool) -> Description {
    let remote = is_remote(uri);
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    let tracks = media.tracks();
    let i = media.info();
    // A live stream in fragmented MP4 tells how long the channel has been
    // on: no length all the same.
    let duration_us = i.duration_us.filter(|_| !live);
    let title = i
        .title
        .clone()
        .or_else(|| {
            std::path::Path::new(path)
                .file_stem()
                .filter(|_| !remote)
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Untitled".into());
    let (fps_num, fps_den) = i.fps;
    let decoder = if i.video.is_some() {
        format!(
            "{} ({})",
            i.video_codec,
            if i.hw { "GPU" } else { "software" }
        )
    } else {
        String::new()
    };
    // Music: what it is and its cover art. A live stream has none.
    let (tags, cover) = if i.video.is_none() && !live {
        let m = media.music();
        (
            matte_media::tags::parse(&m.tags()),
            music::Cover::of(m, (!remote).then(|| std::path::Path::new(path))),
        )
    } else {
        Default::default()
    };
    let info = MediaInfo {
        uri: uri.into(),
        title,
        duration_ms: duration_us.map(|d| d as u64 / 1000).unwrap_or(0),
        width: i.video.map(|v| v.0).unwrap_or(0),
        height: i.video.map(|v| v.1).unwrap_or(0),
        frame_rate_num: fps_num,
        frame_rate_den: fps_den.max(1),
        dynamic_range: match i.transfer {
            Transfer::Pq => DynamicRange::Hdr10,
            Transfer::Hlg => DynamicRange::Hlg,
            Transfer::Sdr => DynamicRange::Sdr,
        },
        mastering: i.mastering.map(|m| HdrMastering {
            primaries: m.primaries,
            white: m.white,
            max_nits: m.max_nits,
            min_nits: m.min_nits,
            max_cll: m.max_cll,
            max_fall: m.max_fall,
        }),
        audio_tracks: tracks.iter().filter(|t| t.audio).map(to_track).collect(),
        subtitle_tracks: tracks.iter().filter(|t| !t.audio).map(to_track).collect(),
        decoder,
        tags,
        sample_rate: i.audio.as_ref().map_or(0, |a| a.2),
        sample_bits: i.details.audio_bits,
        cover: cover.as_ref().map(|c| c.path().to_string_lossy().into()),
    };
    Description {
        title: 0,
        info,
        duration_us,
        selected: media.selected(),
        cover,
    }
}

/// Open music to follow on without a gap (`PlayerCommand::Preload`).
pub(super) fn open_next(
    input: &PlayerInput,
    title: u64,
    closed: Cancel,
) -> Result<NextTitle, String> {
    let PlayerInput::Container {
        uri,
        headers,
        live: false,
        ..
    } = input
    else {
        return Err("only containers follow without a gap".into());
    };
    let media = if matte_http::hls::is_playlist_url(uri) {
        return Err("a live stream".into());
    } else if is_remote(uri) {
        Media::open_source(
            Box::new(Remote {
                stream: Stream::open(uri, headers.clone(), closed)?,
                error: None,
            }),
            false,
        )?
    } else if let Some(at) = matte_cdda::Location::parse(uri) {
        open_cd(matte_cdda::Reader::open(&at)?)?
    } else {
        Media::open(uri.strip_prefix("file://").unwrap_or(uri), false)?
    };
    let media = Pipeline::container(media);
    let about = Description {
        title,
        ..describe(&media, uri, false)
    };
    if about.info.width > 0 {
        return Err("it has pictures".into());
    }
    Ok(NextTitle { media, about })
}

pub(super) struct Session {
    pub(super) sh: Arc<Shared>,
    pub(super) threads: Vec<JoinHandle<()>>,
    pub(super) info: MediaInfo,
    pub(super) duration_us: Option<i64>,
    /// The length of a recording still growing, as it grows (µs).
    pub(super) grows: Option<Arc<std::sync::atomic::AtomicI64>>,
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
        let remote = is_remote(uri);
        let path = uri.strip_prefix("file://").unwrap_or(uri);
        // HLS plays as live (from its first picture, seeking only in what
        // is kept), unless it is a recording.
        let mut live = matches!(input, PlayerInput::Container { live: true, .. });
        // How a live channel is kept: enough to be paused, unless it is a
        // preview or the policy says no (then a little, as any stream).
        let kept = keep.clone().unwrap_or_default();
        let mut timeshift = None;
        let mut grows = None;
        // Video decoded in hardware when it can, by the CPU when the
        // settings let it.
        let hwaccel = || matte_av::OpenOptions {
            hwaccel: true,
            software_video: software_video(),
            ..Default::default()
        };
        let mut media = match input {
            PlayerInput::Container { headers, .. } => {
                let media = if remote {
                    use matte_http::vod::{Opened, Vod};
                    let (vod, read) = if matte_http::hls::is_playlist_url(uri) && !live {
                        match Vod::open(uri, headers.clone(), closed.clone())? {
                            Opened::Recording(vod) => (Some(vod), None),
                            Opened::Other(read) => (None, Some(read)),
                        }
                    } else {
                        (None, None)
                    };
                    let source: Box<dyn matte_av::Source> = if let Some(vod) = vod {
                        grows = Some(vod.duration());
                        Box::new(RemoteVod {
                            vod: *vod,
                            error: None,
                        })
                    } else if matte_http::hls::is_playlist_url(uri) {
                        live = true;
                        let (source, ts) = open_hls(uri, read, headers, &closed, kept)?;
                        timeshift = Some(ts);
                        source
                    } else if live {
                        let mut s =
                            Stream::open_live(uri, headers.clone(), closed.clone(), kept.clone())?;
                        if answers_playlist(&mut s)? {
                            // A playlist at an address that doesn't say so.
                            drop(s);
                            let (source, ts) = open_hls(uri, None, headers, &closed, kept)?;
                            timeshift = Some(ts);
                            source
                        } else {
                            live_preroll(&closed)?;
                            timeshift = s.timeshift();
                            if let Some(ts) = &timeshift {
                                ts.set_lag(LIVE_PREROLL.as_millis() as f64);
                            }
                            Box::new(Remote {
                                stream: s,
                                error: None,
                            })
                        }
                    } else {
                        Box::new(Remote {
                            stream: Stream::open(uri, headers.clone(), closed.clone())?,
                            error: None,
                        })
                    };
                    Media::open_source_with(source, &hwaccel())?
                } else if let Some(at) = matte_disc::Location::parse(uri) {
                    open_disc(&at)?
                } else if let Some(at) = matte_cdda::Location::parse(uri) {
                    open_cd(matte_cdda::Reader::open(&at)?)?
                } else {
                    Media::open_with(path, &hwaccel())?
                };
                Pipeline::container(media)
            }
            PlayerInput::Custom(c) => Pipeline::custom(c.clone(), closed.clone())?,
        };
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
        if audio_format.channels > 0 {
            let sh = sh.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("sound".into())
                    .spawn(move || audio_loop(sh))
                    .unwrap(),
            );
        }
        Ok(Self {
            sh,
            threads,
            info,
            duration_us,
            grows,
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

    /// Its length (µs), as it grows if it does.
    pub(super) fn duration_us(&self) -> Option<i64> {
        let grown = self.grows.as_ref().map(|g| g.load(Ordering::Relaxed));
        match (self.duration_us, grown) {
            (Some(d), Some(g)) => Some(d.max(g)),
            (d, _) => d,
        }
    }

    pub(super) fn duration_ms(&self) -> u64 {
        match self.grows {
            Some(_) => self.duration_us().map_or(0, |d| d as u64 / 1000),
            None => self.info.duration_ms,
        }
    }

    pub(super) fn position_ms(&self) -> u64 {
        let base = self.sh.base_us.load(Ordering::Relaxed);
        let p = (self.sh.now_us() - base).max(0) as u64 / 1000;
        match self.duration_us() {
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
            TrackReq::Audio(..) | TrackReq::Output => false,
        };
        // Live: nothing to seek back to; the new track follows from what is
        // decoded next.
        let seek = !(self.no_timestamps && reads_nothing) && !self.sh.live;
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
        let to = match self.duration_us() {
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
        self.grows = None;
        self.selected = d.selected;
        self.title = d.title;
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

/// Video the CPU may decode (decision 0063), as the settings and the
/// board's policy say when a title opens.
pub(super) fn software_video() -> matte_av::SoftwareVideo {
    let mut settings = matte_settings::Reader::new();
    let s = settings.get();
    software_video_for(
        s.software_decoding,
        s.no_software_codecs.as_deref(),
        matte_policy::VideoDecoderPolicy::load(),
    )
}

/// What `mode` lets the CPU decode, with the viewer's list (`chosen`) and
/// the board's policy. A policy that can't be read lists nothing.
pub(super) fn software_video_for(
    mode: matte_settings::SoftwareDecoding,
    chosen: Option<&[String]>,
    policy: Result<matte_policy::VideoDecoderPolicy, matte_policy::PolicyError>,
) -> matte_av::SoftwareVideo {
    use matte_av::SoftwareVideo as V;
    use matte_settings::SoftwareDecoding as S;
    match mode {
        S::Allowed => V::Allowed,
        S::Disallowed => V::Refused,
        S::Partial => match policy {
            Ok(p) => match p.no_software_in_effect(chosen) {
                [] => V::Allowed,
                codecs => V::RefusedFor(codecs.to_vec()),
            },
            Err(e) => {
                log::warn!("video decoders: {e}; the CPU decodes any video");
                V::Allowed
            }
        },
    }
}

/// The event for a title that can't be played, `message` saying why; with
/// words for the viewer when they can do something about it: video the
/// CPU must not decode (decision 0063).
pub(super) fn cant_play(message: &str) -> PlayerEvent {
    PlayerEvent::Error {
        message: format!("Can't play this: {message}"),
        plain: matte_av::software_refused(message).map(software_refused_words),
    }
}

/// What the viewer reads when a video of `codec` (FFmpeg's name) isn't
/// played: no hardware decoder takes it, and the CPU must not decode it.
pub(super) fn software_refused_words(codec: &str) -> String {
    format!(
        "{} video can't be decoded in hardware here, and software decoding is off for it \
         (Settings > Display).",
        matte_policy::codec_label(codec)
    )
}

/// The viewer's look for subtitles, from the settings.
pub(super) fn subtitle_style(s: &matte_settings::Settings) -> matte_av::SubtitleStyle {
    use matte_av::SubtitleBackground as B;
    use matte_settings::SubtitleBackground as S;
    matte_av::SubtitleStyle {
        scale: s.subtitle_size.scale(),
        rgb: s.subtitle_colour.rgb(),
        background: match s.subtitle_background {
            S::Outline => B::Outline,
            S::Shadow => B::Shadow,
            S::SemiTransparent => B::SemiTransparentBox,
            S::Black => B::Box,
        },
        hdr_white_nits: s.subtitle_hdr_brightness.nits(),
    }
}

/// The font for text subtitles: the UI's (Inter), installed with the
/// player; `MATTE_FONT_DIR` in development.
pub(super) fn subtitle_font() -> Option<String> {
    let dir = std::env::var("MATTE_FONT_DIR").unwrap_or_else(|_| "/usr/share/matte/fonts".into());
    let f = std::path::Path::new(&dir).join("Inter-Variable.ttf");
    f.exists().then(|| f.to_string_lossy().into_owned())
}

/// Forced subtitles: flagged so, or named so (discs often only say it in
/// the title: "Sous-titres français forcés").
pub(super) fn is_forced(t: &matte_av::Track) -> bool {
    let title = t.title.as_deref().unwrap_or("").to_lowercase();
    t.forced
        || ["forced", "forcé", "forzad", "erzwungen", "forçad"]
            .iter()
            .any(|w| title.contains(w))
}

pub(super) fn to_track(t: &matte_av::Track) -> Track {
    Track {
        index: t.id,
        codec: t.codec.clone(),
        language: t.language.clone(),
        channels: t.channels,
        title: t.title.clone(),
        default: t.default,
        forced: is_forced(t),
        hearing_impaired: t.hearing_impaired,
        bitmap: t.bitmap,
    }
}
