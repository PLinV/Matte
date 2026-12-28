//! The decode thread: frames into the ring, sound into the queue, the clock's anchor.

use super::*;

mod audio;
mod video;

pub(super) use audio::Merger;
use audio::queue_audio;
use video::make_ring;
#[cfg(test)]
pub(super) use video::plane_slots;

pub(super) fn decode_loop(sh: Arc<Shared>, media: Pipeline) {
    Decoder::new(sh, media).run();
}

/// The decode thread's state: the media it owns, where it is in it, and
/// the ring the pictures go into.
struct Decoder {
    sh: Arc<Shared>,
    media: Pipeline,
    out_size: Option<OutSize>,
    preroll_us: i64,
    // A live stream joined between two keyframes starts at the first
    // picture: sound before it goes, and the clock starts there, rather
    // than show black over sound until the next keyframe.
    wait_picture: bool,
    // Paused live TV: where the first picture (sound, without video) is on
    // the time line, after it opens and after each seek, which starts
    // there.
    anchor_due: bool,
    after_seek: bool,
    gen: u64,
    frame_us: i64,
    stats: (u64, u64), // video frames, audio chunks
    merger: Merger,
    errors_logged: u64,
    tone: u8, // set before the first frame
    slot_wait: Duration,
    // The ring's kind, which hold bank its plane frames use, and the bank
    // to let go of once the new ring's slots come back (see HOLD_BANK).
    kind: Kind,
    bank: usize,
    stale_bank: Option<usize>,
    used: [bool; 16],
    // Plane rings: the subtitles last drawn (their layout's value and where
    // they are), and the rows drawn in each subtitle buffer (to clear).
    subs: Option<(i64, Option<SubtitleLayer>)>,
    sub_rows: Vec<(u32, u32)>,
    // Why frames can't go on a plane although the shell takes them (a
    // surface the driver can't export): for the whole title.
    export_failed: Option<String>,
    // Music without gaps: where the media decoded starts on the time line,
    // where the sound decoded ends, and the title before (with its start),
    // kept until it isn't heard any more: a seek may still be for it.
    base_us: i64,
    audio_end_us: i64,
    before: Option<(Pipeline, i64)>,
    details_at: std::time::Instant,
}

impl Decoder {
    fn new(sh: Arc<Shared>, media: Pipeline) -> Self {
        let wait_picture = sh.live && sh.has_video;
        let anchor_due = sh.timeshift.is_some();
        let gen = sh.generation.load(Ordering::Relaxed);
        let fps = media.info().fps;
        let frame_us = if fps.0 > 0 {
            fps.1 as i64 * 1_000_000 / fps.0 as i64
        } else {
            40_000
        };
        let slot_wait = Duration::from_micros((frame_us / 4).clamp(2_000, 10_000) as u64);
        *sh.details.lock().unwrap() = Some(media.info());
        Self {
            sh,
            media,
            out_size: None,
            preroll_us: i64::MIN,
            wait_picture,
            anchor_due,
            after_seek: false,
            gen,
            frame_us,
            stats: (0, 0),
            merger: Merger::new(),
            errors_logged: 0,
            tone: u8::MAX,
            slot_wait,
            kind: Kind::Pixels,
            bank: 0,
            stale_bank: None,
            used: [false; 16],
            subs: None,
            sub_rows: Vec::new(),
            export_failed: None,
            base_us: 0,
            audio_end_us: 0,
            before: None,
            details_at: std::time::Instant::now(),
        }
    }

    /// Each time round: what was asked meanwhile (tracks, a seek, another
    /// screen), then one frame of picture or sound. Until stopped, or the
    /// media can't be read further.
    fn run(mut self) {
        loop {
            if self.details_at.elapsed() > Duration::from_millis(900) {
                self.refresh_details();
            }
            if self.sh.stop.load(Ordering::Relaxed) {
                return;
            }
            if self.before.is_some() {
                self.check_handover();
            }
            self.apply_track_requests();
            // The request stays pending (the sound thread leaves the clock
            // alone) until the new generation is in place.
            let seek = *self.sh.seek_to.lock().unwrap();
            if let Some(to) = seek {
                self.seek(to);
            }
            self.follow_screen();
            if self.sh.eof.load(Ordering::Relaxed) {
                self.wait_at_end();
                continue;
            }
            // Don't run further ahead of the sound than the queue allows.
            if self.sh.fmt().channels > 0
                && self.sh.audio.lock().unwrap().queued_us > self.sh.audio_ahead_us
            {
                std::thread::sleep(Duration::from_millis(20));
                continue;
            }
            match self.media.next_frame() {
                Ok(Frame::Video(pts)) => self.video(pts),
                Ok(Frame::Audio(pts)) => self.audio(pts),
                Ok(Frame::End) => self.end(),
                Err(e) => {
                    if !self.failed(e) {
                        return;
                    }
                }
            }
        }
    }

    /// The decoder's description for the information panel, refreshed.
    fn refresh_details(&mut self) {
        let info = self.media.info();
        // Corrupt packets are skipped (the decoder conceals them): said
        // at most once a refresh.
        let errors = info.details.decode_errors;
        if errors > self.errors_logged {
            log::warn!("decode: {errors} corrupt packets or frames skipped so far");
            self.errors_logged = errors;
        }
        *self.sh.details.lock().unwrap() = Some(info);
        self.details_at = std::time::Instant::now();
    }

    /// Music without gaps, while the title before is still heard: let it
    /// go once the new one is, or go back to it for a seek.
    fn check_handover(&mut self) {
        let mut handover = self.sh.handover.lock().unwrap();
        if handover.is_none() {
            self.before = None; // the new one is heard
        } else if self.sh.seeking() {
            // In the title still heard: back to it. What was to follow
            // starts over later.
            let (old, at) = self.before.take().unwrap();
            let mut ahead = std::mem::replace(&mut self.media, old);
            self.base_us = at;
            if let Some((_, about)) = handover.take() {
                if about.title == self.sh.next_wanted.load(Ordering::SeqCst) && ahead.seek(0).is_ok()
                {
                    *self.sh.next.lock().unwrap() = Some(NextTitle {
                        media: ahead,
                        about,
                    });
                }
            }
        }
    }

    /// Track changes asked for, and subtitles fetched meanwhile: applied,
    /// and the tracks told.
    fn apply_track_requests(&mut self) {
        let reqs = std::mem::take(&mut *self.sh.track_req.lock().unwrap());
        // Subtitles fetched from servers meanwhile (a custom input's).
        let fetched = self.media.poll_subtitles();
        if reqs.is_empty() && !fetched {
            return;
        }
        let (mut rechoose, mut fallback) = (false, false);
        for r in reqs {
            let what = format!("{r:?}");
            let res = match r {
                TrackReq::Audio(i, opened) => {
                    rechoose = true;
                    self.media.select_audio(i, opened)
                }
                TrackReq::Subtitle(i) => self.media.select_subtitle(i),
                TrackReq::Subtitles(list) => {
                    self.media.set_subtitles(&list);
                    Ok(())
                }
                TrackReq::PcmFallback(sink, fmt) => {
                    // A newer selection or output change takes priority.
                    fallback |= self.sh.fmt() == fmt
                        && self.sh.sink.lock().unwrap().as_ref() == Some(&sink);
                    continue;
                }
                TrackReq::Output => {
                    rechoose = true;
                    continue;
                }
            };
            match res {
                Ok(()) => log::info!("tracks: {what}"),
                Err(e) => {
                    log::warn!("tracks: {what} failed: {e}");
                    (self.sh.send)(PlayerEvent::Notice {
                        message: matte_i18n::tr!("Can't switch tracks: {}", e),
                    });
                }
            }
        }
        // The track or the output changed: passthrough or PCM, and
        // which PCM, are decided again (the seek below starts afresh).
        if (rechoose || fallback) && self.sh.fmt().channels > 0 {
            let mut out = self.sh.output.lock().unwrap().clone();
            if fallback && !rechoose {
                // Only for this selection. Leave audiod's capabilities
                // intact for the next track or device.
                if let Some(o) = &mut out {
                    o.passthrough.clear();
                }
                if !self.sh.live {
                    let now = self.sh.now_us();
                    self.sh.seek_to.lock().unwrap().get_or_insert(now);
                }
            }
            match choose_audio(&mut self.media, out.as_ref(), self.sh.pcm_rates.as_deref()) {
                Ok(f) => {
                    if f != self.sh.fmt() {
                        log::info!(
                            "sound: now {} Hz, {} channels, {}",
                            f.rate,
                            f.channels,
                            f.label()
                        );
                        // Never send queued IEC bursts to a PCM device
                        // (or PCM to a receiver expecting bursts).
                        let mut q = self.sh.audio.lock().unwrap();
                        q.chunks.clear();
                        q.queued_us = 0;
                        self.merger.clear();
                        *self.sh.audio_format.lock().unwrap() = f;
                    }
                }
                Err(e) => log::warn!("sound: can't set the output up: {e}"),
            }
        }
        // A list that changed (and the track shown with it) is told
        // whole.
        if let Some(tracks) = self.media.take_subtitles() {
            (self.sh.send)(PlayerEvent::Subtitles {
                tracks: tracks.iter().map(to_track).collect(),
            });
        }
        let (audio, subtitle) = self.media.selected();
        (self.sh.send)(PlayerEvent::Tracks { audio, subtitle });
    }

    /// A seek to `to` (a time, or live a byte of what is kept): a new
    /// generation, the queue emptied, the clock set there.
    fn seek(&mut self, to: i64) {
        // Live: a byte of what is kept, with no time to seek by.
        let live = self.sh.timeshift.is_some();
        let r = if live {
            self.media.seek_byte(to as u64)
        } else {
            self.media.seek((to - self.base_us).max(0))
        };
        if let Err(e) = r {
            if live {
                log::warn!("live: a seek to byte {to} failed: {e}");
            } else {
                log::warn!("seek to {} ms failed: {e}", to / 1000);
            }
            (self.sh.send)(PlayerEvent::Notice {
                message: matte_i18n::tr!("Can't seek here: {}", e),
            });
        }
        self.new_generation();
        let sh = &self.sh;
        // The clock holds at the new position until sound moves it;
        // without a sound device, it runs from there.
        let rate =
            (sh.playing.load(Ordering::Relaxed) && !sh.pcm_open.load(Ordering::Relaxed)) as i64;
        if live {
            // From the next picture on, whatever its time: the clock
            // jumps there when it comes.
            self.preroll_us = i64::MIN;
            self.wait_picture = sh.has_video;
            self.anchor_due = true;
            self.after_seek = true;
            let mut clock = sh.clock.lock().unwrap();
            let now = mono_ns();
            let c = ClockPoint {
                media_ns: clock.at(now),
                mono_ns: now,
                rate,
            };
            sh.publish_clock(&mut clock, c);
        } else {
            self.preroll_us = to;
            sh.last_video_pts.store(to, Ordering::Relaxed);
            sh.set_clock(ClockPoint {
                media_ns: to * 1000,
                mono_ns: mono_ns(),
                rate,
            });
        }
        let mut pending = sh.seek_to.lock().unwrap();
        // A newer request made meanwhile is handled next time round.
        if *pending == Some(to) {
            *pending = None;
        }
    }

    /// After a seek: frames and sound of a new generation, nothing of the
    /// old one queued, not at the end.
    fn new_generation(&mut self) {
        let sh = &self.sh;
        self.gen = match sh.ring.lock().unwrap().as_ref() {
            Some(r) => r.flush(),
            None => sh.generation.load(Ordering::Relaxed) + 1,
        };
        sh.generation.store(self.gen, Ordering::Release);
        {
            let mut q = sh.audio.lock().unwrap();
            q.chunks.clear();
            q.queued_us = 0;
        }
        self.merger.clear();
        sh.audio_cv.notify_all();
        sh.eof.store(false, Ordering::Relaxed);
        sh.audio_done.store(false, Ordering::Relaxed);
    }

    /// The shell's screen size and signal: (re)make the ring, so no
    /// frame made for the old one is shown. Pixels until a frame shows
    /// it can go on a plane.
    fn follow_screen(&mut self) {
        let want = *self.sh.out_size.lock().unwrap();
        if let Some(out) = want.filter(|_| self.sh.has_video && want != self.out_size) {
            if self.kind == Kind::Planes {
                self.stale_bank = Some(self.bank);
            }
            self.kind = Kind::Pixels;
            make_ring(&self.sh, &mut self.media, self.kind, out, self.gen, self.frame_us);
            self.used = [false; 16];
            (self.subs, self.sub_rows) = (None, vec![(0, 0); 16]);
            self.out_size = want;
        }
    }

    /// Decoded to the end: what follows without a gap, if it comes in time;
    /// else a pause before looking again.
    fn wait_at_end(&mut self) {
        // What follows was opened only now (a short title, a slow
        // server), with sound still to be heard: no gap all the same.
        let heard = self.sh.now_us() >= self.audio_end_us;
        match take_next(&self.sh).filter(|_| self.before.is_none() && !heard) {
            Some(n) => {
                self.follow(self.audio_end_us, n);
                self.sh.eof.store(false, Ordering::Relaxed);
                self.sh.audio_done.store(false, Ordering::Relaxed);
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    }

    /// The media's end: what follows without a gap, else the last sound
    /// queued and the end said.
    fn end(&mut self) {
        if let Some(n) = take_next(&self.sh).filter(|_| self.before.is_none()) {
            self.follow(self.audio_end_us, n);
            return;
        }
        if let Some((p, d)) = self.merger.take() {
            queue_audio(&self.sh, self.gen, p, d, &self.merger.fmt);
            self.stats.1 += 1;
        }
        log::info!(
            "decoded to the end: {} video frames, {} audio chunks",
            self.stats.0,
            self.stats.1
        );
        self.sh.eof.store(true, Ordering::Relaxed);
        self.sh.audio_cv.notify_all();
    }

    /// The media failed with `e`. False when the thread is done: true only
    /// when what failed was the title to follow, and the one before plays
    /// out.
    fn failed(&mut self, e: String) -> bool {
        // The file can't be read further, or the decoder failed
        // everything for a long run (single corrupt packets are
        // skipped in tav.c).
        // What was to follow, while the title before is still
        // heard: that one ends as any other.
        if self.before.is_some() && self.sh.handover.lock().unwrap().take().is_some() {
            log::warn!("what follows can't be decoded: {e}");
            if let Some((old, at)) = self.before.take() {
                (self.media, self.base_us) = (old, at);
            }
            self.sh.eof.store(true, Ordering::Relaxed);
            self.sh.audio_cv.notify_all();
            return true;
        }
        if !(self.sh.closed)() {
            log::error!("decode error: {e}");
            let title = self.sh.title.load(Ordering::Relaxed);
            (self.sh.send)(cant_play(&e, title));
        }
        self.sh.eof.store(true, Ordering::Relaxed);
        self.sh.stop.store(true, Ordering::Relaxed);
        false
    }

    /// Decode `n` from now on, heard from `at` (where the sound so far ends).
    fn follow(&mut self, at: i64, n: NextTitle) {
        log::info!("{} follows without a gap", n.about.info.uri);
        self.before = Some((std::mem::replace(&mut self.media, n.media), self.base_us));
        self.base_us = at;
        *self.sh.handover.lock().unwrap() = Some((at, n.about));
    }
}

/// What follows without a gap, if it is opened, still wanted, and sounds
/// the same way to the output: the device stays as it is.
fn take_next(sh: &Shared) -> Option<NextTitle> {
    if sh.has_video || sh.live {
        return None;
    }
    let mut n = sh.next.lock().unwrap().take()?;
    let f = sh.fmt();
    if n.about.title != sh.next_wanted.load(Ordering::SeqCst)
        || f.channels == 0
        || f.passthrough.is_some()
    {
        return None;
    }
    let out = sh.output.lock().unwrap().clone();
    match choose_audio(&mut n.media, out.as_ref(), sh.pcm_rates.as_deref()) {
        Ok(g) if g == f => Some(n),
        Ok(_) => {
            log::info!("{} sounds another way: a gap", n.about.info.uri);
            None
        }
        Err(e) => {
            log::warn!("{}: {e}", n.about.info.uri);
            None
        }
    }
}

/// The first picture after the opening or a seek, at `pts`: where it is on
/// the time-shift buffer's time line. The first is live by definition (as
/// far behind the edge as live plays); the others are as far from it as
/// their times say, a channel's times running on. Where they jump (a
/// discontinuity), about where the demuxer reads, which is ahead of the
/// picture by what it and the decoder hold.
pub(super) fn set_anchor(sh: &Shared, pts: i64) {
    let Some(ts) = &sh.timeshift else { return };
    let reader = ts.t_at_reader();
    let mut base = sh.anchor_base.lock().unwrap();
    let t = match *base {
        None => {
            let t = ts.window().edge_ms - ts.lag();
            *base = Some((pts, t));
            t
        }
        Some((p0, t0)) => {
            let by_time = t0 + (pts - p0) as f64 / 1000.0;
            if (by_time - reader).abs() <= ANCHOR_JUMP_MS {
                by_time
            } else {
                log::info!("live: the times jumped; placed by what is read");
                *base = Some((pts, reader));
                reader
            }
        }
    };
    *sh.anchor.lock().unwrap() = Some((pts, t));
}

/// One line of what the information panel shows: position, clock, how the
/// picture gets to the screen, how the sound leaves.
pub fn summary(s: &PlaybackStats) -> String {
    let t = s.position_ms / 1000;
    let mut parts = vec![
        format!("at {}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60),
        format!("clock {}", s.clock),
    ];
    if let Some(v) = &s.video {
        parts.push(format!(
            "{} {} {}x{} {:.3} fps, {}",
            v.codec,
            v.profile,
            v.width,
            v.height,
            v.frame_rate,
            if v.gpu {
                "GPU decode"
            } else {
                "software decode"
            }
        ));
        parts.push(if v.plane {
            format!("{} on a display plane", v.frame_format)
        } else if v.plane_note.is_empty() {
            format!(
                "{} converted by the CPU to {}x{}",
                v.frame_format, v.output_width, v.output_height
            )
        } else {
            format!(
                "{} converted by the CPU to {}x{} ({})",
                v.frame_format, v.output_width, v.output_height, v.plane_note
            )
        });
        parts.push(format!(
            "{} decoded, {} queued, {} skipped late",
            v.frames_decoded, v.frames_queued, v.frames_skipped
        ));
        if !v.tone_mapping.is_empty() {
            parts.push(format!("tone mapping {}", v.tone_mapping));
        }
    }
    if let Some(a) = &s.audio {
        parts.push(format!(
            "{} {}ch -> {} {}ch {} Hz on {} ({} ms queued, {} ms in the device, lip sync {} ms)",
            a.codec,
            a.channels,
            a.output_format,
            a.output_channels,
            a.output_rate,
            a.device.as_deref().unwrap_or("no device"),
            a.queued_ms,
            a.device_delay_ms,
            a.lipsync_ms
        ));
    }
    parts.join(" · ")
}

pub(super) fn tone_mapping(t: matte_settings::ToneMapping) -> matte_av::ToneMapping {
    use matte_settings::ToneMapping as S;
    match t {
        S::Natural => matte_av::ToneMapping::Natural,
        S::Bright => matte_av::ToneMapping::Bright,
        S::Filmic => matte_av::ToneMapping::Filmic,
        S::Reference => matte_av::ToneMapping::Reference,
    }
}

pub(super) fn tone_mapping_from(v: u8) -> matte_av::ToneMapping {
    use matte_av::ToneMapping as T;
    [T::Natural, T::Bright, T::Filmic, T::Reference]
        .into_iter()
        .find(|t| *t as u8 == v)
        .unwrap_or(T::Natural)
}
