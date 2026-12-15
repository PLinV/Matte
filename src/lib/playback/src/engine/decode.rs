//! The decode thread: frames into the ring, sound into the queue, the clock's anchor.

use super::*;

/// Decoded sound gathered into chunks of at least MERGE_US before it is
/// queued. Pieces are appended whole (a passthrough piece is whole bursts,
/// so a chunk never cuts one); a chunk's time is its first piece's, and a
/// piece that doesn't follow on (a jump in the timestamps) or another format
/// starts a new one. The sound thread sees the same times as before: each
/// chunk's end is its start plus what it holds.
pub(super) struct Merger {
    pub(super) fmt: AudioFormat,
    pub(super) pts: i64,
    pub(super) data: Vec<u8>,
}

impl Merger {
    pub(super) fn new() -> Self {
        Self {
            fmt: AudioFormat::default(),
            pts: 0,
            data: Vec::new(),
        }
    }

    /// Add `samples` (at `pts`, in format `f`); `out` gets each chunk
    /// completed.
    pub(super) fn push(
        &mut self,
        pts: i64,
        samples: &[u8],
        f: AudioFormat,
        mut out: impl FnMut(i64, Vec<u8>),
    ) {
        if !self.data.is_empty() {
            if f != self.fmt {
                self.data.clear(); // another format: a seek follows, nothing of it plays
            } else if (pts - (self.pts + f.us(self.data.len()))).abs() > MERGE_GAP_US {
                if let Some((p, d)) = self.take() {
                    out(p, d);
                }
            }
        }
        if self.data.is_empty() {
            self.fmt = f;
            self.pts = pts;
            if self.data.capacity() == 0 {
                // Room for two chunks' worth, so pieces rarely reallocate.
                let bytes = (MERGE_US * 2 * f.rate as i64 / 1_000_000) as usize * f.frame_bytes();
                self.data.reserve(bytes.max(samples.len()));
            }
        }
        self.data.extend_from_slice(samples);
        if f.us(self.data.len()) >= MERGE_US {
            if let Some((p, d)) = self.take() {
                out(p, d);
            }
        }
    }

    /// The chunk gathered so far, if any.
    pub(super) fn take(&mut self) -> Option<(i64, Vec<u8>)> {
        (!self.data.is_empty()).then(|| (self.pts, std::mem::take(&mut self.data)))
    }

    /// Drop what is gathered (a seek).
    pub(super) fn clear(&mut self) {
        self.data.clear();
    }
}

/// Queue a chunk of sound for the sound thread.
pub(super) fn queue_audio(sh: &Shared, gen: u64, pts: i64, data: Vec<u8>, f: &AudioFormat) {
    let dur = f.us(data.len());
    let mut q = sh.audio.lock().unwrap();
    q.chunks.push_back((gen, pts, data));
    q.queued_us += dur;
    drop(q);
    sh.audio_cv.notify_all();
}

/// A new frame ring of `kind` for the screen `out` (so no frame made for
/// the old one is shown), keeping the generation and clock; the shell is
/// told to show it. False if it can't be made.
pub(super) fn make_ring(
    sh: &Shared,
    media: &mut Pipeline,
    kind: Kind,
    out: OutSize,
    gen: u64,
    frame_us: i64,
) -> bool {
    let (w, h, signal, _, shell_tone_map) = out;
    let slots = match kind {
        Kind::Planes => PLANE_SLOTS,
        // Within the memory budget, but at least 100 ms ahead (a full ring
        // holds up the demuxer, and so the sound, too).
        Kind::Pixels => {
            let by_budget = RING_BUDGET_BYTES / (w as usize * h as usize * 4);
            let by_time = (100_000 / frame_us.max(1) as usize + 1).min(8);
            by_budget.max(by_time).clamp(3, 12)
        }
    };
    *sh.ring.lock().unwrap() = None;
    let made = match kind {
        Kind::Planes => Ring::create_planes(w, h, slots),
        Kind::Pixels => Ring::create(w, h, slots),
    };
    match made {
        Ok(r) => {
            let path = r.path().to_path_buf();
            let r = Arc::new(r);
            while r.generation() < gen {
                r.flush();
            }
            r.set_clock(*sh.clock.lock().unwrap());
            *sh.ring.lock().unwrap() = Some(r);
            media.set_video_output(w, h);
            media.set_hdr_output(match signal {
                DynamicRange::Sdr => Transfer::Sdr,
                DynamicRange::Hdr10 => Transfer::Pq,
                DynamicRange::Hlg => Transfer::Hlg,
            });
            media.set_shell_tone_map(shell_tone_map);
            log::info!("video: {w}x{h}, {slots} frames ahead, {signal:?} signal, {kind:?}");
            (sh.send)(PlayerEvent::Video {
                path: path.to_string_lossy().into(),
                width: w,
                height: h,
            });
            true
        }
        Err(e) => {
            log::error!("video: can't make the frame ring: {e}");
            false
        }
    }
}

/// The ring's matrix for a frame's.
fn encoding(e: matte_av::YcbcrEncoding) -> Encoding {
    match e {
        matte_av::YcbcrEncoding::Bt601 => Encoding::Bt601,
        matte_av::YcbcrEncoding::Bt709 => Encoding::Bt709,
        matte_av::YcbcrEncoding::Bt2020 => Encoding::Bt2020,
    }
}

/// HDR for the shell to tone-map, as the ring says it: transfer (1 PQ, 2
/// HLG), curve, peak.
fn ring_hdr((t, c, peak): (matte_av::Transfer, matte_av::ToneMapping, u32)) -> (u8, u8, u32) {
    let t = match t {
        matte_av::Transfer::Hlg => 2,
        _ => 1,
    };
    (t, c as u8, peak)
}

/// The subtitles of the last frame as a layer of their own (for frames
/// they can't be drawn into: on a plane, or Y'CbCr for the shell), drawn
/// again only when they change, into a buffer no frame names; else the
/// frames before carry on. `subs`: what was last drawn (the layout's value
/// and where); `sub_rows`: the rows drawn in each buffer, to clear.
fn subtitle_layer(
    media: &mut Pipeline,
    ring: &Ring,
    subs: &mut Option<(i64, Option<SubtitleLayer>)>,
    sub_rows: &mut [(u32, u32)],
) -> Option<SubtitleLayer> {
    let sig = media.subtitle_sig();
    if sig == 0 {
        *subs = None;
        return None;
    }
    match *subs {
        Some((s, layer)) if s == sig => layer,
        _ => match ring.free_subtitle_buffer(None) {
            Some(b) => {
                let buf = ring.subtitle_buffer_mut(b as usize);
                let stride = ring.stride();
                let (y0, y1) = sub_rows[b as usize];
                buf[y0 as usize * stride..y1 as usize * stride].fill(0);
                let layer = media
                    .draw_subtitles(buf, stride)
                    .map(|rows| SubtitleLayer { buffer: b, rows });
                sub_rows[b as usize] = layer.map_or((0, 0), |l| l.rows);
                *subs = Some((sig, layer));
                layer
            }
            None => subs.and_then(|s| s.1),
        },
    }
}

pub(super) fn decode_loop(sh: Arc<Shared>, mut media: Pipeline) {
    let mut out_size: Option<OutSize> = None;
    let mut preroll_us = i64::MIN;
    // A live stream joined between two keyframes starts at the first
    // picture: sound before it goes, and the clock starts there, rather
    // than show black over sound until the next keyframe.
    let mut wait_picture = sh.live && sh.has_video;
    // Paused live TV: where the first picture (sound, without video) is on
    // the time line, after it opens and after each seek, which starts
    // there.
    let mut anchor_due = sh.timeshift.is_some();
    let mut after_seek = false;
    let mut gen = sh.generation.load(Ordering::Relaxed);
    let fps = media.info().fps;
    let frame_us = if fps.0 > 0 {
        fps.1 as i64 * 1_000_000 / fps.0 as i64
    } else {
        40_000
    };
    let mut stats = (0u64, 0u64); // video frames, audio chunks
    let mut merger = Merger::new();
    let mut errors_logged = 0u64;
    let mut tone = u8::MAX; // set before the first frame
    let slot_wait = Duration::from_micros((frame_us / 4).clamp(2_000, 10_000) as u64);
    // The ring's kind, which hold bank its plane frames use, and the bank
    // to let go of once the new ring's slots come back (see HOLD_BANK).
    let mut kind = Kind::Pixels;
    let mut bank = 0usize;
    let mut stale_bank: Option<usize> = None;
    let mut used = [false; 16];
    // Plane rings: the subtitles last drawn (their layout's value and where
    // they are), and the rows drawn in each subtitle buffer (to clear).
    let mut subs: Option<(i64, Option<SubtitleLayer>)> = None;
    let mut sub_rows: Vec<(u32, u32)> = Vec::new();
    // Why frames can't go on a plane although the shell takes them (a
    // surface the driver can't export): for the whole title.
    let mut export_failed: Option<String> = None;
    // Music without gaps: where the media decoded starts on the time line,
    // where the sound decoded ends, and the title before (with its start),
    // kept until it isn't heard any more: a seek may still be for it.
    let mut base_us = 0i64;
    let mut audio_end_us = 0i64;
    let mut before: Option<(Pipeline, i64)> = None;
    *sh.details.lock().unwrap() = Some(media.info());
    let mut details_at = std::time::Instant::now();
    loop {
        if details_at.elapsed() > Duration::from_millis(900) {
            let info = media.info();
            // Corrupt packets are skipped (the decoder conceals them): said
            // at most once a refresh.
            let errors = info.details.decode_errors;
            if errors > errors_logged {
                log::warn!("decode: {errors} corrupt packets or frames skipped so far");
                errors_logged = errors;
            }
            *sh.details.lock().unwrap() = Some(info);
            details_at = std::time::Instant::now();
        }
        if sh.stop.load(Ordering::Relaxed) {
            return;
        }
        if before.is_some() {
            let mut handover = sh.handover.lock().unwrap();
            if handover.is_none() {
                before = None; // the new one is heard
            } else if sh.seeking() {
                // In the title still heard: back to it. What was to follow
                // starts over later.
                let (old, at) = before.take().unwrap();
                let mut ahead = std::mem::replace(&mut media, old);
                base_us = at;
                if let Some((_, about)) = handover.take() {
                    if about.title == sh.next_wanted.load(Ordering::SeqCst) && ahead.seek(0).is_ok()
                    {
                        *sh.next.lock().unwrap() = Some(NextTitle {
                            media: ahead,
                            about,
                        });
                    }
                }
            }
        }
        let reqs = std::mem::take(&mut *sh.track_req.lock().unwrap());
        // Subtitles fetched from servers meanwhile (a custom input's).
        let fetched = media.poll_subtitles();
        if !reqs.is_empty() || fetched {
            let mut rechoose = false;
            for r in reqs {
                let what = format!("{r:?}");
                let res = match r {
                    TrackReq::Audio(i, opened) => {
                        rechoose = true;
                        media.select_audio(i, opened)
                    }
                    TrackReq::Subtitle(i) => media.select_subtitle(i),
                    TrackReq::Subtitles(list) => {
                        media.set_subtitles(&list);
                        Ok(())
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
                        (sh.send)(PlayerEvent::Notice {
                            message: format!("Can't switch tracks: {e}"),
                        });
                    }
                }
            }
            // The track or the output changed: passthrough or PCM, and
            // which PCM, are decided again (the seek below starts afresh).
            if rechoose && sh.fmt().channels > 0 {
                let out = sh.output.lock().unwrap().clone();
                match choose_audio(&mut media, out.as_ref(), sh.pcm_rates.as_deref()) {
                    Ok(f) => {
                        if f != sh.fmt() {
                            log::info!(
                                "sound: now {} Hz, {} channels, {}",
                                f.rate,
                                f.channels,
                                f.label()
                            );
                        }
                        *sh.audio_format.lock().unwrap() = f;
                    }
                    Err(e) => log::warn!("sound: can't set the output up: {e}"),
                }
            }
            // A list that changed (and the track shown with it) is told
            // whole.
            if let Some(tracks) = media.take_subtitles() {
                (sh.send)(PlayerEvent::Subtitles {
                    tracks: tracks.iter().map(to_track).collect(),
                });
            }
            let (audio, subtitle) = media.selected();
            (sh.send)(PlayerEvent::Tracks { audio, subtitle });
        }
        // The request stays pending (the sound thread leaves the clock
        // alone) until the new generation is in place.
        let seek = *sh.seek_to.lock().unwrap();
        if let Some(to) = seek {
            // Live: a byte of what is kept, with no time to seek by.
            let live = sh.timeshift.is_some();
            let r = if live {
                media.seek_byte(to as u64)
            } else {
                media.seek((to - base_us).max(0))
            };
            if let Err(e) = r {
                if live {
                    log::warn!("live: a seek to byte {to} failed: {e}");
                } else {
                    log::warn!("seek to {} ms failed: {e}", to / 1000);
                }
                (sh.send)(PlayerEvent::Notice {
                    message: format!("Can't seek here: {e}"),
                });
            }
            gen = match sh.ring.lock().unwrap().as_ref() {
                Some(r) => r.flush(),
                None => sh.generation.load(Ordering::Relaxed) + 1,
            };
            sh.generation.store(gen, Ordering::Release);
            {
                let mut q = sh.audio.lock().unwrap();
                q.chunks.clear();
                q.queued_us = 0;
            }
            merger.clear();
            sh.audio_cv.notify_all();
            sh.eof.store(false, Ordering::Relaxed);
            sh.audio_done.store(false, Ordering::Relaxed);
            // The clock holds at the new position until sound moves it;
            // without a sound device, it runs from there.
            let rate =
                (sh.playing.load(Ordering::Relaxed) && !sh.pcm_open.load(Ordering::Relaxed)) as i64;
            if live {
                // From the next picture on, whatever its time: the clock
                // jumps there when it comes.
                preroll_us = i64::MIN;
                wait_picture = sh.has_video;
                anchor_due = true;
                after_seek = true;
                let mut clock = sh.clock.lock().unwrap();
                let now = mono_ns();
                let c = ClockPoint {
                    media_ns: clock.at(now),
                    mono_ns: now,
                    rate,
                };
                sh.publish_clock(&mut clock, c);
            } else {
                preroll_us = to;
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
        // The shell's screen size and signal: (re)make the ring, so no
        // frame made for the old one is shown. Pixels until a frame shows
        // it can go on a plane.
        let want = *sh.out_size.lock().unwrap();
        if let Some(out) = want.filter(|_| sh.has_video && want != out_size) {
            if kind == Kind::Planes {
                stale_bank = Some(bank);
            }
            kind = Kind::Pixels;
            make_ring(&sh, &mut media, kind, out, gen, frame_us);
            used = [false; 16];
            (subs, sub_rows) = (None, vec![(0, 0); 16]);
            out_size = want;
        }
        if sh.eof.load(Ordering::Relaxed) {
            // What follows was opened only now (a short title, a slow
            // server), with sound still to be heard: no gap all the same.
            let heard = sh.now_us() >= audio_end_us;
            match take_next(&sh).filter(|_| before.is_none() && !heard) {
                Some(n) => {
                    follow(&sh, &mut media, &mut before, &mut base_us, audio_end_us, n);
                    sh.eof.store(false, Ordering::Relaxed);
                    sh.audio_done.store(false, Ordering::Relaxed);
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
            continue;
        }
        // Don't run further ahead of the sound than the queue allows.
        if sh.fmt().channels > 0 && sh.audio.lock().unwrap().queued_us > sh.audio_ahead_us {
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        match media.next_frame() {
            Ok(Frame::Video(pts)) => {
                let pts = pts.unwrap_or(preroll_us.max(0));
                if pts + frame_us / 2 < preroll_us {
                    continue; // before the seek target: decoded only to get there
                }
                if wait_picture {
                    wait_picture = false;
                    preroll_us = pts;
                    log::info!(
                        "live: the first picture is at {} ms: starts there",
                        pts / 1000
                    );
                    if anchor_due {
                        anchor_due = false;
                        set_anchor(&sh, pts);
                    }
                    let mut clock = sh.clock.lock().unwrap();
                    let now = mono_ns();
                    if std::mem::take(&mut after_seek) || clock.at(now) < pts * 1000 {
                        let c = ClockPoint {
                            media_ns: pts * 1000,
                            mono_ns: now,
                            rate: clock.rate,
                        };
                        sh.publish_clock(&mut clock, c);
                    }
                }
                // Already late while playing: converting it would only make
                // the next ones later and starve the sound (the same thread
                // reads it). Skip it; the shell shows the next one in time.
                if sh.playing.load(Ordering::Relaxed)
                    && !sh.seeking()
                    && pts + frame_us < sh.now_us()
                {
                    let n = sh.frames_skipped.fetch_add(1, Ordering::Relaxed) + 1;
                    if n == 1 || n.is_multiple_of(100) {
                        log::warn!("video: {n} late frames skipped (conversion can't keep up)");
                    }
                    continue;
                }
                // The curve first: HDR for an SDR screen is tone-mapped on
                // the GPU (and goes on a plane) only with the GPU's curve.
                let t = sh.tone_mapping.load(Ordering::Relaxed);
                if t != tone {
                    tone = t;
                    media.set_tone_mapping(tone_mapping_from(t));
                }
                // A display plane when the shell takes one and nothing about
                // this frame needs the CPU; else pixels. The ring follows.
                if let Some(out) = out_size {
                    let blocker = if !out.3 {
                        None
                    } else {
                        export_failed.clone().or_else(|| media.plane_blocker())
                    };
                    let want_kind = if out.3 && blocker.is_none() {
                        Kind::Planes
                    } else {
                        Kind::Pixels
                    };
                    *sh.plane.lock().unwrap() = (
                        want_kind == Kind::Planes,
                        blocker.clone().unwrap_or_default(),
                    );
                    if want_kind != kind {
                        log::info!(
                            "video: {}",
                            match &blocker {
                                None => "frames go on a display plane".to_string(),
                                Some(why) => format!("frames converted by the CPU: {why}"),
                            }
                        );
                        if kind == Kind::Planes {
                            stale_bank = Some(bank);
                        }
                        kind = want_kind;
                        if kind == Kind::Planes {
                            bank ^= 1;
                        }
                        make_ring(&sh, &mut media, kind, out, gen, frame_us);
                        used = [false; 16];
                        (subs, sub_rows) = (None, vec![(0, 0); 16]);
                    }
                }
                let Some(ring) = sh.ring.lock().unwrap().clone() else {
                    continue;
                };
                // Wait for a free slot: the shell frees them as it shows frames.
                let slot = loop {
                    if let Some(i) = ring.acquire() {
                        break Some(i);
                    }
                    // A seek, a new ring, or new output settings (another ring
                    // to make): this frame won't go into this one.
                    if sh.interrupted()
                        || sh
                            .ring
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_none_or(|r| !Arc::ptr_eq(r, &ring))
                        || *sh.out_size.lock().unwrap() != out_size
                    {
                        break None;
                    }
                    // No sound to start the clock, and none can come while
                    // this thread waits here: the shell would never free one.
                    if sh.audio.lock().unwrap().chunks.is_empty() {
                        sh.play_without_sound(gen);
                    }
                    // The shell frees one a refresh: check a few times a frame.
                    std::thread::sleep(slot_wait);
                };
                let Some(slot) = slot else { continue };
                // A slot of this ring coming back means the screen has moved
                // on from the previous ring's frames: they can go.
                if used[slot] {
                    if let Some(b) = stale_bank.take() {
                        for i in 0..HOLD_BANK {
                            media.plane_release_one(b * HOLD_BANK + i);
                        }
                    }
                }
                used[slot] = true;
                if ring.kind() == Kind::Planes {
                    match media.video_plane(bank * HOLD_BANK + slot) {
                        Ok(Ok(pf)) => {
                            let (surfaces, table_gen) = media.plane_surfaces();
                            let table: Vec<RingSurface> = surfaces
                                .iter()
                                .map(|s| RingSurface {
                                    fds: s.fds,
                                    width: s.size.0,
                                    height: s.size.1,
                                    fourcc: s.fourcc,
                                    modifier: s.modifier,
                                    planes: s.planes,
                                    offsets: s.offsets,
                                    pitches: s.pitches,
                                })
                                .collect();
                            ring.set_surfaces(table_gen, &table);
                            let subtitles =
                                subtitle_layer(&mut media, &ring, &mut subs, &mut sub_rows);
                            let f = RingPlaneFrame {
                                surface: pf.surface as u32,
                                src: pf.src,
                                dst: pf.dst,
                                encoding: encoding(pf.encoding),
                                full_range: pf.full_range,
                                subtitles,
                                hdr: pf.hdr.map(ring_hdr),
                            };
                            ring.publish_plane(slot, &f, pts * 1000, gen);
                            sh.last_video_pts.store(pts, Ordering::Relaxed);
                            stats.0 += 1;
                            if ring.clock().rate == 0 {
                                (sh.send)(PlayerEvent::Frame);
                            }
                        }
                        Ok(Err(why)) => {
                            // Can't be exported: pixels from the next frame on.
                            ring.release(slot);
                            log::warn!("video: no display plane: {why}");
                            export_failed = Some(why);
                        }
                        Err(e) => {
                            ring.release(slot);
                            log::warn!("video: {e}");
                        }
                    }
                    continue;
                }
                let stride = ring.stride();
                match media.video(ring.frame_mut(slot), stride) {
                    Ok(yuv) => {
                        match yuv {
                            // HDR left for the shell's GPU to tone-map: its
                            // subtitles a layer, as a plane frame's.
                            Some(p) => {
                                let f = YuvPixels {
                                    dst: p.dst,
                                    encoding: encoding(p.encoding),
                                    full_range: p.full_range,
                                    subtitles: subtitle_layer(
                                        &mut media,
                                        &ring,
                                        &mut subs,
                                        &mut sub_rows,
                                    ),
                                    hdr: ring_hdr(p.hdr),
                                };
                                ring.publish_yuv(slot, &f, pts * 1000, gen);
                            }
                            None => ring.publish(slot, pts * 1000, gen),
                        }
                        sh.last_video_pts.store(pts, Ordering::Relaxed);
                        stats.0 += 1;
                        if ring.clock().rate == 0 {
                            (sh.send)(PlayerEvent::Frame);
                        }
                    }
                    Err(e) => {
                        ring.release(slot);
                        log::warn!("video: {e}");
                    }
                }
            }
            Ok(Frame::Audio(pts)) => {
                let f = sh.fmt();
                let Ok(samples) = media.audio() else { continue };
                if f.channels == 0 || samples.is_empty() || wait_picture {
                    continue;
                }
                let mut pts = pts.map_or(preroll_us.max(0), |p| p + base_us);
                let mut samples = samples;
                // Live sound alone: it starts at its first frame.
                if anchor_due && !sh.has_video {
                    anchor_due = false;
                    set_anchor(&sh, pts);
                    if std::mem::take(&mut after_seek) {
                        preroll_us = pts;
                        let mut clock = sh.clock.lock().unwrap();
                        let now = mono_ns();
                        let c = ClockPoint {
                            media_ns: pts * 1000,
                            mono_ns: now,
                            rate: clock.rate,
                        };
                        sh.publish_clock(&mut clock, c);
                    }
                }
                // What comes before the seek target goes.
                if pts < preroll_us {
                    if f.passthrough.is_some() {
                        // Bursts are never cut (the receiver would get
                        // noise): those ending before the target go, one
                        // across it plays whole.
                        if pts + f.us(samples.len()) <= preroll_us {
                            continue;
                        }
                    } else {
                        let skip = ((preroll_us - pts) * f.rate as i64 / 1_000_000) as usize
                            * f.frame_bytes();
                        if skip >= samples.len() {
                            continue;
                        }
                        samples = &samples[skip..];
                        pts = preroll_us;
                    }
                }
                audio_end_us = pts + f.us(samples.len());
                sh.sound_end_us.store(audio_end_us, Ordering::Relaxed);
                merger.push(pts, samples, f, |p, d| {
                    queue_audio(&sh, gen, p, d, &f);
                    stats.1 += 1;
                });
            }
            Ok(Frame::End) => {
                if let Some(n) = take_next(&sh).filter(|_| before.is_none()) {
                    follow(&sh, &mut media, &mut before, &mut base_us, audio_end_us, n);
                    continue;
                }
                if let Some((p, d)) = merger.take() {
                    queue_audio(&sh, gen, p, d, &merger.fmt);
                    stats.1 += 1;
                }
                log::info!(
                    "decoded to the end: {} video frames, {} audio chunks",
                    stats.0,
                    stats.1
                );
                sh.eof.store(true, Ordering::Relaxed);
                sh.audio_cv.notify_all();
            }
            Err(e) => {
                // The file can't be read further, or the decoder failed
                // everything for a long run (single corrupt packets are
                // skipped in tav.c).
                // What was to follow, while the title before is still
                // heard: that one ends as any other.
                if before.is_some() && sh.handover.lock().unwrap().take().is_some() {
                    log::warn!("what follows can't be decoded: {e}");
                    if let Some((old, at)) = before.take() {
                        (media, base_us) = (old, at);
                    }
                    sh.eof.store(true, Ordering::Relaxed);
                    sh.audio_cv.notify_all();
                    continue;
                }
                if !(sh.closed)() {
                    log::error!("decode error: {e}");
                    (sh.send)(cant_play(&e));
                }
                sh.eof.store(true, Ordering::Relaxed);
                sh.stop.store(true, Ordering::Relaxed);
                return;
            }
        }
    }
}

/// Decode `n` from now on, heard from `at` (where the sound so far ends).
fn follow(
    sh: &Shared,
    media: &mut Pipeline,
    before: &mut Option<(Pipeline, i64)>,
    base_us: &mut i64,
    at: i64,
    n: NextTitle,
) {
    log::info!("{} follows without a gap", n.about.info.uri);
    *before = Some((std::mem::replace(media, n.media), *base_us));
    *base_us = at;
    *sh.handover.lock().unwrap() = Some((at, n.about));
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
