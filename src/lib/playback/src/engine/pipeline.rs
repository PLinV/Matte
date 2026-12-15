//! What the decode loop reads from: one container (`PlayerInput::Container`)
//! or several sources put together by the consumer
//! (`PlayerInput::Custom`), on one timeline.
//!
//! A `Pipeline` has the methods of a `matte_av::Media` that the decode loop
//! uses, so the loop doesn't know which it has. A container is one `Media`
//! and everything goes to it. A custom input is up to two: the video source
//! (which also draws the subtitles) and the source of the audio track in
//! use; the other audio sources are only probed to be listed (all at once),
//! and opened again when they are chosen. The sources are read in turn,
//! whichever is behind, and their times are shifted by the consumer's
//! offsets.
//!
//! Nothing here waits on a server while the decode thread needs it: a
//! subtitle from a server that `SetSubtitles` adds is fetched on its own
//! thread and read into the video source once it is in
//! (`poll_subtitles`), and the source of a chosen audio track can be opened
//! by the caller beforehand (`select_audio`).

use super::*;
use matte_av::{Info, OpenOptions, SubtitleOptions, Track as AvTrack};
use matte_ipc::app::SubtitleChoice;

/// Raw video can only seek by starting over from its first frame. A target
/// at most this far behind where it was read to (a track switch: the
/// current position, with the frames ahead of it in the ring), or ahead of
/// it, is reached by reading on instead: the picture holds on its last
/// frame until the clock gets there.
const RAW_SLACK_US: i64 = 2_000_000;

/// The most a subtitle source may weigh: it is read whole into memory.
const SUBTITLE_MAX_BYTES: u64 = 16 << 20;

/// What a path given by the consumer may make FFmpeg open: files only (a
/// playlist can't name a URL or a device).
const LOCAL_PROTOCOLS: &str = "file";

/// One source being read.
struct Part {
    media: Media,
    /// Added to its times (µs).
    offset_us: i64,
    /// Nothing more to read.
    done: bool,
    /// Time of the last frame it gave (µs, on the timeline), to read the
    /// one behind next.
    last_us: i64,
    /// Raw video: a seek starts over (see `RAW_SLACK_US`).
    no_timestamps: bool,
}

impl Part {
    fn new(media: Media, offset_us: i64) -> Self {
        let no_timestamps = media.no_timestamps();
        Self {
            media,
            offset_us,
            done: false,
            last_us: 0,
            no_timestamps,
        }
    }
}

/// Where a subtitle of the consumer's is.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SubState {
    /// Read into the video source, under this id.
    Ready(usize),
    /// Being fetched from its server (the fetch's token): not listed yet.
    Loading(u64),
}

/// A subtitle of the consumer's.
struct SubEntry {
    spec: SubtitleSpec,
    state: SubState,
}

impl SubEntry {
    /// The id the video source gave it, once read.
    fn id(&self) -> Option<usize> {
        match self.state {
            SubState::Ready(id) => Some(id),
            SubState::Loading(_) => None,
        }
    }
}

/// Fetches that ended: (token, the bytes or why not).
type Fetched = Arc<Mutex<Vec<(u64, Result<Vec<u8>, String>)>>>;

/// What the consumer said, and what is known of it.
struct Custom {
    input: CustomInput,
    closed: Cancel,
    /// Each audio source as a track (what was probed, with what the
    /// consumer said on top).
    audio: Vec<AvTrack>,
    audio_sel: Option<usize>,
    subs: Vec<SubEntry>,
    /// The subtitle list as last told: (id, default).
    told: Vec<(usize, bool)>,
    /// Subtitles fetched from servers, waiting to be read in.
    fetched: Fetched,
    next_token: u64,
}

pub(super) struct Pipeline {
    parts: Vec<Part>,
    video: Option<usize>,
    audio: Option<usize>,
    custom: Option<Custom>,
    /// The subtitle list changed since `take_subtitles` was last called.
    subtitles_changed: bool,
}

/// A source opened as the consumer says. `video` and `audio`: use that
/// stream of it.
fn open_part(
    spec: &SourceSpec,
    closed: &Cancel,
    video: bool,
    audio: bool,
) -> Result<Media, String> {
    let o = OpenOptions {
        hwaccel: video,
        format: spec.format.clone(),
        frame_rate: spec.frame_rate,
        video,
        audio,
        protocols: Some(LOCAL_PROTOCOLS.into()),
        software_video: if video {
            software_video()
        } else {
            matte_av::SoftwareVideo::Allowed
        },
    };
    if is_remote(&spec.uri) {
        let stream = Stream::open(&spec.uri, spec.headers.clone(), closed.clone())?;
        Media::open_source_with(
            Box::new(Remote {
                stream,
                error: None,
            }),
            &o,
        )
    } else {
        Media::open_with(spec.uri.strip_prefix("file://").unwrap_or(&spec.uri), &o)
    }
}

/// The source of an audio track of a custom input, opened as it is when it
/// is chosen: done by the caller before `select_audio`, so a server that
/// is slow to answer doesn't hold up the decode thread.
pub(super) fn open_audio(spec: &SourceSpec, closed: &Cancel) -> Result<Media, String> {
    open_part(spec, closed, false, true)
}

fn offset_us(spec: &SourceSpec) -> i64 {
    spec.offset_ms * 1000
}

/// What identifies a subtitle that `SetSubtitles` keeps or replaces: all
/// that was read into the video source for it.
fn same_subtitle(a: &SubtitleSpec, b: &SubtitleSpec) -> bool {
    (
        &a.source.uri,
        &a.source.format,
        a.source.offset_ms,
        &a.language,
        &a.title,
        a.forced,
        a.hearing_impaired,
    ) == (
        &b.source.uri,
        &b.source.format,
        b.source.offset_ms,
        &b.language,
        &b.title,
        b.forced,
        b.hearing_impaired,
    )
}

/// The id of the audio stream `stream` of the file among `tracks`: a stream
/// of the source itself, not a subtitle nor a file added to it.
fn audio_stream_in(tracks: &[AvTrack], stream: u32) -> Option<usize> {
    tracks
        .iter()
        .find(|t| t.audio && !t.external && t.id == stream as usize)
        .map(|t| t.id)
}

/// The subtitle track (an id of `tracks`) a title starts with, given what
/// the consumer asked and `auto`, the player's own pick (which is also what
/// a choice naming no track falls back to). `external` maps the place of a
/// subtitle of the consumer's to its id.
pub(super) fn start_subtitle(
    choice: SubtitleChoice,
    tracks: &[AvTrack],
    external: impl Fn(usize) -> Option<usize>,
    auto: Option<usize>,
) -> Option<usize> {
    match choice {
        SubtitleChoice::Auto => auto,
        SubtitleChoice::Off => None,
        SubtitleChoice::Stream(n) => tracks
            .iter()
            .find(|t| !t.audio && !t.external && t.id == n as usize)
            .map(|t| t.id)
            .or(auto),
        SubtitleChoice::External(n) => external(n).or(auto),
    }
}

impl Pipeline {
    pub(super) fn container(media: Media) -> Self {
        let i = media.info();
        Self {
            parts: vec![Part::new(media, 0)],
            video: i.video.map(|_| 0),
            audio: Some(0),
            custom: None,
            subtitles_changed: false,
        }
    }

    /// Open what the consumer describes: the video, the first audio track
    /// (the default one), and the subtitles (all read before it returns,
    /// so the default one can start shown). The sources are opened at once,
    /// each on its own thread: each may be on a server. `closed`: the title
    /// was closed meanwhile, give up.
    pub(super) fn custom(input: CustomInput, closed: Cancel) -> Result<Self, String> {
        let (video_media, audio_media) = std::thread::scope(|scope| {
            let closed = &closed;
            let video = input
                .video
                .as_ref()
                .map(|v| scope.spawn(move || open_part(v, closed, true, false)));
            let audio: Vec<_> = input
                .audio
                .iter()
                .map(|a| scope.spawn(move || open_part(&a.source, closed, false, true)))
                .collect();
            let join = |h: std::thread::ScopedJoinHandle<'_, Result<Media, String>>| {
                h.join().unwrap_or_else(|_| Err("opening it failed".into()))
            };
            (
                video.map(join),
                audio.into_iter().map(join).collect::<Vec<_>>(),
            )
        });
        let mut parts = Vec::new();
        let mut video = None;
        if let (Some(v), Some(media)) = (&input.video, video_media) {
            let media = media?;
            if media.info().video.is_none() {
                return Err(format!("no video in {}", v.uri));
            }
            video = Some(parts.len());
            parts.push(Part::new(media, offset_us(v)));
        }
        // Every audio source is listed with its codec and channels; the one
        // that plays first stays open.
        let first = input
            .audio
            .iter()
            .position(|a| a.default)
            .or((!input.audio.is_empty()).then_some(0));
        let mut audio = None;
        let mut tracks = Vec::new();
        for (n, (spec, media)) in input.audio.iter().zip(audio_media).enumerate() {
            let media = match media {
                Ok(m) => Some(m),
                // The one that plays first must work; the others are listed
                // and fail when they are chosen.
                Err(e) if Some(n) == first => return Err(e),
                Err(e) => {
                    log::warn!("tracks: audio {}: {e}", spec.source.uri);
                    None
                }
            };
            tracks.push(audio_track(n, spec, media.as_ref().map(|m| m.info())));
            if Some(n) == first {
                audio = media.map(|m| {
                    parts.push(Part::new(m, offset_us(&spec.source)));
                    parts.len() - 1
                });
            }
        }
        if video.is_none() && audio.is_none() {
            return Err("nothing to play: no video and no audio".into());
        }
        let custom = Custom {
            input: input.clone(),
            closed,
            audio: tracks,
            audio_sel: first,
            subs: Vec::new(),
            told: Vec::new(),
            fetched: Arc::default(),
            next_token: 0,
        };
        let mut p = Self {
            parts,
            video,
            audio,
            custom: Some(custom),
            subtitles_changed: false,
        };
        p.apply_subtitles(&input.subtitles, true);
        p.subtitles_changed = false;
        Ok(p)
    }

    // ------------------------------------------------------------ tracks --

    /// The audio tracks, and the subtitles on offer: the video source's own
    /// and the consumer's that go with the audio in use (once read).
    ///
    /// The audio tracks' ids are their places in the consumer's list, the
    /// subtitles' are the video source's: two separate sets
    /// (`SelectAudio`, `SelectSubtitle`), which may share numbers.
    pub(super) fn tracks(&self) -> Vec<AvTrack> {
        let Some(c) = &self.custom else {
            return self.parts[0].media.tracks();
        };
        let mut out = c.audio.clone();
        let Some(v) = self.video else { return out };
        let all = self.parts[v].media.tracks();
        out.extend(all.iter().filter(|t| !t.audio && !t.external).cloned());
        for e in c.subs.iter().filter(|e| self.fits(&e.spec)) {
            let Some(id) = e.id() else { continue };
            if let Some(t) = all.iter().find(|t| t.id == id) {
                out.push(AvTrack {
                    default: e.spec.default,
                    ..t.clone()
                });
            }
        }
        out
    }

    /// The subtitle `spec` is listed with the audio in use.
    fn fits(&self, spec: &SubtitleSpec) -> bool {
        let Some(c) = &self.custom else { return true };
        spec.audio.is_empty() || c.audio_sel.is_some_and(|a| spec.audio.contains(&a))
    }

    /// The subtitle track the consumer marked `default` and that is on
    /// offer: it starts shown.
    pub(super) fn default_subtitle(&self) -> Option<usize> {
        let c = self.custom.as_ref()?;
        c.subs
            .iter()
            .filter(|e| e.spec.default && self.fits(&e.spec))
            .find_map(|e| e.id())
    }

    /// Play the file's audio stream `stream` (its index in the container)
    /// first, when the source playing sound has one: else nothing changes.
    /// Before the first decoded sample, so no seek is needed.
    pub(super) fn start_audio(&mut self, stream: u32) {
        let Some(a) = self.audio else { return };
        let media = &mut self.parts[a].media;
        let Some(id) = audio_stream_in(&media.tracks(), stream) else {
            log::warn!("tracks: no audio stream {stream}; the player's own pick plays");
            return;
        };
        if let Err(e) = media.select_audio(id) {
            log::warn!("tracks: audio stream {stream}: {e}");
        }
    }

    /// The id of the consumer's subtitle number `n` (`CustomInput::subtitles`)
    /// when it is read and fits the audio in use.
    pub(super) fn external_subtitle(&self, n: usize) -> Option<usize> {
        let c = self.custom.as_ref()?;
        let spec = c.input.subtitles.get(n)?;
        c.subs
            .iter()
            .filter(|e| same_subtitle(spec, &e.spec) && self.fits(&e.spec))
            .find_map(|e| e.id())
    }

    pub(super) fn selected(&self) -> (Option<usize>, Option<usize>) {
        match &self.custom {
            None => self.parts[0].media.selected(),
            Some(c) => (
                c.audio_sel,
                self.video.and_then(|v| self.parts[v].media.selected().1),
            ),
        }
    }

    /// Play audio track `id`. For a custom input, `opened` is its source
    /// opened beforehand (`open_audio`), so the decode thread doesn't wait
    /// on its server; None opens it here.
    pub(super) fn select_audio(
        &mut self,
        id: usize,
        opened: Option<Result<Media, String>>,
    ) -> Result<(), String> {
        let Some(c) = &self.custom else {
            return self.parts[0].media.select_audio(id);
        };
        let spec = c
            .input
            .audio
            .get(id)
            .ok_or_else(|| format!("no audio track {id}"))?;
        if c.audio_sel == Some(id) {
            return Ok(());
        }
        let media = match opened {
            Some(m) => m?,
            None => open_part(&spec.source, &c.closed, false, true)?,
        };
        let part = Part::new(media, offset_us(&spec.source));
        match self.audio {
            Some(a) => self.parts[a] = part,
            None => {
                self.parts.push(part);
                self.audio = Some(self.parts.len() - 1);
            }
        }
        self.custom.as_mut().unwrap().audio_sel = Some(id);
        // Its subtitles come with it.
        self.reconcile_subtitles();
        Ok(())
    }

    pub(super) fn select_subtitle(&mut self, id: Option<usize>) -> Result<(), String> {
        match self.video {
            Some(v) => self.parts[v].media.select_subtitle(id),
            None if id.is_none() => Ok(()),
            None => Err("no video to draw subtitles on".into()),
        }
    }

    /// The subtitle tracks are now `list` (a custom input): those no longer
    /// in it are taken away, the new ones are read, the others stay. One on
    /// a server is fetched on its own thread and listed once it is in
    /// (`poll_subtitles`): the decode thread doesn't wait for it.
    pub(super) fn set_subtitles(&mut self, list: &[SubtitleSpec]) {
        self.apply_subtitles(list, false);
    }

    /// `set_subtitles`; `wait`: fetch those on servers here, before
    /// returning (at open).
    fn apply_subtitles(&mut self, list: &[SubtitleSpec], wait: bool) {
        let (Some(v), Some(c)) = (self.video, self.custom.as_mut()) else {
            if !list.is_empty() {
                log::warn!("subtitles: nothing to draw them on, or not a custom input");
            }
            return;
        };
        c.input.subtitles = list.to_vec();
        let shift = subtitle_shift(&self.parts[v]);
        let media = &mut self.parts[v].media;
        // Gone: not in the new list as they were read (one still being
        // fetched is dropped when it comes in).
        c.subs.retain(|old| {
            let kept = list.iter().any(|s| same_subtitle(s, &old.spec));
            if let (false, Some(id)) = (kept, old.id()) {
                if let Err(e) = media.remove_subtitle(id) {
                    log::warn!("subtitles: can't remove {}: {e}", old.spec.source.uri);
                }
            }
            kept
        });
        // The others follow what is said now (which audio, shown at start),
        // in the new order; new ones are read.
        let mut now: Vec<SubEntry> = Vec::new();
        for s in list {
            if let Some(i) = c.subs.iter().position(|e| same_subtitle(s, &e.spec)) {
                let mut e = c.subs.remove(i);
                e.spec = s.clone();
                now.push(e);
                continue;
            }
            if is_remote(&s.source.uri) && !wait {
                let token = c.next_token;
                c.next_token += 1;
                let (source, closed, fetched) =
                    (s.source.clone(), c.closed.clone(), c.fetched.clone());
                let spawned =
                    std::thread::Builder::new()
                        .name("subtitles".into())
                        .spawn(move || {
                            let r = fetch(&source, &closed);
                            fetched.lock().unwrap().push((token, r));
                        });
                match spawned {
                    Ok(_) => now.push(SubEntry {
                        spec: s.clone(),
                        state: SubState::Loading(token),
                    }),
                    Err(e) => log::warn!("subtitles: {}: {e}", s.source.uri),
                }
                continue;
            }
            match add_subtitle(media, s, shift, &c.closed) {
                Ok(id) => now.push(SubEntry {
                    spec: s.clone(),
                    state: SubState::Ready(id),
                }),
                Err(e) => log::warn!("subtitles: {}: {e}", s.source.uri),
            }
        }
        c.subs = now;
        self.reconcile_subtitles();
    }

    /// Read in the subtitles fetched since the last call. Whether any came
    /// in (the list may have changed: see `take_subtitles`). Cheap when
    /// none did: the decode loop calls it all the time.
    pub(super) fn poll_subtitles(&mut self) -> bool {
        let (Some(v), Some(c)) = (self.video, self.custom.as_mut()) else {
            return false;
        };
        let done = std::mem::take(&mut *c.fetched.lock().unwrap());
        if done.is_empty() {
            return false;
        }
        let shift = subtitle_shift(&self.parts[v]);
        let media = &mut self.parts[v].media;
        for (token, r) in done {
            // Taken away while it was fetched: nothing to do.
            let Some(i) = c
                .subs
                .iter()
                .position(|e| e.state == SubState::Loading(token))
            else {
                continue;
            };
            let spec = &c.subs[i].spec;
            match r.and_then(|bytes| add_subtitle_bytes(media, spec, shift, bytes)) {
                Ok(id) => c.subs[i].state = SubState::Ready(id),
                Err(e) => {
                    log::warn!("subtitles: {}: {e}", spec.source.uri);
                    c.subs.remove(i);
                }
            }
        }
        self.reconcile_subtitles();
        true
    }

    /// Subtitles are still being fetched.
    #[cfg(test)]
    fn subtitles_loading(&self) -> bool {
        self.custom
            .as_ref()
            .is_some_and(|c| c.subs.iter().any(|e| e.id().is_none()))
    }

    /// The subtitle shown must still be on offer; the list is told again if
    /// it changed.
    fn reconcile_subtitles(&mut self) {
        let (Some(v), Some(c)) = (self.video, &self.custom) else {
            return;
        };
        let shown = self.parts[v].media.selected().1;
        let gone = shown.is_some_and(|id| {
            id >= matte_av::EXTERNAL
                && !c
                    .subs
                    .iter()
                    .any(|e| e.id() == Some(id) && self.fits(&e.spec))
        });
        if gone {
            if let Err(e) = self.parts[v].media.select_subtitle(None) {
                log::warn!("subtitles: {e}");
            }
        }
        let now: Vec<(usize, bool)> = self
            .tracks()
            .iter()
            .filter(|t| !t.audio)
            .map(|t| (t.id, t.default))
            .collect();
        let c = self.custom.as_mut().unwrap();
        if now != c.told {
            c.told = now;
            self.subtitles_changed = true;
        }
    }

    /// Track switches seek to where it is; raw video would start over from
    /// its first frame for one, so those that read nothing again (turning
    /// subtitles off, one read whole) don't seek it.
    pub(super) fn video_has_no_timestamps(&self) -> bool {
        self.video.is_some_and(|v| self.parts[v].no_timestamps)
    }

    /// The subtitle list, if it changed since this was last asked.
    pub(super) fn take_subtitles(&mut self) -> Option<Vec<AvTrack>> {
        std::mem::take(&mut self.subtitles_changed)
            .then(|| self.tracks().into_iter().filter(|t| !t.audio).collect())
    }

    // -------------------------------------------------------------- info --

    pub(super) fn info(&self) -> Info {
        let Some(c) = &self.custom else {
            return self.parts[0].media.info();
        };
        let mut i = match (self.video, self.audio) {
            (Some(v), _) => self.parts[v].media.info(),
            (None, Some(a)) => self.parts[a].media.info(),
            (None, None) => unreachable!("a custom input has video or audio"),
        };
        if let (Some(_), Some(a)) = (self.video, self.audio) {
            let ai = self.parts[a].media.info();
            let (vc, ac) = (i.details.container.clone(), ai.details.container.clone());
            i.details.container = if vc == ac { vc } else { format!("{vc} + {ac}") };
            i.audio = ai.audio;
            i.details.audio_profile = ai.details.audio_profile;
            i.details.audio_layout = ai.details.audio_layout;
            i.details.audio_sample_format = ai.details.audio_sample_format;
            i.details.audio_bitrate = ai.details.audio_bitrate;
            i.details.decode_errors += ai.details.decode_errors;
        }
        let tracks = self.tracks();
        i.details.audio_tracks = tracks.iter().filter(|t| t.audio).count() as u32;
        i.details.subtitle_tracks = tracks.iter().filter(|t| !t.audio).count() as u32;
        // The longest of the sources, each moved by its offset; else what
        // the consumer says.
        let ends = self
            .parts
            .iter()
            .filter_map(|p| p.media.info().duration_us.map(|d| d + p.offset_us));
        i.duration_us = ends
            .max()
            .or(c.input.duration_ms.map(|d| d as i64 * 1000))
            .filter(|d| *d > 0);
        i.title = c.input.title.clone().or(i.title);
        i
    }

    /// The source the sound comes from: its tags and cover art.
    pub(super) fn music(&self) -> &Media {
        &self.parts[self.audio.unwrap_or(0)].media
    }

    // ---------------------------------------------------------- reading --

    /// The next frame, from the source that is behind.
    pub(super) fn next_frame(&mut self) -> Result<Frame, String> {
        let live = self.custom.as_ref().is_some_and(|c| c.input.live);
        if self.parts.len() == 1 {
            // One source (a container, or a custom input with only video or
            // only sound): its offset still applies.
            let p = &mut self.parts[0];
            let shift = |t: Option<i64>| t.map(|t| t + p.offset_us);
            let frame = match p.media.next_frame() {
                Ok(f) => f,
                // A live producer's close can surface as an FFmpeg demux or
                // decoder error rather than EOF (streaming WAV on a FIFO).
                Err(e) if live => {
                    log::debug!("live input ended: {e}");
                    Frame::End
                }
                Err(e) => return Err(e),
            };
            return Ok(match frame {
                Frame::Video(t) => {
                    let t = shift(t);
                    p.last_us = t.unwrap_or(p.last_us);
                    Frame::Video(t)
                }
                Frame::Audio(t) => Frame::Audio(shift(t)),
                Frame::End => {
                    p.done = true;
                    Frame::End
                }
            });
        }
        loop {
            let Some(k) = (0..self.parts.len())
                .filter(|k| !self.parts[*k].done)
                .min_by_key(|k| self.parts[*k].last_us)
            else {
                return Ok(Frame::End);
            };
            let p = &mut self.parts[k];
            let frame = match p.media.next_frame() {
                Ok(f) => f,
                Err(e) if live => {
                    log::debug!("live input ended: {e}");
                    Frame::End
                }
                Err(e) => return Err(e),
            };
            let shift = |t: Option<i64>| t.map(|t| t + p.offset_us);
            match frame {
                Frame::End => p.done = true,
                Frame::Video(t) => {
                    let t = shift(t);
                    p.last_us = t.unwrap_or(p.last_us);
                    return Ok(Frame::Video(t));
                }
                Frame::Audio(t) => {
                    let t = shift(t);
                    p.last_us = t.unwrap_or(p.last_us);
                    return Ok(Frame::Audio(t));
                }
            }
        }
    }

    /// Every source goes to `us` (on the timeline). An audio source that
    /// can't (past its end) has nothing more to give. Raw video near or
    /// behind the target reads on to it rather than start over (see
    /// `RAW_SLACK_US`); the decode loop drops what comes before it.
    pub(super) fn seek(&mut self, us: i64) -> Result<(), String> {
        let video = self.video;
        let only = self.parts.len() == 1;
        for (k, p) in self.parts.iter_mut().enumerate() {
            if p.no_timestamps && !p.done && p.last_us > 0 && us >= p.last_us - RAW_SLACK_US {
                continue;
            }
            match p.media.seek((us - p.offset_us).max(0)) {
                Ok(()) => (p.done, p.last_us) = (false, us),
                Err(e) if Some(k) == video || only => return Err(e),
                Err(e) => {
                    log::info!("seek: nothing of a source here: {e}");
                    p.done = true;
                }
            }
        }
        Ok(())
    }

    /// A container read from byte `pos` of its source on (a live channel's
    /// time-shift buffer).
    pub(super) fn seek_byte(&mut self, pos: u64) -> Result<(), String> {
        match self.parts.as_mut_slice() {
            [p] => {
                p.media.seek_byte(pos)?;
                p.done = false;
                Ok(())
            }
            _ => Err("not a single stream".into()),
        }
    }

    // ------------------------------------------------------ video output --

    fn v(&mut self) -> Option<&mut Media> {
        self.video.map(|v| &mut self.parts[v].media)
    }

    fn a(&mut self) -> Option<&mut Media> {
        self.audio.map(|a| &mut self.parts[a].media)
    }

    pub(super) fn set_video_output(&mut self, w: u32, h: u32) {
        if let Some(m) = self.v() {
            m.set_video_output(w, h);
        }
    }

    pub(super) fn set_hdr_output(&mut self, t: Transfer) {
        if let Some(m) = self.v() {
            m.set_hdr_output(t);
        }
    }

    pub(super) fn set_shell_tone_map(&mut self, on: bool) {
        if let Some(m) = self.v() {
            m.set_shell_tone_map(on);
        }
    }

    pub(super) fn set_tone_mapping(&mut self, t: matte_av::ToneMapping) {
        if let Some(m) = self.v() {
            m.set_tone_mapping(t);
        }
    }

    pub(super) fn set_subtitle_font(&mut self, path: &str) {
        if let Some(m) = self.v() {
            m.set_subtitle_font(path);
        }
    }

    pub(super) fn set_subtitle_style(&mut self, s: &matte_av::SubtitleStyle) {
        if let Some(m) = self.v() {
            m.set_subtitle_style(s);
        }
    }

    /// The frame converted into `dst`; Some: left in Y'CbCr for the shell
    /// to tone-map (see [`matte_av::Media::video_for_shell`]).
    pub(super) fn video(
        &mut self,
        dst: &mut [u8],
        stride: usize,
    ) -> Result<Option<matte_av::ShellPixels>, String> {
        self.v().ok_or("no video")?.video_for_shell(dst, stride)
    }

    pub(super) fn video_plane(
        &mut self,
        hold: usize,
    ) -> Result<Result<matte_av::PlaneFrame, String>, String> {
        self.v().ok_or("no video")?.video_plane(hold)
    }

    pub(super) fn plane_surfaces(&mut self) -> (Vec<matte_av::Surface>, u64) {
        self.v().map_or((vec![], 0), |m| m.plane_surfaces())
    }

    pub(super) fn plane_release_one(&mut self, hold: usize) {
        if let Some(m) = self.v() {
            m.plane_release_one(hold);
        }
    }

    pub(super) fn plane_blocker(&mut self) -> Option<String> {
        self.v().and_then(|m| m.plane_blocker())
    }

    pub(super) fn subtitle_sig(&mut self) -> i64 {
        self.v().map_or(0, |m| m.subtitle_sig())
    }

    pub(super) fn draw_subtitles(&mut self, dst: &mut [u8], stride: usize) -> Option<(u32, u32)> {
        self.v().and_then(|m| m.draw_subtitles(dst, stride))
    }

    // ------------------------------------------------------ audio output --

    pub(super) fn audio(&mut self) -> Result<&[u8], String> {
        self.a().ok_or("no audio")?.audio()
    }

    pub(super) fn set_audio_output(
        &mut self,
        rate: u32,
        channels: u32,
        bits: u32,
    ) -> Result<u32, String> {
        self.a()
            .ok_or("no audio")?
            .set_audio_output(rate, channels, bits)
    }

    pub(super) fn set_passthrough(
        &mut self,
        mode: Option<&str>,
    ) -> Result<Option<(u32, u32)>, String> {
        match self.a() {
            Some(m) => m.set_passthrough(mode),
            None => Ok(None),
        }
    }
}

/// An audio source as a track: what it was probed to be, and what the
/// consumer says it is.
fn audio_track(n: usize, spec: &AudioSpec, probed: Option<Info>) -> AvTrack {
    let audio = probed.and_then(|i| i.audio);
    AvTrack {
        id: n,
        audio: true,
        codec: audio.as_ref().map(|a| a.0.clone()).unwrap_or_default(),
        language: spec
            .language
            .clone()
            .or(audio.as_ref().and_then(|a| a.3.clone())),
        title: spec.title.clone(),
        channels: audio.as_ref().map(|a| a.1),
        default: spec.default,
        forced: false,
        hearing_impaired: false,
        bitmap: false,
        external: false,
    }
}

/// What to add to a subtitle's times so the video source draws it right:
/// its times are on the timeline, the video source draws on its own (the
/// timeline minus the video's offset).
fn subtitle_shift(video: &Part) -> i64 {
    -video.offset_us
}

/// The options to read subtitle `s` with, `url` naming it.
fn subtitle_options<'a>(s: &'a SubtitleSpec, url: &'a str, shift_us: i64) -> SubtitleOptions<'a> {
    SubtitleOptions {
        url,
        format: s.source.format.as_deref(),
        offset_us: offset_us(&s.source) + shift_us,
        language: s.language.as_deref(),
        title: s.title.as_deref(),
        forced: s.forced,
        hearing_impaired: s.hearing_impaired,
    }
}

/// Read a subtitle source into the video source, here and now (a server's
/// is fetched first): the id of its track.
fn add_subtitle(
    media: &mut Media,
    s: &SubtitleSpec,
    shift_us: i64,
    closed: &Cancel,
) -> Result<usize, String> {
    if is_remote(&s.source.uri) {
        let bytes = fetch(&s.source, closed)?;
        return add_subtitle_bytes(media, s, shift_us, bytes);
    }
    let path = s
        .source
        .uri
        .strip_prefix("file://")
        .unwrap_or(&s.source.uri);
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > SUBTITLE_MAX_BYTES {
        return Err(too_big());
    }
    media.add_subtitle(subtitle_options(s, path, shift_us), None)
}

/// Read a subtitle source already fetched (`bytes`) into the video source.
fn add_subtitle_bytes(
    media: &mut Media,
    s: &SubtitleSpec,
    shift_us: i64,
    bytes: Vec<u8>,
) -> Result<usize, String> {
    let from = Box::new(Bytes(std::io::Cursor::new(bytes)));
    media.add_subtitle(subtitle_options(s, &s.source.uri, shift_us), Some(from))
}

fn too_big() -> String {
    format!("larger than {} MiB", SUBTITLE_MAX_BYTES >> 20)
}

/// The whole of a subtitle source on a server (`SUBTITLE_MAX_BYTES` at
/// most).
fn fetch(source: &SourceSpec, closed: &Cancel) -> Result<Vec<u8>, String> {
    let mut stream = Stream::open(&source.uri, source.headers.clone(), closed.clone())?;
    if stream.size().is_some_and(|n| n > SUBTITLE_MAX_BYTES) {
        return Err(too_big());
    }
    let mut out = Vec::new();
    let mut buf = vec![0u8; 64 << 10];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() as u64 > SUBTITLE_MAX_BYTES {
            return Err(too_big());
        }
    }
}

/// Bytes in memory, read as a source.
struct Bytes(std::io::Cursor<Vec<u8>>);

impl matte_av::Source for Bytes {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        std::io::Read::read(&mut self.0, buf).map_err(|e| e.to_string())
    }
    fn position(&self) -> u64 {
        self.0.position()
    }
    fn seek(&mut self, pos: u64) {
        self.0.set_position(pos)
    }
    fn size(&self) -> Option<u64> {
        Some(self.0.get_ref().len() as u64)
    }
    fn error(&self) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A file made by the ffmpeg CLI (`args` between the inputs and the
    /// output). None without it.
    fn make(name: &str, args: &[&str]) -> Option<String> {
        let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path: PathBuf = dir.join(name);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI: skipped");
        }
        ok.then(|| path.to_string_lossy().into_owned())
    }

    fn srt(name: &str, text: &str) -> String {
        let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!("1\n00:00:00,500 --> 00:00:02,500\n{text}\n\n"),
        )
        .unwrap();
        path.to_string_lossy().into_owned()
    }

    fn raw(uri: String, format: &str) -> SourceSpec {
        SourceSpec {
            format: Some(format.into()),
            frame_rate: Some((25, 1)),
            ..SourceSpec::new(uri)
        }
    }

    fn audio(uri: String, language: &str, default: bool) -> AudioSpec {
        AudioSpec {
            source: raw(uri, "ac3"),
            language: Some(language.into()),
            title: None,
            default,
        }
    }

    fn sub(uri: String, language: &str, audio: Vec<usize>) -> SubtitleSpec {
        SubtitleSpec {
            source: SourceSpec {
                format: Some("srt".into()),
                ..SourceSpec::new(uri)
            },
            language: Some(language.into()),
            title: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            audio,
        }
    }

    /// Video as raw HEVC, and two sounds as raw AC-3: made once, the tests
    /// run together.
    fn clips() -> Option<(String, String, String)> {
        static CLIPS: std::sync::OnceLock<Option<(String, String, String)>> =
            std::sync::OnceLock::new();
        CLIPS
            .get_or_init(|| {
                let v = make(
                    "v.hevc",
                    &[
                        "-f",
                        "lavfi",
                        "-i",
                        "testsrc2=size=320x240:rate=25:duration=3",
                        "-c:v",
                        "libx265",
                        "-f",
                        "hevc",
                    ],
                )?;
                let a1 = make(
                    "en.ac3",
                    &[
                        "-f",
                        "lavfi",
                        "-i",
                        "sine=frequency=440:duration=3",
                        "-f",
                        "ac3",
                    ],
                )?;
                let a2 = make(
                    "fr.ac3",
                    &[
                        "-f",
                        "lavfi",
                        "-i",
                        "sine=frequency=880:duration=3",
                        "-f",
                        "ac3",
                    ],
                )?;
                Some((v, a1, a2))
            })
            .clone()
    }

    fn input(v: &str, a1: &str, a2: &str, subs: Vec<SubtitleSpec>) -> CustomInput {
        CustomInput {
            title: Some("A film".into()),
            duration_ms: Some(3000),
            live: false,
            video: Some(raw(v.into(), "hevc")),
            audio: vec![
                audio(a1.into(), "eng", false),
                audio(a2.into(), "fra", false),
            ],
            subtitles: subs,
            start: Default::default(),
        }
    }

    #[test]
    fn separate_streams_play_on_one_timeline() {
        let Some((v, a1, a2)) = clips() else { return };
        let mut i = input(&v, &a1, &a2, vec![]);
        // The sound starts half a second late.
        i.audio[0].source.offset_ms = 500;
        let mut p = Pipeline::custom(i, Arc::new(|| false)).unwrap();
        let info = p.info();
        assert_eq!(info.video, Some((320, 240)));
        assert_eq!(info.title.as_deref(), Some("A film"));
        // Two sources, a duration none of them knows for the video: the
        // sound's (3 s + 0.5 s offset).
        assert!(
            info.duration_us
                .is_some_and(|d| (3_300_000..=3_700_000).contains(&d)),
            "{:?}",
            info.duration_us
        );
        let tracks = p.tracks();
        assert_eq!(
            tracks
                .iter()
                .filter(|t| t.audio)
                .map(|t| (t.id, t.codec.as_str(), t.language.as_deref()))
                .collect::<Vec<_>>(),
            [(0, "ac3", Some("eng")), (1, "ac3", Some("fra"))]
        );
        assert_eq!(p.selected().0, Some(0));
        p.set_video_output(320, 240);
        let (mut vf, mut af, mut first_audio, mut last_video) = (0, 0, None, -1);
        loop {
            match p.next_frame().unwrap() {
                Frame::Video(t) => {
                    let t = t.unwrap();
                    assert!(t > last_video, "video times go up: {t} after {last_video}");
                    last_video = t;
                    vf += 1;
                }
                Frame::Audio(t) => {
                    first_audio.get_or_insert(t.unwrap());
                    af += 1;
                }
                Frame::End => break,
            }
        }
        assert_eq!(vf, 75);
        assert!(af > 50);
        assert!(
            first_audio.is_some_and(|t| (450_000..=560_000).contains(&t)),
            "sound began at {first_audio:?}"
        );
        assert!(
            (2_900_000..=3_000_000).contains(&last_video),
            "{last_video}"
        );
        // Seeking puts both back: the video starts over (no timestamps), the
        // sound at the offset.
        p.seek(1_000_000).unwrap();
        let mut got = (false, false);
        while !(got.0 && got.1) {
            match p.next_frame().unwrap() {
                Frame::Video(Some(t)) if !got.0 => {
                    assert!(t < 100_000);
                    got.0 = true;
                }
                Frame::Audio(Some(t)) if !got.1 => {
                    assert!(
                        (900_000..=1_100_000).contains(&t),
                        "sound after the seek at {t}"
                    );
                    got.1 = true;
                }
                Frame::End => panic!("ended before both came"),
                _ => {}
            }
        }
    }

    #[test]
    fn each_audio_track_has_its_own_subtitles_that_change_live() {
        let Some((v, a1, a2)) = clips() else { return };
        let (en, fr, shared) = (
            srt("en.srt", "ENGLISH"),
            srt("fr.srt", "FRANCAIS"),
            srt("any.srt", "FOR ALL"),
        );
        let subs = vec![
            sub(en.clone(), "eng", vec![0]),
            sub(fr.clone(), "fra", vec![1]),
            sub(shared.clone(), "und", vec![]),
        ];
        let mut p =
            Pipeline::custom(input(&v, &a1, &a2, subs.clone()), Arc::new(|| false)).unwrap();
        let langs = |p: &Pipeline| {
            p.tracks()
                .iter()
                .filter(|t| !t.audio)
                .map(|t| t.language.clone().unwrap())
                .collect::<Vec<_>>()
        };
        // The English sound: its subtitles, and the ones for every sound.
        assert_eq!(langs(&p), ["eng", "und"]);
        assert!(
            p.take_subtitles().is_none(),
            "what is there at the start isn't a change"
        );
        let shown = p
            .tracks()
            .iter()
            .find(|t| !t.audio && t.language.as_deref() == Some("eng"))
            .unwrap()
            .id;
        p.select_subtitle(Some(shown)).unwrap();
        assert_eq!(p.selected().1, Some(shown));
        // The French sound: the list is another, and the one shown, which
        // doesn't go with it, goes off.
        p.select_audio(1, None).unwrap();
        assert_eq!(
            (langs(&p), p.selected()),
            (vec!["fra".to_string(), "und".to_string()], (Some(1), None))
        );
        let told = p.take_subtitles().expect("told");
        assert_eq!(told.len(), 2);
        assert!(p.take_subtitles().is_none(), "told once");
        // The list changes while it plays: one goes, one comes, one stays
        // (and keeps its id).
        let kept = p
            .tracks()
            .iter()
            .find(|t| !t.audio && t.language.as_deref() == Some("und"))
            .unwrap()
            .id;
        let de = sub(srt("de.srt", "DEUTSCH"), "deu", vec![1]);
        p.set_subtitles(&[subs[2].clone(), de]);
        assert_eq!(langs(&p), ["und", "deu"]);
        assert_eq!(
            p.tracks()
                .iter()
                .find(|t| !t.audio && t.language.as_deref() == Some("und"))
                .unwrap()
                .id,
            kept
        );
        assert_eq!(p.take_subtitles().map(|t| t.len()), Some(2));
        // The one that stays can be shown; taking it away turns it off.
        p.select_subtitle(Some(kept)).unwrap();
        p.set_subtitles(&[]);
        assert_eq!((langs(&p), p.selected().1), (vec![], None));
        assert!(p.take_subtitles().is_some());
        // A subtitle that can't be read isn't listed, the rest are.
        p.set_subtitles(&[
            sub("/nope/missing.srt".into(), "eng", vec![]),
            subs[2].clone(),
        ]);
        assert_eq!(langs(&p), ["und"]);
    }

    #[test]
    fn a_default_subtitle_of_the_consumer_starts_shown() {
        let Some((v, a1, a2)) = clips() else { return };
        let mut forced = sub(srt("f.srt", "SIGNS"), "eng", vec![0]);
        forced.default = true;
        let p = Pipeline::custom(input(&v, &a1, &a2, vec![forced]), Arc::new(|| false)).unwrap();
        let id = p
            .default_subtitle()
            .expect("the default one fits the first sound");
        assert!(p.tracks().iter().any(|t| t.id == id && t.default));
        // Not with the other sound.
        let mut p = p;
        p.select_audio(1, None).unwrap();
        assert_eq!(p.default_subtitle(), None);
    }

    #[test]
    fn sound_only_and_video_only_inputs_open() {
        let Some((v, a1, _)) = clips() else { return };
        let sound = CustomInput {
            audio: vec![audio(a1, "eng", false)],
            ..Default::default()
        };
        let p = Pipeline::custom(sound, Arc::new(|| false)).unwrap();
        assert_eq!((p.info().video, p.selected().0), (None, Some(0)));
        let picture = CustomInput {
            video: Some(raw(v, "hevc")),
            ..Default::default()
        };
        let p = Pipeline::custom(picture, Arc::new(|| false)).unwrap();
        assert_eq!(
            (p.info().video.is_some(), p.info().audio, p.selected().0),
            (true, None, None)
        );
        // Nothing, or something that isn't what it is said to be: refused.
        assert!(Pipeline::custom(CustomInput::default(), Arc::new(|| false)).is_err());
        let bad = CustomInput {
            audio: vec![audio("/nope/none.ac3".into(), "eng", false)],
            ..Default::default()
        };
        assert!(Pipeline::custom(bad, Arc::new(|| false)).is_err());
    }

    /// An app's audio stream (decision 0041): a WAV header then samples,
    /// written into a pipe as the app makes them, read as a sound-only
    /// custom input with no length. It opens on the header and a little
    /// sound, plays what comes, and ends when the app closes the pipe.
    #[test]
    fn an_apps_audio_stream_plays_from_a_pipe() {
        let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stream.wav");
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let p = path.clone();
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            let mut h = [0u8; 44];
            h[0..4].copy_from_slice(b"RIFF");
            h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
            h[8..16].copy_from_slice(b"WAVEfmt ");
            h[16..20].copy_from_slice(&16u32.to_le_bytes());
            h[20..22].copy_from_slice(&1u16.to_le_bytes());
            h[22..24].copy_from_slice(&2u16.to_le_bytes());
            h[24..28].copy_from_slice(&44_100u32.to_le_bytes());
            h[28..32].copy_from_slice(&176_400u32.to_le_bytes());
            h[32..34].copy_from_slice(&4u16.to_le_bytes());
            h[34..36].copy_from_slice(&16u16.to_le_bytes());
            h[36..40].copy_from_slice(b"data");
            h[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
            f.write_all(&h).unwrap();
            // One second, in pieces of 100 ms, as an app would.
            let piece = vec![0x10u8; 17_640];
            for _ in 0..10 {
                f.write_all(&piece).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let input = CustomInput {
            live: true,
            audio: vec![AudioSpec {
                source: SourceSpec {
                    format: Some("wav".into()),
                    ..SourceSpec::new(path.to_string_lossy())
                },
                language: None,
                title: None,
                default: true,
            }],
            ..Default::default()
        };
        let mut p = Pipeline::custom(input, Arc::new(|| false)).expect("opens");
        assert_eq!((p.info().video, p.selected().0), (None, Some(0)));
        assert_eq!(p.set_audio_output(44_100, 2, 16).unwrap(), 2);
        let (mut bytes, mut last) = (0usize, -1i64);
        loop {
            match p.next_frame().unwrap() {
                Frame::Audio(t) => {
                    if let Some(t) = t {
                        assert!(t > last, "times go up");
                        last = t;
                    }
                    bytes += p.audio().unwrap().len();
                }
                Frame::End => break,
                Frame::Video(_) => panic!("no video"),
            }
        }
        writer.join().unwrap();
        assert!(bytes > 0, "sound came through");
        assert!(
            (900_000..=1_000_000).contains(&last),
            "a second of it: last at {last}"
        );
    }

    /// An app-fed stream, as Cobalt's punch-out
    /// player writes it: VP9 in IVF and AAC in ADTS, each into a pipe of
    /// its own, in pieces. Both play, on one timeline, until the app closes
    /// the pipes.
    #[test]
    fn an_apps_video_stream_plays_from_two_pipes() {
        let Some(v) = make(
            "app.ivf",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=320x240:rate=25:duration=2",
                "-c:v",
                "libvpx-vp9",
                "-deadline",
                "realtime",
                "-f",
                "ivf",
            ],
        ) else {
            return;
        };
        let Some(a) = make(
            "app.aac",
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=2",
                "-c:a",
                "aac",
                "-f",
                "adts",
            ],
        ) else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
        let fifo = |name: &str, from: String| {
            let path = dir.join(name);
            let _ = std::fs::remove_file(&path);
            let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            let p = path.clone();
            let writer = std::thread::spawn(move || {
                use std::io::Write;
                let bytes = std::fs::read(from).unwrap();
                let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
                for piece in bytes.chunks(4096) {
                    if f.write_all(piece).is_err() {
                        return;
                    }
                }
            });
            (path.to_string_lossy().into_owned(), writer)
        };
        let (vp, vw) = fifo("app-video.ivf", v);
        let (ap, aw) = fifo("app-audio.aac", a);
        let input = CustomInput {
            live: true,
            video: Some(SourceSpec {
                format: Some("ivf".into()),
                ..SourceSpec::new(vp)
            }),
            audio: vec![AudioSpec {
                source: SourceSpec {
                    format: Some("aac".into()),
                    ..SourceSpec::new(ap)
                },
                language: None,
                title: None,
                default: true,
            }],
            ..Default::default()
        };
        let mut p = Pipeline::custom(input, Arc::new(|| false)).expect("opens");
        assert!(p.info().video.is_some(), "it has a picture");
        p.set_video_output(320, 240);
        p.set_audio_output(48_000, 2, 16).unwrap();
        let (mut frames, mut last_v, mut last_a, mut sound) = (0, -1i64, -1i64, 0usize);
        loop {
            match p.next_frame().unwrap() {
                Frame::Video(Some(t)) => {
                    assert!(t > last_v, "video times go up");
                    last_v = t;
                    frames += 1;
                }
                Frame::Audio(t) => {
                    if let Some(t) = t {
                        last_a = last_a.max(t);
                    }
                    sound += p.audio().unwrap().len();
                }
                Frame::End => break,
                _ => {}
            }
        }
        vw.join().unwrap();
        aw.join().unwrap();
        assert!(frames >= 45, "two seconds of pictures: {frames}");
        assert!(sound > 0, "sound came through");
        assert!(
            (1_800_000..=2_100_000).contains(&last_v) && (1_800_000..=2_100_000).contains(&last_a),
            "both reach two seconds: video {last_v}, sound {last_a}"
        );
    }

    /// The first video frame from here on: its time.
    fn next_video(p: &mut Pipeline) -> i64 {
        loop {
            match p.next_frame().unwrap() {
                Frame::Video(Some(t)) => return t,
                Frame::End => panic!("no more video"),
                _ => {}
            }
        }
    }

    #[test]
    fn raw_video_reads_on_to_a_target_near_where_it_is() {
        let Some((v, a1, a2)) = clips() else { return };
        let mut p = Pipeline::custom(input(&v, &a1, &a2, vec![]), Arc::new(|| false)).unwrap();
        p.set_video_output(320, 240);
        let mut last = 0;
        while last < 2_000_000 {
            last = next_video(&mut p);
        }
        // A track switch seeks to where it plays, a little behind what was
        // read (the ring): the video reads on rather than start over.
        p.seek(1_600_000).unwrap();
        let t = next_video(&mut p);
        assert!(t > last, "read on: {t} after {last}");
        // Further on too.
        p.seek(2_600_000).unwrap();
        assert!(next_video(&mut p) > t);
        // Further behind than RAW_SLACK_US: only starting over gets there.
        p.seek(0).unwrap();
        let back = next_video(&mut p);
        assert!(back < 100_000, "started over: {back}");
    }

    #[test]
    fn subtitles_follow_the_timeline_when_the_video_starts_late() {
        let Some(v) = make(
            "black.hevc",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=black:size=320x240:rate=25:duration=3",
                "-c:v",
                "libx265",
                "-f",
                "hevc",
            ],
        ) else {
            return;
        };
        // The cue is at 0.5-2.5 s on the timeline; the video starts at 1 s.
        let video = SourceSpec {
            offset_ms: 1000,
            ..raw(v, "hevc")
        };
        let input = CustomInput {
            video: Some(video),
            duration_ms: Some(4000),
            subtitles: vec![sub(srt("late.srt", "LATE VIDEO"), "eng", vec![])],
            ..Default::default()
        };
        let mut p = Pipeline::custom(input, Arc::new(|| false)).unwrap();
        let id = p.tracks().iter().find(|t| !t.audio).unwrap().id;
        p.select_subtitle(Some(id)).unwrap();
        let (w, h) = (320usize, 240usize);
        p.set_video_output(w as u32, h as u32);
        // Its only source, moved by its offset.
        let first = next_video(&mut p);
        assert!((1_000_000..1_050_000).contains(&first), "{first}");
        let mut lit = |at: i64| {
            while next_video(&mut p) < at {}
            let mut frame = vec![0u8; w * h * 4];
            p.video(&mut frame, w * 4).unwrap();
            frame
                .chunks(4)
                .filter(|px| px[0] > 200 && px[1] > 200 && px[2] > 200)
                .count()
        };
        // Shown from the video's start (1.2 s on the timeline), gone after
        // 2.5 s: not 1 s late, as the video source's own times would have it.
        assert!(lit(1_200_000) > 50, "shown at 1.2 s");
        assert_eq!(lit(2_800_000), 0, "gone at 2.8 s");
    }

    /// A server answering every request with `body`, after `delay`: its URL.
    fn serve(body: String, delay: Duration) -> String {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let body = body.clone();
                std::thread::spawn(move || {
                    let mut conn = conn;
                    let mut req = Vec::new();
                    let mut b = [0u8; 1024];
                    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                        match conn.read(&mut b) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => req.extend_from_slice(&b[..n]),
                        }
                    }
                    std::thread::sleep(delay);
                    let _ = write!(
                        conn,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        format!("http://{addr}/sub.srt")
    }

    #[test]
    fn a_subtitle_on_a_server_is_fetched_without_holding_up_the_decode_thread() {
        let Some((v, a1, a2)) = clips() else { return };
        let mut p = Pipeline::custom(input(&v, &a1, &a2, vec![]), Arc::new(|| false)).unwrap();
        let url = serve(
            "1\n00:00:00,500 --> 00:00:02,500\nFROM A SERVER\n\n".into(),
            Duration::from_millis(400),
        );
        let t = std::time::Instant::now();
        p.set_subtitles(&[sub(url.clone(), "deu", vec![])]);
        assert!(
            t.elapsed() < Duration::from_millis(300),
            "set_subtitles waited for the server"
        );
        // Not listed until it is in.
        assert!(p.subtitles_loading() && p.take_subtitles().is_none());
        let t = std::time::Instant::now();
        while !p.poll_subtitles() {
            assert!(t.elapsed() < Duration::from_secs(5), "never fetched");
            std::thread::sleep(Duration::from_millis(10));
        }
        let told = p.take_subtitles().expect("told once in");
        assert_eq!(
            told.iter()
                .map(|t| t.language.as_deref())
                .collect::<Vec<_>>(),
            [Some("deu")]
        );
        assert!(!p.subtitles_loading());
        // The same list again: kept, not fetched again.
        p.set_subtitles(&[sub(url.clone(), "deu", vec![])]);
        assert!(!p.subtitles_loading() && p.take_subtitles().is_none());
        // Taken away while it loads: dropped when it comes in.
        let slow = serve(
            "1\n00:00:01,000 --> 00:00:02,000\nX\n\n".into(),
            Duration::from_millis(200),
        );
        p.set_subtitles(&[sub(slow, "ita", vec![])]);
        p.set_subtitles(&[]);
        std::thread::sleep(Duration::from_millis(500));
        p.poll_subtitles();
        assert!(p.tracks().iter().all(|t| t.audio));
        // At open, a server's subtitle is read before it returns.
        let input = input(&v, &a1, &a2, vec![sub(url, "deu", vec![])]);
        let p = Pipeline::custom(input, Arc::new(|| false)).unwrap();
        assert_eq!(p.tracks().iter().filter(|t| !t.audio).count(), 1);
    }

    #[test]
    fn subtitle_sources_are_capped() {
        let Some((v, a1, a2)) = clips() else { return };
        let big =
            std::env::temp_dir().join(format!("matte-pipeline-big-{}.srt", std::process::id()));
        let f = std::fs::File::create(&big).unwrap();
        f.set_len(SUBTITLE_MAX_BYTES + 1).unwrap();
        let p = Pipeline::custom(
            input(
                &v,
                &a1,
                &a2,
                vec![sub(big.to_string_lossy().into_owned(), "eng", vec![])],
            ),
            Arc::new(|| false),
        )
        .unwrap();
        let _ = std::fs::remove_file(&big);
        assert!(p.tracks().iter().all(|t| t.audio), "too big: not read");
    }

    fn av(id: usize, audio: bool, external: bool) -> AvTrack {
        AvTrack {
            id,
            audio,
            codec: String::new(),
            language: None,
            title: None,
            channels: None,
            default: false,
            forced: false,
            hearing_impaired: false,
            bitmap: false,
            external,
        }
    }

    #[test]
    fn an_audio_stream_is_found_by_its_place_in_the_file() {
        // A file: video 0, audio 1 and 2, subtitle 3, a subtitle file 10000.
        let tracks = [
            av(1, true, false),
            av(2, true, false),
            av(3, false, false),
            av(10000, false, true),
        ];
        assert_eq!(audio_stream_in(&tracks, 2), Some(2));
        // Not an audio stream, not there, or not a stream of the file.
        assert_eq!(audio_stream_in(&tracks, 3), None);
        assert_eq!(audio_stream_in(&tracks, 0), None);
        assert_eq!(audio_stream_in(&tracks, 10000), None);
    }

    #[test]
    fn the_subtitles_a_title_starts_with_follow_the_choice() {
        let tracks = [av(1, true, false), av(3, false, false), av(4, false, false)];
        let ext = |n: usize| (n == 0).then_some(10000);
        let pick = |c| start_subtitle(c, &tracks, ext, Some(3));
        assert_eq!(pick(SubtitleChoice::Auto), Some(3));
        assert_eq!(pick(SubtitleChoice::Off), None);
        assert_eq!(pick(SubtitleChoice::Stream(4)), Some(4));
        assert_eq!(pick(SubtitleChoice::External(0)), Some(10000));
        // Naming no subtitle track: the player's own pick, not an error
        // (1 is audio).
        assert_eq!(pick(SubtitleChoice::Stream(9)), Some(3));
        assert_eq!(pick(SubtitleChoice::Stream(1)), Some(3));
        assert_eq!(pick(SubtitleChoice::External(5)), Some(3));
        assert_eq!(
            start_subtitle(SubtitleChoice::Stream(9), &tracks, ext, None),
            None
        );
    }
}
