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

mod subtitles;

use subtitles::same_subtitle;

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

/// What is read of an app's live sound before it plays: its header says all
/// there is to know. About 0.2 s of 44.1 kHz stereo.
const LIVE_WAV_PROBE: u32 = 32 << 10;

/// A source opened as the consumer says. `video` and `audio`: use that
/// stream of it.
fn open_part(
    spec: &SourceSpec,
    closed: &Cancel,
    video: bool,
    audio: bool,
) -> Result<Media, String> {
    let path = spec.uri.strip_prefix("file://").unwrap_or(&spec.uri);
    // What an app writes as it plays: its own sound (decision 0041), video.
    let pipe = !is_remote(&spec.uri) && Pipe::is_at(path);
    let live_wav = pipe && spec.format.as_deref() == Some("wav");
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
        probe_bytes: live_wav.then_some(LIVE_WAV_PROBE),
        plane_device: None,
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
    } else if pipe {
        Media::open_source_with(Box::new(Pipe::open(path, closed.clone())?), &o)
    } else {
        Media::open_with(path, &o)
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
        // With sidecar subtitles the shell names the same container for
        // both tracks. Share its demuxer, including its seek and read-ahead.
        // Match the whole spec (headers, timing and format included).
        let shared = matches!(input.audio.as_slice(), [a] if input.video.as_ref() == Some(&a.source));
        let (video_media, audio_media) = std::thread::scope(|scope| {
            let closed = &closed;
            let video = input
                .video
                .as_ref()
                .map(|v| scope.spawn(move || open_part(v, closed, true, shared)));
            let audio: Vec<_> = input
                .audio
                .iter()
                .filter(|_| !shared)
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
        if shared {
            let info = parts[0].media.info();
            if info.audio.is_some() {
                audio = video;
                tracks.push(audio_track(0, &input.audio[0], Some(info)));
            }
        }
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

    /// Track switches seek to where it is; raw video would start over from
    /// its first frame for one, so those that read nothing again (turning
    /// subtitles off, one read whole) don't seek it.
    pub(super) fn video_has_no_timestamps(&self) -> bool {
        self.video.is_some_and(|v| self.parts[v].no_timestamps)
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
        if let (Some(_), Some(a)) = (self.video, self.audio.filter(|&a| Some(a) != self.video)) {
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
                // Closing a live audio pipe (streaming WAV) can look like
                // an error. A failed video decoder must reach the app.
                Err(e) if live && self.video.is_none() => {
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
                // Treating a failed picture as EOF would let the sound
                // and the playback clock run on alone.
                Err(e) if live && self.video != Some(k) => {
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

    /// The frame converted into `dst`, and where the picture is in it;
    /// Some: left in Y'CbCr for the shell to tone-map (see
    /// [`matte_av::Media::video_for_shell`]).
    pub(super) fn video(
        &mut self,
        dst: &mut [u8],
        stride: usize,
    ) -> Result<((i32, i32, u32, u32), Option<matte_av::ShellPixels>), String> {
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

    pub(super) fn plane_needs_drain(&mut self) -> bool {
        self.v().is_some_and(|m| m.plane_needs_drain())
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

#[cfg(test)]
mod tests;
