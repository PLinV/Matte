//! The player service: commands, events and what it plays.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PlayerCommand {
    /// Open media and stay paused on the first frame. Playback starts on
    /// `Play`, so the shell can switch display modes in between.
    /// `headers` go with every request when `uri` is http(s): credentials
    /// travel here, never in the URI (it is logged and shown).
    Open {
        input: PlayerInput,
        /// Where to start (ms): the playback seeks there before it reports
        /// `DisplayPlan` and `Progress`, so `Play` starts from it.
        #[serde(default, skip_serializing_if = "is_zero")]
        start_ms: u64,
        /// The consumer's id for this title, echoed in `Opened`,
        /// `DisplayPlan` and `Progress`: events of a title it already left
        /// (still on their way when it opened another) are told apart.
        #[serde(default, skip_serializing_if = "is_zero")]
        title: u64,
        /// No sound: none decoded, no device opened (live TV's preview,
        /// decision 0034).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        muted: bool,
    },
    /// A custom input's subtitle list is now this one (see `CustomInput`):
    /// tracks no longer listed go, new ones are read, the one shown stays if
    /// it is still listed (and still fits the audio in use). Answered with
    /// `PlayerEvent::Subtitles`. Without effect on a container.
    SetSubtitles {
        subtitles: Vec<SubtitleSpec>,
    },
    /// What the display can do, for `PlayerEvent::DisplayPlan`. Sent
    /// before `Open`, and again whenever it changes.
    DisplayCaps {
        caps: DisplayCaps,
    },
    /// The screen's size: video frames are scaled to it (letterboxed). Sent
    /// by the shell before `Play` and whenever the output mode changes.
    /// `signal`: what the TV gets. SDR: HDR video is tone-mapped into 8-bit
    /// BGRX frames. HDR10 or HLG: video in that transfer is sent as it is,
    /// in 10-bit frames (XRGB2101010, BT.2020).
    Output {
        width: u32,
        height: u32,
        #[serde(default)]
        signal: DynamicRange,
        /// The shell can show frames decoded on the GPU as they are (no
        /// copy), on a display plane or composed by its own GPU: the
        /// player then sends those.
        #[serde(default)]
        planes: bool,
        /// The shell composes GPU frames on its GPU and tone-maps HDR ones
        /// for an SDR screen there (decision 0044): HDR frames the
        /// decoder's GPU can't tone-map go to the shell as they are, and
        /// HDR made into pixels by the CPU (software decoding, frames
        /// copied out) goes in Y'CbCr for it to tone-map.
        #[serde(default)]
        gpu_compose: bool,
    },
    /// Music: what plays after this title, without a gap if both sound the
    /// same way to the output (`PlayerEvent::Next`); else, or if it can't
    /// be opened, the title ends as any other. Replaces the one given
    /// before; None: nothing does. Only containers, without pictures.
    Preload {
        input: Option<PlayerInput>,
        /// As `Open::title`.
        title: u64,
    },
    /// Music: look up online what isn't known of a piece, as far as the
    /// viewer's settings let: answered with `PlayerEvent::LookedUp`, once
    /// for each thing found. A newer one replaces it.
    LookUp {
        /// The consumer's, echoed.
        id: u64,
        uri: String,
        /// What is known of it.
        tags: MusicTags,
        has_cover: bool,
        /// 0: unknown.
        duration_ms: u64,
    },
    /// Read the tags of `uri` (a file) without playing it, for a list of
    /// what comes next: answered with `PlayerEvent::Probed`. What plays
    /// isn't disturbed.
    Probe {
        /// The consumer's, echoed.
        id: u64,
        uri: String,
    },
    Play,
    Pause,
    Seek {
        position_ms: u64,
    },
    /// Live TV that can be paused (`PlayerEvent::Timeshift`): play this far
    /// behind live, within what is kept; 0 (or near enough) is live.
    SeekLive {
        behind_ms: u64,
    },
    Stop,
    SelectAudio {
        index: usize,
    },
    SelectSubtitle {
        index: Option<usize>,
    },
    /// The volume of output `output` (an `AudioOutput::id`) is now
    /// `percent`: sent as the user moves it, ahead of the settings file
    /// that the player also follows.
    Volume {
        output: String,
        percent: u32,
    },
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

/// What to play: where it comes from, and who says what is in it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PlayerInput {
    /// A classic container (Matroska, MP4, MPEG-TS...), from wherever it
    /// comes (a file, an `http(s)` server, HLS): the file says what is in
    /// it, the tracks are its own. `headers` go with every request to a
    /// server: credentials travel here, never in the URI.
    Container {
        uri: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        headers: Vec<(String, String)>,
        /// A live stream (live TV, decision 0034): read as it comes, with
        /// no end and no seeking back further than what is buffered.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        live: bool,
        /// The tracks it starts with.
        #[serde(default, skip_serializing_if = "StartTracks::is_default")]
        start: StartTracks,
    },
    /// The consumer says where the video, each audio track and each
    /// subtitle track come from, and which is what.
    Custom(CustomInput),
}

impl PlayerInput {
    pub fn container(uri: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self::Container {
            uri: uri.into(),
            headers,
            live: false,
            start: StartTracks::default(),
        }
    }

    /// A live stream at `uri` (an endless MPEG-TS over HTTP).
    pub fn live(uri: impl Into<String>, headers: Vec<(String, String)>) -> Self {
        Self::Container {
            uri: uri.into(),
            headers,
            live: true,
            start: StartTracks::default(),
        }
    }

    /// The same, starting with these tracks.
    pub fn starting_with(mut self, tracks: StartTracks) -> Self {
        match &mut self {
            Self::Container { start, .. } => *start = tracks,
            Self::Custom(c) => c.start = tracks,
        }
        self
    }

    /// The tracks it starts with.
    pub fn start(&self) -> StartTracks {
        match self {
            Self::Container { start, .. } => *start,
            Self::Custom(c) => c.start,
        }
    }

    /// What names it in logs and in `MediaInfo::uri`.
    pub fn uri(&self) -> String {
        match self {
            Self::Container { uri, .. } => uri.clone(),
            Self::Custom(c) => c
                .video
                .as_ref()
                .or(c.audio.first().map(|a| &a.source))
                .map(|s| s.uri.clone())
                .unwrap_or_default(),
        }
    }
}

/// An input assembled by the consumer. Everything is on one timeline that
/// starts at 0: each source's own start is taken off, then its
/// `offset_ms` added. A source is a container or a raw stream.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CustomInput {
    /// The name of the title, if the sources don't carry one.
    #[serde(default)]
    pub title: Option<String>,
    /// Its length when no source knows it (raw video has none): without
    /// one, and without a source that knows, it is a stream.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Samples are made in real time. The player keeps a short sound queue
    /// so controls and new samples reach the output promptly.
    #[serde(default, skip_serializing_if = "is_false")]
    pub live: bool,
    /// The video: its first video stream. Without, sound only.
    #[serde(default)]
    pub video: Option<SourceSpec>,
    /// The audio tracks, in the order they are offered (the track's `index`
    /// is its place here; subtitle indices are a set of their own). The
    /// first one marked `default`, else the first, plays first.
    #[serde(default)]
    pub audio: Vec<AudioSpec>,
    /// The subtitle tracks, which `SetSubtitles` can change while it plays.
    #[serde(default)]
    pub subtitles: Vec<SubtitleSpec>,
    /// The tracks it starts with.
    #[serde(default, skip_serializing_if = "StartTracks::is_default")]
    pub start: StartTracks,
}

/// Which tracks a title starts with, when the consumer knows better than
/// the player's own pick. What names no track is ignored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartTracks {
    /// The audio stream of the file (its index in the container) to play
    /// first. For a custom input: of the source playing first, when the
    /// consumer gave no sound tracks of its own.
    #[serde(default)]
    pub audio_stream: Option<u32>,
    /// The subtitles shown from the start; `External` is a place in
    /// `CustomInput::subtitles`.
    #[serde(default)]
    pub subtitle: crate::app::SubtitleChoice,
}

impl StartTracks {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Where one stream comes from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceSpec {
    /// A path, a `file://` URI, or an `http(s)` URL. A path is only ever
    /// read as a file (a playlist in it can't name a URL).
    pub uri: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// What it is when the bytes don't say: "hevc", "h264", "ac3", "srt"
    /// (an FFmpeg demuxer name). Containers don't need it.
    #[serde(default)]
    pub format: Option<String>,
    /// Added to its times: the source starts this late (negative: early).
    #[serde(default)]
    pub offset_ms: i64,
    /// The frame rate of raw video, which has no timestamps (default 25).
    #[serde(default)]
    pub frame_rate: Option<(u32, u32)>,
}

impl SourceSpec {
    pub fn new(uri: impl Into<String>) -> Self {
        Self {
            uri: uri.into(),
            headers: vec![],
            format: None,
            offset_ms: 0,
            frame_rate: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSpec {
    pub source: SourceSpec,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SubtitleSpec {
    /// Text subtitles: SRT, ASS, WebVTT, or a container with such a stream.
    /// Read whole (16 MiB at most) when it is added; one on a server is
    /// fetched in the background and listed once it is in.
    pub source: SourceSpec,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub forced: bool,
    #[serde(default)]
    pub hearing_impaired: bool,
    /// The audio tracks (`AudioSpec` places) it goes with: it is listed
    /// only while one of them plays. Empty: with all of them.
    #[serde(default)]
    pub audio: Vec<usize>,
}

/// What the display can do, as the shell (which owns it) knows it. The
/// playback decides from this, and the user's settings it reads itself,
/// what the display should do for a video (`DisplayPlan`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayCaps {
    /// Every mode the TV offers, and the one it is in.
    pub offered: Vec<crate::app::WireMode>,
    pub current: crate::app::WireMode,
    /// The VRR range usable now: declared by the TV and driven by the GPU.
    pub vrr: Option<(f64, f64)>,
    /// The TV declares a VRR range / the GPU can drive VRR (for the reason
    /// "Seamless only" does nothing).
    pub tv_vrr: bool,
    pub gpu_vrr: bool,
    /// What the TV takes.
    pub hdr_pq: bool,
    pub hdr_hlg: bool,
    /// Why the display can't be switched to HDR at all (the GPU, the
    /// driver), if it can't.
    #[serde(default)]
    pub hdr_unavailable: Option<String>,
    /// The render node of the GPU driving the TV (`/dev/dri/renderD129`):
    /// the one to decode on (decision 0044). None: the player's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_node: Option<String>,
}

/// What the display should do for the video that opened: decided by the
/// playback, done by the shell (which owns the display, decision 0002).
/// The playback waits for `Play`, so the TV is switched before sound starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DisplayPlan {
    /// Switch to this mode (the content's refresh rate).
    #[serde(default)]
    pub mode: Option<crate::app::WireMode>,
    /// Seamless matching: turn VRR on, each frame shown `repeat` times at
    /// about `refresh` Hz.
    #[serde(default)]
    pub vrr: Option<VrrPlan>,
    /// Switch the TV to this HDR signal; None: SDR (HDR video is
    /// tone-mapped).
    #[serde(default)]
    pub hdr: Option<HdrPlan>,
    /// Why nothing is switched for the rate ("None", "None (setting Off)").
    #[serde(default)]
    pub rate_note: String,
    /// Why HDR video is shown in SDR.
    #[serde(default)]
    pub signal_note: String,
    /// Seconds to stay in the playback mode once the video ends, for a queue
    /// of titles to blank the TV once.
    #[serde(default)]
    pub linger_secs: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VrrPlan {
    pub refresh: f64,
    pub repeat: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HdrPlan {
    /// `Hdr10` or `Hlg`: as the video is.
    pub signal: DynamicRange,
    /// "HDR10", "HLG".
    pub name: String,
    pub mastering: HdrMastering,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PlaybackState {
    Idle,
    Opening,
    Paused,
    Playing,
    Ended,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DynamicRange {
    #[default]
    Sdr,
    Hdr10,
    Hlg,
}

/// HDR mastering metadata (SMPTE ST 2086) and light levels (CTA-861.3).
/// Zero fields are unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct HdrMastering {
    /// CIE xy of the mastering display's red, green and blue, and white.
    pub primaries: [(f64, f64); 3],
    pub white: (f64, f64),
    /// The mastering display's peak and black, in nits.
    pub max_nits: f64,
    pub min_nits: f64,
    /// The content's brightest pixel and brightest frame average, in nits.
    pub max_cll: u32,
    pub max_fall: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Track {
    /// What `SelectAudio` / `SelectSubtitle` take.
    pub index: usize,
    pub codec: String,
    /// As the file says: an ISO 639 code ("eng", "fr"), if any.
    pub language: Option<String>,
    pub channels: Option<u32>,
    /// The file's own name for it ("Director's commentary").
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub default: bool,
    /// Only the foreign-language parts (signs, a character speaking
    /// another language).
    #[serde(default)]
    pub forced: bool,
    /// For the deaf and hard of hearing (SDH).
    #[serde(default)]
    pub hearing_impaired: bool,
    /// Picture subtitles (PGS, DVD, DVB).
    #[serde(default)]
    pub bitmap: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub uri: String,
    pub title: String,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    /// Exact frame rate as a rational, e.g. 24000/1001.
    pub frame_rate_num: u32,
    pub frame_rate_den: u32,
    pub dynamic_range: DynamicRange,
    /// HDR mastering metadata, if the file has some: what the TV is told
    /// when it is switched to HDR.
    #[serde(default)]
    pub mastering: Option<HdrMastering>,
    pub audio_tracks: Vec<Track>,
    pub subtitle_tracks: Vec<Track>,
    /// How the video is decoded, e.g. "h264 (GPU)" or "hevc (software)";
    /// empty without video.
    #[serde(default)]
    pub decoder: String,
    /// What a piece of music is, as its file says (empty for a video).
    #[serde(default)]
    pub tags: MusicTags,
    /// Its cover art: a picture file the shell can read (the file's own,
    /// copied out, or the one in its folder), there while the title is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cover: Option<String>,
    /// The sound as the file has it: its rate (Hz) and the bits of a
    /// sample (0: a lossy codec, which has none).
    #[serde(default)]
    pub sample_rate: u32,
    #[serde(default)]
    pub sample_bits: u32,
}

/// What a piece of music is: its file's tags (ID3, Vorbis comments, MP4...),
/// a CD's text, or what an app says. Empty: not said. Made from a file's
/// tags by `matte_media::tags`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MusicTags {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub artists: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album_artist: String,
    /// Its place on the disc, and how many there are.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_total: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_total: Option<u32>,
    /// As written: "1973", "1973-03-01".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub date: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub composer: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub isrc: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub lyrics: String,
    /// ReplayGain of the track and the album, as written ("-7.42 dB").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub track_gain: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub album_gain: String,
    /// Every other tag, under the file's own names.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other: Vec<(String, String)>,
}

impl MusicTags {
    /// The year of `date`, if it starts with one.
    pub fn year(&self) -> Option<&str> {
        self.date
            .get(..4)
            .filter(|y| y.bytes().all(|b| b.is_ascii_digit()))
    }
}

impl MediaInfo {
    pub fn frame_rate(&self) -> f64 {
        self.frame_rate_num as f64 / self.frame_rate_den.max(1) as f64
    }
}

/// Everything the player knows about what it plays and how: the player's
/// part of the information panel (the shell adds the display's).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PlaybackStats {
    /// e.g. "Matroska / WebM".
    pub container: String,
    pub bitrate_kbps: Option<u32>,
    pub video: Option<VideoStats>,
    pub audio: Option<AudioStats>,
    pub audio_tracks: u32,
    pub subtitle_tracks: u32,
    /// What the clock follows: "sound" (the audio device) or "system".
    pub clock: String,
    /// Position of the clock, for a sanity check against the picture.
    pub position_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoStats {
    /// "hevc", "h264", ...
    pub codec: String,
    /// "Main 10", "High", ...
    pub profile: String,
    pub width: u32,
    pub height: u32,
    pub frame_rate: f64,
    /// As coded, e.g. "yuv420p10le", and its bit depth.
    pub pixel_format: String,
    pub bit_depth: u32,
    /// Colour: primaries ("bt2020"), transfer ("smpte2084"), range.
    pub primaries: String,
    pub transfer: String,
    pub range: String,
    pub bitrate_kbps: Option<u32>,
    /// Decoded by the GPU (VA-API) rather than the CPU.
    pub gpu: bool,
    /// The VA-API driver ("Intel iHD driver ..."), and the kernel driver of
    /// the GPU ("i915"), when the GPU decodes.
    pub gpu_driver: String,
    pub kernel_driver: String,
    /// Software decoder threads.
    pub threads: u32,
    /// Format of decoded frames as copied out of the GPU ("p010le"), or as
    /// the software decoder makes them.
    pub frame_format: String,
    /// The size frames are scaled to (the screen).
    pub output_width: u32,
    pub output_height: u32,
    pub frames_decoded: u64,
    /// Frames decoded and waiting for their time.
    pub frames_queued: u32,
    /// Frames decoded too late to be shown: skipped before conversion (the
    /// conversion couldn't keep up), so sound keeps being fed.
    #[serde(default)]
    pub frames_skipped: u64,
    /// How HDR frames are tone-mapped for the SDR screen ("Natural · PQ
    /// peak 1000 nits"); empty for SDR video.
    #[serde(default)]
    pub tone_mapping: String,
    /// Frames go to the screen on a display plane as decoded (no copy,
    /// scaled and converted by the display), not converted by the CPU.
    #[serde(default)]
    pub plane: bool,
    /// Why they don't, when the shell could show them so ("subtitles are
    /// drawn into the picture"); empty otherwise.
    #[serde(default)]
    pub plane_note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioStats {
    pub codec: String,
    /// "DTS-HD MA", "LC", ...
    pub profile: String,
    pub channels: u32,
    /// "5.1(side)", "stereo", ...
    pub layout: String,
    pub sample_rate: u32,
    pub bitrate_kbps: Option<u32>,
    /// What reaches the device: decoded here to PCM with this many
    /// channels at this rate (passthrough isn't in this build).
    pub output_channels: u32,
    pub output_rate: u32,
    pub output_format: String,
    /// The ALSA device, e.g. "hw:0,3"; None without sound.
    pub device: Option<String>,
    /// Sound buffered in the device, and the device's lip-sync setting.
    pub device_delay_ms: u32,
    pub lipsync_ms: i32,
    /// Sound decoded and waiting.
    pub queued_ms: u32,
}

// Encoded and sent, never kept in bulk: the size gap is harmless.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum PlayerEvent {
    Opened {
        info: MediaInfo,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// The title given with `Preload` is heard from now on: it is the title
    /// that plays, as if it had been opened and played.
    Next {
        info: MediaInfo,
        /// `PlayerCommand::Preload::title`.
        title: u64,
    },
    /// The subtitle tracks on offer changed (`SetSubtitles`, or another
    /// audio track with subtitles of its own): the whole list, as
    /// `MediaInfo::subtitle_tracks` was.
    Subtitles {
        tracks: Vec<Track>,
    },
    /// What the display should do for this video, once it has opened (after
    /// `Opened`, before anything plays): the shell does it, sends `Output`
    /// with the signal it got, then `Play`. Sent for sound-only titles too
    /// (an empty plan).
    DisplayPlan {
        plan: DisplayPlan,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// Where it is, for whoever keeps the viewer's place: once it has
    /// opened (at `start_ms`), whenever it starts or pauses, and every 10 s
    /// while it plays.
    Progress {
        position_ms: u64,
        duration_ms: u64,
        paused: bool,
        /// `PlayerCommand::Open::title`.
        #[serde(default)]
        title: u64,
    },
    /// Video frames are in the ring at `path` (matte_media::video), at the
    /// size given by `Output`.
    Video {
        path: String,
        width: u32,
        height: u32,
    },
    /// A frame went into the ring while the media clock is stopped (a seek
    /// while paused, the first frame before playing): no time makes it
    /// due, so the shell is told to look.
    Frame,
    /// Something the user should know that doesn't stop playback.
    Notice {
        message: String,
    },
    /// What the player is doing, for the information panel. Sent every
    /// second while something is open.
    Stats {
        stats: PlaybackStats,
    },
    State {
        state: PlaybackState,
    },
    Position {
        position_ms: u64,
    },
    /// Something found for `LookUp`: what `tags` holds that wasn't known,
    /// and a cover.
    LookedUp {
        id: u64,
        tags: MusicTags,
        #[serde(default)]
        cover: Option<String>,
    },
    /// The answer to `Probe`: empty tags if the file can't be read.
    Probed {
        id: u64,
        tags: MusicTags,
        /// 0: unknown.
        duration_ms: u64,
    },
    Error {
        message: String,
        /// What the viewer reads, when the player words it for them: a
        /// failure they can act on (decision 0062), shown whatever Show
        /// error details says. None: the shell's own words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plain: Option<String>,
    },
    /// The tracks in use (`Track::index`); after `Opened` and after every
    /// change.
    Tracks {
        audio: Option<usize>,
        subtitle: Option<usize>,
    },
    /// Live TV that can be paused (decision 0034): how far behind live it
    /// plays (0: live) and how much is kept to move in (`SeekLive`), in ms.
    /// Sent when it opens, pauses, plays and seeks, and every second.
    /// Never sent for a channel that can't be paused.
    Timeshift {
        behind_ms: u64,
        window_ms: u64,
    },
}
