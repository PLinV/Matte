//! What the player is asked to play: a container, a live stream, or an
//! input the consumer assembles from sources, and the tracks it starts
//! with.

use serde::{Deserialize, Serialize};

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
    /// The frame rate of raw video, which has no timestamps (default 25),
    /// or of video in a container that doesn't say it (IVF).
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
