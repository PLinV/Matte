//! The player service: commands, events and what it plays.

use serde::{Deserialize, Serialize};

mod input;
mod media;

pub use input::*;
pub use media::*;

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
    /// What decodes each codec on this box, for an app asking before it
    /// plays (decision 0067): answered with `PlayerEvent::Decoders`. A
    /// connection that only sends this opens no playback.
    Decoders,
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

/// What decodes a codec on this box (decision 0067): hardware, the CPU,
/// or both (the CPU then takes what the hardware doesn't). One at least.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodecDecoders {
    /// FFmpeg's name: "hevc", "eac3".
    pub codec: String,
    /// In the order the player tries them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hardware: Vec<HardwareDecoder>,
    pub software: bool,
}

/// Ask the player what decodes each codec (`PlayerCommand::Decoders`), on
/// a connection of its own that opens no playback: (video, audio). For the
/// shell's `dev.mattetv.player.v1.Decoders` and system apps.
pub fn ask_decoders(
    timeout: std::time::Duration,
) -> std::io::Result<(Vec<CodecDecoders>, Vec<CodecDecoders>)> {
    let mut c = crate::Connection::connect("player")?;
    c.set_read_timeout(Some(timeout))?;
    c.send(&PlayerCommand::Decoders)?;
    loop {
        match c.recv::<PlayerEvent>()? {
            Some(PlayerEvent::Decoders { video, audio }) => return Ok((video, audio)),
            Some(_) => continue,
            None => return Err(std::io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

/// A hardware decoder of a codec.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareDecoder {
    /// How the player reaches it: "VA-API", "V4L2 request", "V4L2 M2M".
    pub api: String,
    /// The codec's profiles it takes (dev.mattetv.player.v1.varlink names
    /// them); None: it doesn't say.
    #[serde(default)]
    pub profiles: Option<Vec<String>>,
    /// The largest coded picture it takes; None: it doesn't say.
    #[serde(default)]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub max_height: Option<u32>,
}

/// What the display can do, as the shell (which owns it) knows it. The
/// playback decides from this, and the user's settings it reads itself,
/// what the display should do for a video (`DisplayPlan`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DisplayCaps {
    /// Every mode the TV offers, and the one it is in.
    pub offered: Vec<crate::app::WireMode>,
    pub current: crate::app::WireMode,
    /// Preferred panel size from the connector, if declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<(u32, u32)>,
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
    /// The KMS card device driving the TV (`/dev/dri/card2`): where the
    /// player allocates linear DMA-BUFs for software-decoded YUV planes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card_node: Option<String>,
    /// DRM fourccs the display's video plane accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plane_formats: Vec<u32>,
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
    /// The answer to `Decoders`: the codecs a title may be in, each with
    /// what decodes it; a codec not listed doesn't play.
    Decoders {
        video: Vec<CodecDecoders>,
        audio: Vec<CodecDecoders>,
    },
    Error {
        message: String,
        /// What the viewer reads, when the player words it for them: a
        /// failure they can act on (decision 0062), shown whatever Show
        /// error details says. None: the shell's own words.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plain: Option<String>,
        /// `PlayerCommand::Open::title`: it may come once another title was
        /// asked for. 0: not known.
        #[serde(default)]
        title: u64,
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
