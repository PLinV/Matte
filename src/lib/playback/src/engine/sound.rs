//! The sound thread, the master clock: the active output, its format, passthrough and volume.

use super::*;
use std::time::Instant;

/// How long after a failed open the output is tried again.
const REOPEN_AFTER: Duration = Duration::from_millis(500);

/// A chunk of sound: (generation, pts in µs, samples as bytes).
pub(super) type Chunk = (u64, i64, Vec<u8>);

/// What a pause takes back from the device: the last `delay_us` of the
/// sound written (`written`, oldest first), which it hadn't played yet, to
/// write again on resume. PCM is cut at the frame; a passthrough chunk the
/// cut falls in comes back whole (bursts are never cut: a few ms are heard
/// twice, and the clock follows).
pub(super) fn take_back(
    written: &mut VecDeque<Chunk>,
    delay_us: i64,
    f: &AudioFormat,
) -> VecDeque<Chunk> {
    let mut back = VecDeque::new();
    let mut left = (delay_us.max(0) * f.rate as i64 / 1_000_000) as usize * f.frame_bytes();
    while left > 0 {
        let Some((g, pts, mut data)) = written.pop_back() else {
            break;
        };
        if data.len() <= left || f.passthrough.is_some() {
            left = left.saturating_sub(data.len());
            back.push_front((g, pts, data));
        } else {
            let played = data.len() - left;
            let tail = data.split_off(played);
            back.push_front((g, pts + f.us(played), tail));
            written.push_back((g, pts, data));
            left = 0;
        }
    }
    back
}

pub(super) fn audio_loop(sh: Arc<Shared>) {
    SoundThread::new(sh).run();
}

/// The sound thread's state: the device open, and what was written to it.
struct SoundThread {
    sh: Arc<Shared>,
    pcm: Option<(Sink, AudioFormat, Pcm)>,
    // The output and format that couldn't be opened, and when to try
    // again: an HDMI device is busy or gone for a moment while the display
    // changes mode, then plays again (issue #96).
    failed: Option<((Sink, AudioFormat), Instant)>,
    gen: u64,
    was_playing: bool,
    // The gain the last chunk ended at: a change ramps over the next one.
    gain: f32,
    // Sound written to the device lately (oldest first) and how long it
    // plays: a pause takes back what the device hadn't played yet...
    written: VecDeque<Chunk>,
    written_us: i64,
    // ...which is written first on resume (already at its volume).
    replay: VecDeque<Chunk>,
    // The sound queued starts later than the picture: it waits its time.
    held: bool,
}

impl SoundThread {
    fn new(sh: Arc<Shared>) -> Self {
        let gen = sh.generation.load(Ordering::Relaxed);
        let gain = sh.gain();
        Self {
            sh,
            pcm: None,
            failed: None,
            gen,
            was_playing: false,
            gain,
            written: VecDeque::new(),
            written_us: 0,
            replay: VecDeque::new(),
            held: false,
        }
    }

    /// Each time round: the output followed, then a chunk written (or a
    /// wait). Until stopped.
    fn run(mut self) {
        loop {
            self.sh.pcm_open.store(self.pcm.is_some(), Ordering::Relaxed);
            if self.sh.stop.load(Ordering::Relaxed) {
                return;
            }
            // Follow the active output (headphones plugged in, ...) and the
            // format (passthrough or not, chosen again when either changes).
            let f = self.sh.fmt();
            self.follow_output(f);
            let g = self.sh.generation.load(Ordering::Acquire);
            if g != self.gen {
                self.new_generation(g);
                if self.pcm.is_none() {
                    // The next turn opens the device again before taking
                    // any of the new sound.
                    continue;
                }
            }
            let playing = self.sh.playing.load(Ordering::Relaxed);
            if !playing {
                self.paused();
                continue;
            }
            self.was_playing = true;
            let Some((chunk, replayed)) = self.next_chunk(&f) else {
                continue;
            };
            self.write(&f, chunk, replayed);
        }
    }

    /// The device for the output and format `f` wanted, opened again when
    /// either changed (or a failed open is due another try).
    fn follow_output(&mut self, f: AudioFormat) {
        let sh = &self.sh;
        let want = sh.sink.lock().unwrap().clone().map(|s| (s, f));
        let retry = match &self.failed {
            Some((f, at)) => want.as_ref() != Some(f) || Instant::now() >= *at,
            None => true,
        };
        if self.pcm.as_ref().map(|p| (&p.0, &p.1)) != want.as_ref().map(|w| (&w.0, &w.1)) && retry {
            self.pcm = None;
            sh.audio_clock.store(false, Ordering::Relaxed);
            self.written.clear();
            self.written_us = 0;
            self.replay.clear();
            if let Some((s, f)) = &want {
                match open_pcm(s, f) {
                    Ok((p, dev)) => {
                        log::info!(
                            "sound: {dev}, {} Hz, {} channels, {}, lip-sync delay {} ms",
                            f.rate,
                            f.channels,
                            f.label(),
                            s.delay_ms
                        );
                        self.pcm = Some((s.clone(), *f, p));
                        self.failed = None;
                    }
                    Err(e) => {
                        // Said once per output, then tried again quietly.
                        let again = self
                            .failed
                            .as_ref()
                            .is_some_and(|(w, _)| Some(w) == want.as_ref());
                        if again && f.passthrough.is_some() {
                            // Give a transient HDMI failure one retry. After
                            // that, ask the decoder for PCM on this output.
                            let mut reqs = sh.track_req.lock().unwrap();
                            // While paused the decoder can be waiting for
                            // a free video slot. Queue this only once.
                            if !reqs.iter().any(|r| matches!(r, TrackReq::PcmFallback(..))) {
                                reqs.push(TrackReq::PcmFallback(s.clone(), *f));
                            }
                        }
                        if !again {
                            log::warn!("sound: can't open {}: {e}", s.pcm);
                            (sh.send)(PlayerEvent::Notice {
                                message: matte_i18n::tr!("No sound: {}", e),
                            });
                        }
                        self.failed = want.clone().map(|w| (w, Instant::now() + REOPEN_AFTER));
                    }
                }
            }
            if self.pcm.is_none() {
                // The system clock takes over from where sound was.
                sh.run_system_clock(None);
            }
        }
    }

    /// A seek made generation `g`: nothing written before it plays.
    fn new_generation(&mut self, g: u64) {
        self.gen = g;
        if let Some((_, _, p)) = &mut self.pcm {
            p.drop_buffered();
        }
        self.written.clear();
        self.written_us = 0;
        self.replay.clear();
        self.held = false;
        if self.sh.reopen_audio.swap(false, Ordering::AcqRel) && self.pcm.is_some() {
            log::info!("sound: reopening Bluetooth after an audio track switch");
            self.pcm = None;
        }
    }

    /// Paused: silence at once, then wait. What the device hadn't
    /// played yet comes back first on resume.
    fn paused(&mut self) {
        if self.was_playing {
            if let Some((_, pf, p)) = &mut self.pcm {
                let mut back = take_back(&mut self.written, p.delay_us(), pf);
                back.append(&mut self.replay);
                self.replay = back;
                p.drop_buffered();
            }
            self.written.clear();
            self.written_us = 0;
        }
        self.was_playing = false;
        let q = self.sh.audio.lock().unwrap();
        let _ = self.sh.audio_cv.wait_timeout(q, Duration::from_millis(20));
    }

    /// The chunk to write next, and whether it is one taken back at a
    /// pause; None when there is none to write yet (it waited a little).
    fn next_chunk(&mut self, f: &AudioFormat) -> Option<(Chunk, bool)> {
        let sh = &self.sh;
        let gen = self.gen;
        let (chunk, replayed) = match self.replay.pop_front() {
            Some(c) => (Some(c), true),
            None => {
                let mut q = sh.audio.lock().unwrap();
                // The decoder may have changed formats while we opened
                // the device. Leave its new chunks for the right device.
                if sh.fmt() != *f {
                    return None;
                }
                // Nothing is in the device yet and this sound is ahead of
                // the clock: writing it now would jump over the picture
                // before it. (The lip-sync delay alone holds nothing.)
                let first = q
                    .chunks
                    .front()
                    .filter(|c| c.0 == gen && self.written.is_empty() && sh.has_video)
                    .map(|c| c.1);
                if let (Some(pts), Some((sink, _, _))) = (first, &self.pcm) {
                    let due = pts + sink.delay_ms as i64 * 1000;
                    let ahead = if self.held { due } else { due.min(pts) } - sh.now_us();
                    if ahead > 0 {
                        self.held = true;
                        drop(q);
                        sh.play_without_sound(gen);
                        std::thread::sleep(Duration::from_micros(ahead.min(20_000) as u64));
                        return None;
                    }
                    self.held = false;
                }
                let c = match q.chunks.pop_front() {
                    Some(c) => {
                        q.queued_us -= f.us(c.2.len());
                        Some(c)
                    }
                    None => {
                        if sh.eof.load(Ordering::Relaxed) && !sh.audio_done.load(Ordering::Relaxed)
                        {
                            drop(q);
                            if let Some((_, _, p)) = &mut self.pcm {
                                p.drain();
                            }
                            sh.audio_done.store(true, Ordering::Relaxed);
                            return None;
                        }
                        let _ = sh.audio_cv.wait_timeout(q, Duration::from_millis(20));
                        // Decoded to the end, all sound written: what
                        // picture is left plays by the system clock.
                        if sh.eof.load(Ordering::Relaxed) && sh.audio_done.load(Ordering::Relaxed) {
                            sh.play_without_sound(gen);
                        }
                        None
                    }
                };
                (c, false)
            }
        };
        chunk.map(|c| (c, replayed))
    }

    /// `chunk` to the device (scaled to the volume, unless it was taken
    /// back at a pause), and the clock set by what is heard.
    fn write(&mut self, f: &AudioFormat, chunk: Chunk, replayed: bool) {
        let sh = &self.sh;
        let gen = self.gen;
        let (cgen, pts, mut samples) = chunk;
        if cgen != gen {
            return;
        }
        let Some((sink, _, p)) = &mut self.pcm else {
            return; // no device: the system clock runs, samples are dropped
        };
        if f.passthrough.is_none() && !replayed {
            let to = sh.gain();
            scale(&mut samples, f.bits, f.channels as usize, self.gain, to);
            self.gain = to;
        }
        if let Err(e) = p.write(&samples) {
            // Opened again on the next turn (the display changing mode
            // takes an HDMI device away for a moment).
            log::warn!("sound: {e}; opening the output again");
            self.pcm = None;
            return;
        }
        let dur = f.us(samples.len());
        let end = pts + dur;
        let delay = p.delay_us();
        sh.pcm_delay_us.store(delay, Ordering::Relaxed);
        let heard = end - delay + sink.delay_ms as i64 * 1000;
        // Not after a pause or while a seek is pending (this chunk is from
        // the old position): checked under the clock's lock.
        sh.run_clock_if(Some(gen), true, |_| ClockPoint {
            media_ns: heard * 1000,
            mono_ns: mono_ns(),
            rate: 1,
        });
        self.written.push_back((cgen, pts, samples));
        self.written_us += dur;
        while self.written.len() > 1
            && self.written_us - f.us(self.written[0].2.len()) >= WRITTEN_KEEP_US
        {
            let (_, _, old) = self.written.pop_front().unwrap();
            self.written_us -= f.us(old.len());
        }
    }
}

/// The rate to open the output at: the content's if the policy allows it
/// and the device takes it, else 48 kHz, else the device's highest. A
/// Bluetooth stream runs at the one rate agreed when it connected; HDMI,
/// USB and analog devices list theirs. Empty: unknown, anything goes.
pub fn output_rate(content: u32, policy_rates: Option<&[u32]>, device_rates: &[u32]) -> u32 {
    let mut rate = match policy_rates {
        Some(p) if p.contains(&content) => content,
        _ => 48000,
    };
    if !device_rates.is_empty() && !device_rates.contains(&rate) {
        rate = if device_rates.contains(&48000) {
            48000
        } else {
            device_rates.iter().copied().max().unwrap_or(48000)
        };
    }
    rate
}

/// How the selected track is passed through to an output that takes these
/// formats (audiod's list, with the device's settings applied), if it is:
/// DTS-HD whole if allowed, else its DTS core.
pub fn passthrough_mode(codec: &str, profile: &str, allowed: &[String]) -> Option<&'static str> {
    let on = |f: &str| allowed.iter().any(|a| a == f);
    match codec {
        "ac3" if on("ac3") => Some("ac3"),
        "eac3" if on("eac3") => Some("eac3"),
        "truehd" if on("truehd") => Some("truehd"),
        // DTS-HD (MA or HRA): the whole stream at high bit rate.
        "dts" if profile.starts_with("DTS-HD") && on("dtshd-ma") => Some("dtshd-ma"),
        "dts" if on("dts") => Some("dts"),
        _ => None,
    }
}

pub(super) fn passthrough_label(mode: &str) -> &'static str {
    match mode {
        "ac3" => "Dolby Digital",
        "eac3" => "Dolby Digital Plus",
        "truehd" => "Dolby TrueHD",
        "dts" => "DTS",
        "dtshd-ma" => "DTS-HD MA",
        _ => "bitstream",
    }
}

/// The sound's format for the selected track on this output: passed
/// through if the output takes it, else PCM with as many channels as it
/// takes (Stereo setting: 2), at the content's rate if audio-formats.toml
/// allows it, unless its PCM settings fix the rate or the sample size.
pub(super) fn choose_audio(
    media: &mut Pipeline,
    out: Option<&ActiveOutput>,
    pcm_rates: Option<&[u32]>,
) -> Result<AudioFormat, String> {
    let i = media.info();
    let Some((codec, ch, src_rate, _)) = &i.audio else {
        return Ok(AudioFormat::default());
    };
    if let Some(mode) =
        out.and_then(|o| passthrough_mode(codec, &i.details.audio_profile, &o.passthrough))
    {
        match media.set_passthrough(Some(mode)) {
            Ok(Some((rate, channels))) => {
                return Ok(AudioFormat {
                    rate,
                    channels,
                    bits: 16,
                    passthrough: Some(mode),
                })
            }
            Ok(None) => {}
            Err(e) => log::warn!("sound: can't pass {mode} through, decoding it: {e}"),
        }
    }
    media.set_passthrough(None)?;
    let max_ch = out.map(|s| s.max_channels).unwrap_or(2);
    let rate = match out {
        Some(ActiveOutput {
            fixed_rate: Some(r),
            ..
        }) => *r,
        s => output_rate(
            *src_rate,
            pcm_rates,
            s.map(|s| s.rates.as_slice()).unwrap_or(&[]),
        ),
    };
    let bits = match out {
        Some(s) => output_bits(s.fixed_bits, &i.details.audio_sample_format, &s.bits),
        None => 16,
    };
    let used = media.set_audio_output(rate, (*ch).min(max_ch), bits)?;
    Ok(AudioFormat {
        rate,
        channels: used,
        bits,
        passthrough: None,
    })
}

/// Card and device of an ALSA "hw:C,D" name.
pub(super) fn hw_device(pcm: &str) -> Option<(u32, u32)> {
    let (c, d) = pcm.strip_prefix("hw:")?.split_once(',')?;
    Some((c.parse().ok()?, d.parse().ok()?))
}

/// The IEC958 control index of an HDMI PCM device: N in its name, "HDMI N"
/// (HD-Audio; 0 if it says otherwise).
pub(super) fn iec958_index(card: u32, device: u32) -> u32 {
    std::fs::read_to_string(format!("/proc/asound/card{card}/pcm{device}p/info"))
        .ok()
        .and_then(|t| {
            t.lines().find_map(|l| {
                l.strip_prefix("id: ")?
                    .trim()
                    .strip_prefix("HDMI ")?
                    .parse()
                    .ok()
            })
        })
        .unwrap_or(0)
}

/// The PCM that passes a bitstream through a Raspberry Pi's HDMI (vc4), if
/// this card is one. It takes IEC958 subframes, not raw S16 bursts: alsa-lib's
/// `hdmi:` packs each word and sets the channel status, with no conversion or
/// resampling.
pub(super) fn vc4_bitstream(
    card: u32,
    device: u32,
    id: &str,
    rate: u32,
    channels: u32,
) -> Option<String> {
    if device != 0 || !matches!(id.trim(), "vc4hdmi0" | "vc4hdmi1") {
        return None;
    }
    // IEC 60958 consumer sampling frequency. Eight-channel HBR uses
    // the 768 kHz marker. AES0 marks non-audio, AES1 original PCM coder.
    let fs = match (channels, rate) {
        (8, 192000 | 176400) => 9,
        (2, 32000) => 3,
        (2, 44100) => 0,
        (2, 48000) => 2,
        (2, 88200) => 8,
        (2, 96000) => 10,
        (2, 176400) => 12,
        (2, 192000) => 14,
        _ => return None,
    };
    Some(format!(
        "hdmi:CARD={card},DEV=0,AES0=6,AES1=130,AES2=0,AES3={fs}"
    ))
}

/// Open the sink for this format: passthrough bit for bit with the
/// output marked non-audio, PCM through plughw: (it converts if it must).
pub(super) fn open_pcm(s: &Sink, f: &AudioFormat) -> Result<(Pcm, String), String> {
    if f.passthrough.is_some() {
        let (card, device) =
            hw_device(&s.pcm).ok_or_else(|| format!("{} can't take a bitstream", s.pcm))?;
        let id = std::fs::read_to_string(format!("/proc/asound/card{card}/id")).unwrap_or_default();
        if let Some(dev) = vc4_bitstream(card, device, &id, f.rate, f.channels) {
            return Ok((Pcm::open(&dev, f.rate, f.channels, 16)?, dev));
        }
        let ctl = iec958_index(card, device);
        let p = Pcm::open_iec(card, device, ctl, f.rate, f.channels)?;
        return Ok((p, format!("{} (IEC958 #{ctl}, non-audio)", s.pcm)));
    }
    let dev = s.pcm.replacen("hw:", "plughw:", 1);
    Ok((Pcm::open(&dev, f.rate, f.channels, f.bits)?, dev))
}

/// The sample size to send: the device's Bit depth setting, else (Auto)
/// 24 bits for content finer than 16 (24-bit lossless, and the float that
/// lossy decoders give) where the device takes it, else 16.
pub fn output_bits(fixed: Option<u32>, content_format: &str, device_bits: &[u32]) -> u32 {
    if let Some(b) = fixed {
        return b;
    }
    let fine = !matches!(content_format, "u8" | "u8p" | "s16" | "s16p" | "");
    match [24, 32].into_iter().find(|b| device_bits.contains(b)) {
        Some(b) if fine => b,
        _ => 16,
    }
}

/// The active output as audiod reports it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ActiveOutput {
    pub(super) sink: Sink,
    /// Channels it gets with its settings.
    pub(super) max_channels: u32,
    /// PCM rates it takes (from its details); empty: unknown.
    pub(super) rates: Vec<u32>,
    /// Sample sizes it can be given.
    pub(super) bits: Vec<u32>,
    /// Rate and sample size fixed by its settings (None: Auto).
    pub(super) fixed_rate: Option<u32>,
    pub(super) fixed_bits: Option<u32>,
    /// Formats passed through to it, with its settings.
    pub(super) passthrough: Vec<String>,
    /// Who it is (its settings' key) and what kind, for its volume.
    pub(super) id: String,
    pub(super) kind: OutputKind,
    /// The volume is ours: it gets PCM only.
    pub(super) software_volume: bool,
}

impl ActiveOutput {
    /// Its volume now, from the settings file (fresher than audiod's
    /// report); None: full level.
    pub(super) fn volume(
        &self,
        settings: &matte_settings::Settings,
        policy: Option<&matte_policy::VolumePolicy>,
    ) -> Option<u32> {
        let v = policy?;
        self.software_volume.then(|| {
            v.percent(
                settings
                    .audio_devices
                    .get(&self.id)
                    .and_then(|d| d.volume_percent),
                self.kind,
            )
        })
    }
}

/// Scale interleaved S16 or S32 samples by a gain going from `from` to
/// `to` across them (no step, so no click), rounding to nearest.
pub fn scale(samples: &mut [u8], bits: u32, channels: usize, from: f32, to: f32) {
    if from == 1.0 && to == 1.0 {
        return;
    }
    let width = matte_av::sample_bytes(bits);
    let frame = channels.max(1) * width;
    let frames = samples.len() / frame;
    for (i, fr) in samples.chunks_exact_mut(frame).enumerate() {
        let g = (from + (to - from) * (i + 1) as f32 / frames as f32) as f64;
        for x in fr.chunks_exact_mut(width) {
            if width == 2 {
                let v = i16::from_le_bytes([x[0], x[1]]) as f64 * g;
                x.copy_from_slice(
                    &(v.round().clamp(i16::MIN as f64, i16::MAX as f64) as i16).to_le_bytes(),
                );
            } else {
                let v = i32::from_le_bytes([x[0], x[1], x[2], x[3]]) as f64 * g;
                x.copy_from_slice(
                    &(v.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32).to_le_bytes(),
                );
            }
        }
    }
}

/// The active output, as audiod last said; `None` until it has, or while
/// it isn't running. Kept by `follow_audiod`.
pub(super) static AUDIOD: Mutex<Option<Option<ActiveOutput>>> = Mutex::new(None);
/// audiod said something new since the tick last looked.
pub(super) static AUDIOD_NEW: AtomicBool = AtomicBool::new(false);

/// Follow audiod's status (subscribed: it says when outputs or their
/// settings change), forever, in its own thread.
pub(super) fn follow_audiod() {
    let spawned = std::thread::Builder::new()
        .name("audiod".into())
        .spawn(|| loop {
            let Ok(mut c) = Connection::connect_wait("audiod", None) else {
                continue;
            };
            if c.send(&AudioRequest::Subscribe).is_ok() {
                while let Ok(Some(AudioResponse::Status(s))) = c.recv::<AudioResponse>() {
                    *AUDIOD.lock().unwrap() = Some(active_of(s));
                    AUDIOD_NEW.store(true, Ordering::Release);
                }
            }
            // Gone: what it said is kept (as when it was asked and didn't
            // answer) until it is back.
            log::warn!("sound: lost audiod; waiting for it");
        });
    if let Err(e) = spawned {
        log::error!("sound: can't follow audiod: {e}");
    }
}

/// The active output now: audiod's last word, or asked once if it hasn't
/// said anything yet (just started).
pub(super) fn active_sink() -> Result<Option<ActiveOutput>, String> {
    if let Some(known) = AUDIOD.lock().unwrap().clone() {
        return Ok(known);
    }
    let mut c = Connection::connect("audiod").map_err(|e| e.to_string())?;
    c.set_read_timeout(Some(Duration::from_secs(1))).ok();
    match c
        .call::<_, AudioResponse>(&AudioRequest::Status)
        .map_err(|e| e.to_string())?
    {
        AudioResponse::Status(s) => Ok(active_of(s)),
        _ => Ok(None),
    }
}

/// What the player needs of audiod's active output.
pub(super) fn active_of(s: AudioStatus) -> Option<ActiveOutput> {
    s.active
        .and_then(|id| s.outputs.into_iter().find(|o| o.id == id))
        .and_then(|o| {
            let f = &o.details.formats;
            let rates = f
                .iter()
                .find(|f| f.name == "LPCM")
                .or(f.first())
                .map(|f| f.rates.clone())
                .unwrap_or_default();
            Some(ActiveOutput {
                sink: Sink {
                    pcm: o.pcm?,
                    delay_ms: o.delay_ms,
                },
                max_channels: o.max_pcm_channels,
                rates,
                bits: o.pcm_bits,
                fixed_rate: o.pcm_rate,
                fixed_bits: o.pcm_sample_bits,
                passthrough: o.passthrough,
                software_volume: o.volume_percent.is_some(),
                id: o.id,
                kind: o.kind,
            })
        })
}
