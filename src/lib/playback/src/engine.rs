//! The engine behind the Video Playback API (see `control`): decoding, the
//! clock and A/V sync, sound, subtitles.
//!
//! Decoding is FFmpeg behind `matte-av` (VA-API on the GPU when it can).
//! The playback owns the clock and the A/V sync:
//!
//! - the decode thread fills the video frame ring (`matte_media::video`,
//!   frames scaled to the screen, each with its time) and an audio queue;
//! - the audio thread writes to the active output's ALSA device and is the
//!   master clock: the media time heard now is what was written minus what
//!   the device still holds, shifted by the device's lip-sync delay;
//! - whoever shows the frames takes, at each refresh, the frame due by that
//!   clock.
//!
//! Decoded sound (not a passthrough bitstream) is scaled to the output's
//! volume as it is written, when the output gets PCM only (decision 0015).
//!
//! Without sound (no audio stream, no output) the clock is the system's.
//! Play starts from what is already decoded (no seek): the sound thread
//! starts the clock from the sound it writes. Where there is no sound yet
//! (it starts later than the picture, or ended before it), the system clock
//! runs until sound is due and takes over. A pause takes back from the
//! device what it hadn't played yet, and plays it first on resume, so sound
//! and picture carry on together.

mod control;
mod decode;
mod decoders;
mod describe;
mod music;
mod pipeline;
mod session;
mod settings;
mod sound;
mod source;
#[cfg(test)]
mod tests;

pub use control::Playback;
pub use decoders::decoders;
pub use decode::summary;
use decode::*;
use describe::*;
pub use music::remove_stale_covers;
use pipeline::Pipeline;
use session::*;
use settings::*;
use sound::*;
use source::*;

use matte_av::{Frame, Media, Pcm, Transfer};
use matte_http::stream::{Cancel, Stream};
use matte_http::timeshift::{self, Buffer as Timeshift};
use matte_ipc::*;
use matte_media::video::{
    mono_ns, ClockPoint, Encoding, Kind, PlaneFrame as RingPlaneFrame, Ring, SubtitleLayer,
    Surface as RingSurface, YuvPixels,
};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

/// Video frames buffered ahead, in memory: frames at the screen's size.
const RING_BUDGET_BYTES: usize = 160 << 20;
/// Audio decoded ahead of the device.
const AUDIO_AHEAD_US: i64 = 2_000_000;
/// A live app stream has no video clock to protect: keep enough for
/// scheduling jitter without making its controls feel seconds behind.
const LIVE_AUDIO_AHEAD_US: i64 = 250_000;
/// Decoded sound is queued in chunks of at least this long: some decoders
/// give tiny frames (TrueHD: 40 samples, 1200 a second), and each chunk
/// costs the sound thread locks, a write, a delay query and a clock update.
const MERGE_US: i64 = 20_000;
/// A piece further than this from where the chunk being gathered ends (a
/// jump in the timestamps) starts a new chunk.
const MERGE_GAP_US: i64 = 10_000;
/// Sound written to the device kept after it, at least as long as the
/// device can hold: a pause takes back what wasn't played yet.
const WRITTEN_KEEP_US: i64 = 600_000;
/// The shell saves the volume up to a second after sending it: its level
/// wins over the settings file's until the file agrees, for this long at
/// most.
const SENT_VOLUME_US: u64 = 5_000_000;

type Emit = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

fn audio_ahead_us(input: &PlayerInput) -> i64 {
    match input {
        PlayerInput::Custom(c) if c.live => LIVE_AUDIO_AHEAD_US,
        _ => AUDIO_AHEAD_US,
    }
}

struct AudioQueue {
    /// (generation, pts in µs, samples in the output format as bytes).
    chunks: VecDeque<(u64, i64, Vec<u8>)>,
    /// Microseconds queued.
    queued_us: i64,
}

/// The screen frames are made for: its size, the signal the TV gets (an
/// HDR one takes HDR frames as they are, 10-bit), and whether the shell can
/// show GPU frames on a display plane as they are.
/// The shell's screen: size, signal, whether it shows GPU frames as they
/// are, whether it tone-maps HDR ones for an SDR screen (decision 0044).
type OutSize = (u32, u32, DynamicRange, bool, bool);

/// Plane frames ahead of the screen. Each keeps a decoder surface in use,
/// and the decoder has room for 10 such (`extra_hw_frames` in tav.c): two
/// rings' worth during a switch, plus the frame being decoded.
const PLANE_SLOTS: usize = 4;
/// The frames held for a ring's plane slots are numbered from bank * 8, the
/// bank alternating with each new ring: the old ring's frames stay held
/// (the screen may still show one) until the new ring's slots are reused.
const HOLD_BANK: usize = 8;

/// What sound is decoded to and sent as.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct AudioFormat {
    rate: u32,
    channels: u32,
    /// 16, 24 or 32 (24 travels as S32).
    bits: u32,
    /// Passthrough: the track sent as it is ("ac3", "eac3", "dts",
    /// "dtshd-ma", "truehd"), in IEC 61937 bursts carried as 16-bit
    /// frames at `rate` on `channels`.
    passthrough: Option<&'static str>,
}

impl AudioFormat {
    fn frame_bytes(&self) -> usize {
        self.channels as usize * matte_av::sample_bytes(self.bits)
    }

    /// How long `bytes` of samples play, in µs.
    fn us(&self, bytes: usize) -> i64 {
        (bytes / self.frame_bytes().max(1)) as i64 * 1_000_000 / self.rate.max(1) as i64
    }

    /// What the information panel shows: "S16", "S32 (24-bit)",
    /// "IEC 61937 (TrueHD)".
    fn label(&self) -> String {
        if let Some(p) = self.passthrough {
            return format!("IEC 61937 ({})", passthrough_label(p));
        }
        match self.bits {
            16 => "S16".into(),
            b => format!("S32 ({b}-bit)"),
        }
    }
}

/// Where sound goes: the ALSA device and its lip-sync delay.
#[derive(Debug, Clone, PartialEq)]
struct Sink {
    pcm: String,
    delay_ms: i32,
}

struct Shared {
    send: Emit,
    /// The consumer's id for what plays (`PlayerCommand::Open::title`); 0
    /// until it is known.
    title: AtomicU64,
    /// The title was closed (`Stop`, another `Open`): reads fail from then
    /// on, and that is no error to show.
    closed: Cancel,
    ring: Mutex<Option<Arc<Ring>>>,
    /// Screen size and signal asked for by the shell.
    out_size: Mutex<Option<OutSize>>,
    clock: Mutex<ClockPoint>,
    playing: AtomicBool,
    generation: AtomicU64,
    /// Reopen the Bluetooth stream at the next track switch's seek.
    reopen_audio: AtomicBool,
    seek_to: Mutex<Option<i64>>,
    stop: AtomicBool,
    eof: AtomicBool,
    audio_done: AtomicBool,
    /// The audio thread drives the clock (sound is playing).
    audio_clock: AtomicBool,
    last_video_pts: AtomicI64,
    audio: Mutex<AudioQueue>,
    audio_cv: Condvar,
    audio_ahead_us: i64,
    sink: Mutex<Option<Sink>>,
    /// The output as audiod last reported it: what decides the format.
    output: Mutex<Option<ActiveOutput>>,
    /// Audio format the decoder converts to (or passthrough); channels 0
    /// = no sound. Changed by the decode thread, before a seek.
    audio_format: Mutex<AudioFormat>,
    /// audio-formats.toml's PCM rates.
    pcm_rates: Option<Vec<u32>>,
    /// audio-formats.toml's volume scale.
    volume_policy: Option<matte_policy::VolumePolicy>,
    /// The factor PCM samples are scaled by (an f32's bits): the output's
    /// volume, 1.0 when the receiver or TV has the volume.
    gain: AtomicU32,
    has_video: bool,
    /// A live stream (decision 0034): it starts at its first picture.
    live: bool,
    /// A live channel that can be paused: what it sends is kept there, and
    /// a seek (`seek_to`) is a byte offset in it.
    timeshift: Option<Arc<Timeshift>>,
    /// Where the clock is on the time-shift buffer's time line: a media
    /// time (µs) and its place on the line (ms). Set at the first picture
    /// after it opens and after every seek.
    anchor: Mutex<Option<(i64, f64)>>,
    /// The first anchor (or the first after the times jumped): the others
    /// follow from it by their times.
    anchor_base: Mutex<Option<(i64, f64)>>,
    /// Playing live: opened or sent back to live, and neither paused nor
    /// moved since.
    at_live: AtomicBool,
    /// The decoder's latest description (refreshed as it decodes: GPU or
    /// not is only known once frames come out).
    details: Mutex<Option<matte_av::Info>>,
    /// Sound buffered in the device at the last write.
    pcm_delay_us: AtomicI64,
    /// A sound device is open: after a seek, it starts the clock.
    pcm_open: AtomicBool,
    /// How HDR frames are tone-mapped (Settings > Picture), as a
    /// `matte_av::ToneMapping`: followed while playing.
    tone_mapping: AtomicU8,
    /// Video frames skipped before conversion because they were late.
    frames_skipped: AtomicU64,
    /// Frames go to a display plane; else why not (when planes were
    /// offered), for the information panel.
    plane: Mutex<(bool, String)>,
    /// Track changes for the decode thread (it owns the media), applied
    /// just before the seek that follows them.
    track_req: Mutex<Vec<TrackReq>>,
    /// The level the shell last sent (`PlayerCommand::Volume`), until the
    /// settings file has it too.
    sent_volume: Mutex<Option<SentVolume>>,
    /// Where the sound decoded so far ends (µs on the clock).
    sound_end_us: AtomicI64,
    /// Where the title heard starts on the clock's time line (µs): 0,
    /// except for music that followed on without a gap.
    base_us: AtomicI64,
    /// What follows without a gap (`PlayerCommand::Preload`), opened; and
    /// the id of the one wanted: another one is never used.
    next: Mutex<Option<NextTitle>>,
    next_wanted: AtomicU64,
    /// It is being decoded, and will be heard from this time on: the
    /// session takes it then.
    handover: Mutex<Option<(i64, Description)>>,
}

/// What a title is, as the session keeps it.
struct Description {
    title: u64,
    info: MediaInfo,
    duration_us: Option<i64>,
    selected: (Option<usize>, Option<usize>),
    cover: Option<music::Cover>,
}

/// A title opened ahead of its time.
struct NextTitle {
    media: Pipeline,
    about: Description,
}

/// A volume the shell sent for an output, and when.
#[derive(Debug, Clone, PartialEq)]
struct SentVolume {
    output: String,
    percent: u32,
    at: std::time::Instant,
}

/// The level to play an output at: the settings file's (`saved`; None:
/// not ours, full level), except one the shell sent for this output and
/// hasn't saved yet. The sent one is forgotten once the file agrees, the
/// output changes, or after SENT_VOLUME_US.
fn volume_now(
    saved: Option<u32>,
    output: Option<&str>,
    sent: &mut Option<SentVolume>,
    now: std::time::Instant,
) -> Option<u32> {
    if let Some(v) = sent {
        let stale = now.saturating_duration_since(v.at) > Duration::from_micros(SENT_VOLUME_US);
        if saved.is_none() || saved == Some(v.percent) || output != Some(v.output.as_str()) || stale
        {
            *sent = None;
        } else {
            return Some(v.percent);
        }
    }
    saved
}

enum TrackReq {
    /// Play this audio track; for a custom input, its source opened
    /// beforehand (`pipeline::open_audio`, off the decode thread).
    Audio(usize, Option<Result<Media, String>>),
    Subtitle(Option<usize>),
    /// A custom input's subtitle list is now this one: no seek follows.
    Subtitles(Vec<SubtitleSpec>),
    /// The output or its settings changed: choose the sound's format again.
    Output,
    /// This output repeatedly refused the selected bitstream.
    PcmFallback(Sink, AudioFormat),
}

impl std::fmt::Debug for TrackReq {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Audio(i, _) => write!(f, "Audio({i})"),
            Self::Subtitle(i) => write!(f, "Subtitle({i:?})"),
            Self::Subtitles(list) => write!(f, "Subtitles({} listed)", list.len()),
            Self::Output => write!(f, "Output"),
            Self::PcmFallback(_, _) => write!(f, "PcmFallback"),
        }
    }
}

impl Shared {
    fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }

    /// Follow the output's volume: `percent` (None: full level).
    fn set_volume(&self, percent: Option<u32>) {
        let g = match (percent, &self.volume_policy) {
            (Some(p), Some(v)) => v.gain(p),
            _ => 1.0,
        };
        if self.gain.swap(g.to_bits(), Ordering::Relaxed) != g.to_bits() {
            log::info!(
                "sound: volume {}",
                percent
                    .map(|p| format!("{p}%"))
                    .unwrap_or_else(|| "full (not ours)".into())
            );
        }
    }

    fn fmt(&self) -> AudioFormat {
        *self.audio_format.lock().unwrap()
    }

    fn now_us(&self) -> i64 {
        self.clock.lock().unwrap().at(mono_ns()) / 1000
    }

    /// One writer at a time (decode, sound and command threads all set
    /// it): the ring's copy is written under the same lock.
    fn set_clock(&self, c: ClockPoint) {
        let mut clock = self.clock.lock().unwrap();
        self.publish_clock(&mut clock, c);
    }

    fn publish_clock(&self, clock: &mut ClockPoint, c: ClockPoint) {
        *clock = c;
        if let Some(r) = self.ring.lock().unwrap().as_ref() {
            r.set_clock(c);
        }
    }

    /// Run the clock from `make(current)`, only while playing, with no
    /// seek pending and (`gen`) the generation still this one: checked
    /// under the clock's lock, which a pause takes to stop it, so a clock
    /// set for sound written just before a pause can't start it again.
    /// `sound`: the sound thread drives it from now on.
    fn run_clock_if(
        &self,
        gen: Option<u64>,
        sound: bool,
        make: impl FnOnce(&ClockPoint) -> ClockPoint,
    ) -> bool {
        let mut clock = self.clock.lock().unwrap();
        if !self.playing.load(Ordering::Acquire)
            || gen.is_some_and(|g| self.generation.load(Ordering::Acquire) != g)
            || self.seeking()
        {
            return false;
        }
        let c = make(&clock);
        self.publish_clock(&mut clock, c);
        if sound {
            self.audio_clock.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Run the system clock from where the clock stands (see run_clock_if).
    fn run_system_clock(&self, gen: Option<u64>) -> bool {
        self.run_clock_if(gen, false, |c| {
            let now = mono_ns();
            ClockPoint {
                media_ns: c.at(now),
                mono_ns: now,
                rate: 1,
            }
        })
    }

    /// Playing with a held clock and no sound about to move it (it starts
    /// later, or there is none from here on): the system clock runs until
    /// sound takes over.
    fn play_without_sound(&self, gen: u64) {
        if self.clock.lock().unwrap().rate == 0 && self.run_system_clock(Some(gen)) {
            log::info!(
                "sound: none yet at {} ms, the system clock runs",
                self.now_us() / 1000
            );
        }
    }

    fn seeking(&self) -> bool {
        self.seek_to.lock().unwrap().is_some()
    }

    fn interrupted(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.seeking()
    }
}
