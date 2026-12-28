//! What a [`Media`](crate::Media) says about a title and hands out: its
//! details, tracks, frames, and the options it opens with.

use crate::*;

/// Dynamic range of the video, from its transfer function.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Sdr,
    Pq,
    Hlg,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    /// None for streams without a known end (live).
    pub duration_us: Option<i64>,
    /// (width, height) of the video; None for audio only.
    pub video: Option<(u32, u32)>,
    pub fps: (u32, u32),
    pub transfer: Transfer,
    /// Decoded by the GPU.
    pub hw: bool,
    pub video_codec: String,
    /// (codec, channels, rate, language) of the audio.
    pub audio: Option<(String, u32, u32, Option<String>)>,
    pub title: Option<String>,
    /// HDR mastering metadata, if the container has some.
    pub mastering: Option<Mastering>,
    pub details: Details,
}

/// A decoder surface as a DMA-BUF (see [`Media::plane_surfaces`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surface {
    /// The DMA-BUF each plane is in, in this process (the same fd for
    /// planes sharing a buffer; -1 past `planes`).
    pub fds: [i32; 4],
    pub size: (u32, u32),
    /// DRM format (fourcc) and modifier.
    pub fourcc: u32,
    pub modifier: u64,
    pub planes: u32,
    pub offsets: [u32; 4],
    pub pitches: [u32; 4],
}

/// The YCbCr matrix of a picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum YcbcrEncoding {
    Bt601,
    Bt709,
    Bt2020,
}

/// Where a frame on a display plane goes: the picture (x, y, w, h) in
/// surface `surface`, onto (x, y, w, h) of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlaneFrame {
    pub surface: usize,
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    pub encoding: YcbcrEncoding,
    pub full_range: bool,
    /// HDR left for the shell to tone-map for an SDR screen
    /// ([`Media::set_shell_tone_map`]): its transfer, the curve, the
    /// content's peak (nits). None: show as it is.
    pub hdr: Option<(Transfer, ToneMapping, u32)>,
}

/// A frame [`Media::video_for_shell`] left in Y'CbCr for the shell to
/// convert and tone-map: XV30 (packed 10-bit 4:4:4: Cb in the low bits,
/// then Y, then Cr) at the screen's size, the picture at `dst` (x, y, w, h),
/// the bars black. Its subtitles aren't in it: they are a layer
/// ([`Media::subtitle_sig`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShellPixels {
    pub dst: (i32, i32, u32, u32),
    pub encoding: YcbcrEncoding,
    pub full_range: bool,
    /// Transfer, curve, the content's peak (nits).
    pub hdr: (Transfer, ToneMapping, u32),
}

/// What the player's information panel shows about the media and the
/// decoder. Strings are empty when unknown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Details {
    pub container: String,
    pub video_profile: String,
    /// As coded, e.g. "yuv420p10le".
    pub pixel_format: String,
    pub bit_depth: u32,
    pub primaries: String,
    pub transfer: String,
    pub range: String,
    /// Bits per second, if the file says.
    pub video_bitrate: Option<u64>,
    pub audio_bitrate: Option<u64>,
    pub bitrate: Option<u64>,
    pub audio_profile: String,
    pub audio_layout: String,
    pub audio_sample_format: String,
    pub audio_tracks: u32,
    pub subtitle_tracks: u32,
    /// Threads of the software decoder.
    pub decode_threads: u32,
    /// What decodes in hardware: the VA-API driver's description, or
    /// "V4L2 request API (hevc)" (the Raspberry Pis, decision 0045).
    pub hw_driver: String,
    /// What the decoder hands out ("vaapi", "drm_prime": frames in GPU
    /// memory) and, for those, their own format ("p010le", "rpi4_10").
    pub frame_format: String,
    pub frame_sw_format: String,
    pub frames_decoded: u64,
    pub gpu_frames: u64,
    /// How HDR frames are tone-mapped ("Natural · PQ peak 1000 nits"),
    /// once one was shown; empty for SDR.
    pub tone_map: String,
    /// Corrupt packets or frames the decoders skipped so far.
    pub decode_errors: u64,
    /// Bits a sample as the file has them (16, 24); 0 for lossy codecs.
    pub audio_bits: u32,
}

/// HDR mastering metadata as the container gives it (SMPTE ST 2086,
/// CTA-861.3); zero fields are unknown.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Mastering {
    /// CIE xy of the mastering display's red, green, blue, and white.
    pub primaries: [(f64, f64); 3],
    pub white: (f64, f64),
    pub max_nits: f64,
    pub min_nits: f64,
    pub max_cll: u32,
    pub max_fall: u32,
}

/// What is behind plain text subtitles (decision 0050).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubtitleBackground {
    /// A thin black outline, as subtitles always had.
    #[default]
    Outline,
    Shadow,
    /// A black box, the picture showing through.
    SemiTransparentBox,
    Box,
}

/// The viewer's look for text subtitles (decision 0050): the size for all
/// of them, the colour and background for plain text (not authored ASS);
/// and how bright every subtitle, pictures too, is in an HDR signal.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SubtitleStyle {
    pub scale: f32,
    pub rgb: [u8; 3],
    pub background: SubtitleBackground,
    /// Their white's light in an HDR signal, nits (203: BT.2408's
    /// reference white).
    pub hdr_white_nits: f32,
}

impl Default for SubtitleStyle {
    fn default() -> Self {
        Self {
            scale: 1.0,
            rgb: [0xFF; 3],
            background: SubtitleBackground::Outline,
            hdr_white_nits: 203.0,
        }
    }
}

/// Tone mapping curves for HDR video on an SDR screen (csrc/tonemap.c).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToneMapping {
    Natural = 0,
    Bright = 1,
    Filmic = 2,
    Reference = 3,
}

/// What `next` decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// A video frame with this presentation time (µs); take it with `video`.
    Video(Option<i64>),
    /// Audio; take it with `audio`.
    Audio(Option<i64>),
    End,
}

/// An open file or stream.
/// An audio or subtitle track.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    /// The stream's index, or a subtitle file's id (see `add_subtitle_file`).
    pub id: usize,
    pub audio: bool,
    pub codec: String,
    pub language: Option<String>,
    pub title: Option<String>,
    pub channels: Option<u32>,
    pub default: bool,
    pub forced: bool,
    pub hearing_impaired: bool,
    /// Picture subtitles (PGS, DVD, DVB).
    pub bitmap: bool,
    /// A subtitle file next to the video.
    pub external: bool,
}

/// The id of the first subtitle added to a title (`add_subtitle`): ids below
/// it are streams of the source.
pub const EXTERNAL: usize = 10000;

/// How a source is opened.
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// Decode video in hardware when it can: a V4L2 M2M decoder for the
    /// codecs [`set_m2m_codecs`] gives it (the Pi 3's), VA-API, or the
    /// Pis' V4L2 request decoders (DRM-PRIME frames).
    pub hwaccel: bool,
    /// The demuxer ("hevc", "ac3"), when the bytes don't say; None probes.
    pub format: Option<String>,
    /// The frame rate of raw video, which has no timestamps.
    pub frame_rate: Option<(u32, u32)>,
    /// Use the video / the audio of the source. Not using one leaves it to
    /// another source.
    pub video: bool,
    pub audio: bool,
    /// Opening a path: the protocols FFmpeg may use for it, comma-separated
    /// ("file": a playlist can't name a URL). None: FFmpeg's default.
    pub protocols: Option<String>,
    /// With `hwaccel`: video the CPU may decode when no hardware decoder
    /// takes it. Without, the CPU decodes everything.
    pub software_video: SoftwareVideo,
    /// Read at most this many bytes to learn what the streams are, for a
    /// source made in real time. None: FFmpeg's default, up to 5 s of sound.
    pub probe_bytes: Option<u32>,
    /// Override the KMS card node and video-plane DRM fourccs for
    /// software-decoded YUV planes (None: use [`plane_device`]).
    pub plane_device: Option<(String, Vec<u32>)>,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            hwaccel: false,
            format: None,
            frame_rate: None,
            video: true,
            audio: true,
            protocols: None,
            software_video: SoftwareVideo::Allowed,
            probe_bytes: None,
            plane_device: None,
        }
    }
}

/// A subtitle source for [`Media::add_subtitle`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SubtitleOptions<'a> {
    /// A path or URL; a name for `from` when the bytes come from a source.
    pub url: &'a str,
    pub format: Option<&'a str>,
    pub offset_us: i64,
    pub language: Option<&'a str>,
    pub title: Option<&'a str>,
    pub forced: bool,
    pub hearing_impaired: bool,
}

/// A title's bytes, when it isn't a file. Called from the thread that owns
/// the `Media`.
pub trait Source: Send {
    /// 0 at the end.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String>;
    fn position(&self) -> u64;
    fn seek(&mut self, pos: u64);
    fn size(&self) -> Option<u64>;
    /// Whether `seek` works: a pipe's bytes come once, in order.
    fn seekable(&self) -> bool {
        true
    }
    /// Why reading failed, if it did.
    fn error(&self) -> Option<String>;
    /// What it knows of the title that the container doesn't say.
    fn describe(&self) -> Described {
        Described::default()
    }
}

/// What a source knows of its title beyond its bytes: a disc's playlist
/// or IFO names the tracks' languages and the length, which its MPEG
/// streams don't carry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Described {
    pub duration_us: Option<i64>,
    /// (AVStream.id: an MPEG-TS PID, an MPEG-PS sub-stream; ISO 639 code).
    pub languages: Vec<(i32, String)>,
    /// DVD subpicture colours, 0xRRGGBB.
    pub dvd_palette: Option<[u32; 16]>,
}
