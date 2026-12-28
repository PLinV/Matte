//! Decoded pictures into the frame ring: on a display plane or as pixels,
//! with their subtitles.

use super::*;

/// Ring slot count for plane rings: hardware planes stay bounded by
/// `extra_hw_frames` (`PLANE_SLOTS`), while software planes allocate their
/// own linear buffers to keep ~100 ms buffered ahead up to `HOLD_BANK`.
pub(crate) fn plane_slots(hw: bool, frame_us: i64) -> usize {
    if hw {
        PLANE_SLOTS
    } else {
        (100_000 / frame_us.max(1) as usize + 1).clamp(PLANE_SLOTS, HOLD_BANK)
    }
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
        Kind::Planes => plane_slots(media.info().hw, frame_us),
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

impl Decoder {
    /// A picture decoded, at `pts`: into a free slot of the ring, unless it
    /// is before the seek target or already late.
    pub(super) fn video(&mut self, pts: Option<i64>) {
        let pts = pts.unwrap_or(self.preroll_us.max(0));
        if pts + self.frame_us / 2 < self.preroll_us {
            return; // before the seek target: decoded only to get there
        }
        if self.wait_picture {
            self.start_at_picture(pts);
        }
        // Already late while playing: converting it would only make
        // the next ones later and starve the sound (the same thread
        // reads it). Skip it; the shell shows the next one in time.
        if self.sh.playing.load(Ordering::Relaxed)
            && !self.sh.seeking()
            && pts + self.frame_us < self.sh.now_us()
        {
            let n = self.sh.frames_skipped.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_multiple_of(100) {
                log::warn!("video: {n} late frames skipped (conversion can't keep up)");
            }
            return;
        }
        // The curve first: HDR for an SDR screen is tone-mapped on
        // the GPU (and goes on a plane) only with the GPU's curve.
        let t = self.sh.tone_mapping.load(Ordering::Relaxed);
        if t != self.tone {
            self.tone = t;
            self.media.set_tone_mapping(tone_mapping_from(t));
        }
        // A display plane when the shell takes one and nothing about
        // this frame needs the CPU; else pixels. The ring follows.
        if let Some(out) = self.out_size {
            self.choose_kind(out);
        }
        let Some(ring) = self.sh.ring.lock().unwrap().clone() else {
            return;
        };
        // A software plane resolution/format switch replaces the surface
        // table: wait until earlier queued frames have been picked and
        // flipped so their surface indices stay valid.
        if ring.kind() == Kind::Planes && self.media.plane_needs_drain() {
            if !self.drain_ring(&ring) {
                return;
            }
        }
        // Wait for a free slot: the shell frees them as it shows frames.
        let Some(slot) = self.free_slot(&ring) else { return };
        // A slot of this ring coming back means the screen has moved
        // on from the previous ring's frames: they can go.
        if self.used[slot] {
            if let Some(b) = self.stale_bank.take() {
                for i in 0..HOLD_BANK {
                    self.media.plane_release_one(b * HOLD_BANK + i);
                }
            }
        }
        self.used[slot] = true;
        if ring.kind() == Kind::Planes {
            self.publish_plane(&ring, slot, pts);
            return;
        }
        self.publish_pixels(&ring, slot, pts);
    }

    /// Live, the first picture after joining or a seek, at `pts`: playback
    /// starts there, and the clock jumps there if it is behind (or after a
    /// seek).
    fn start_at_picture(&mut self, pts: i64) {
        self.wait_picture = false;
        self.preroll_us = pts;
        log::info!(
            "live: the first picture is at {} ms: starts there",
            pts / 1000
        );
        if self.anchor_due {
            self.anchor_due = false;
            set_anchor(&self.sh, pts);
        }
        let mut clock = self.sh.clock.lock().unwrap();
        let now = mono_ns();
        if std::mem::take(&mut self.after_seek) || clock.at(now) < pts * 1000 {
            let c = ClockPoint {
                media_ns: pts * 1000,
                mono_ns: now,
                rate: clock.rate,
            };
            self.sh.publish_clock(&mut clock, c);
        }
    }

    /// Planes or pixels for the screen `out`, said for the information
    /// panel; a new ring of that kind when it changes.
    fn choose_kind(&mut self, out: OutSize) {
        let blocker = if !out.3 {
            None
        } else {
            self.export_failed.clone().or_else(|| self.media.plane_blocker())
        };
        let want_kind = if out.3 && blocker.is_none() {
            Kind::Planes
        } else {
            Kind::Pixels
        };
        *self.sh.plane.lock().unwrap() = (
            want_kind == Kind::Planes,
            blocker.clone().unwrap_or_default(),
        );
        if want_kind != self.kind {
            log::info!(
                "video: {}",
                match &blocker {
                    None => "frames go on a display plane".to_string(),
                    Some(why) => format!("frames converted by the CPU: {why}"),
                }
            );
            if self.kind == Kind::Planes {
                self.stale_bank = Some(self.bank);
            }
            self.kind = want_kind;
            if self.kind == Kind::Planes {
                self.bank ^= 1;
            }
            make_ring(&self.sh, &mut self.media, self.kind, out, self.gen, self.frame_us);
            self.used = [false; 16];
            (self.subs, self.sub_rows) = (None, vec![(0, 0); 16]);
        }
    }

    /// A free slot of `ring`, waited for; None when this frame won't go
    /// into it after all.
    fn free_slot(&self, ring: &Arc<Ring>) -> Option<usize> {
        loop {
            if let Some(i) = ring.acquire() {
                break Some(i);
            }
            // A seek, a new ring, or new output settings (another ring
            // to make): this frame won't go into this one.
            if self.sh.interrupted()
                || self
                    .sh
                    .ring
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|r| !Arc::ptr_eq(r, ring))
                || *self.sh.out_size.lock().unwrap() != self.out_size
            {
                break None;
            }
            // No sound to start the clock, and none can come while
            // this thread waits here: the shell would never free one.
            if self.sh.audio.lock().unwrap().chunks.is_empty() {
                self.sh.play_without_sound(self.gen);
            }
            // The shell frees one a refresh: check a few times a frame.
            std::thread::sleep(self.slot_wait);
        }
    }

    /// Wait until every queued plane frame has been picked and flipped so
    /// the surface table can be replaced cleanly. False if interrupted.
    fn drain_ring(&self, ring: &Arc<Ring>) -> bool {
        let mut waited = false;
        while ring.queued() > 0 || ring.shown_count() > 1 {
            if self.sh.interrupted()
                || self
                    .sh
                    .ring
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|r| !Arc::ptr_eq(r, ring))
                || *self.sh.out_size.lock().unwrap() != self.out_size
            {
                return false;
            }
            if self.sh.audio.lock().unwrap().chunks.is_empty() {
                self.sh.play_without_sound(self.gen);
            }
            waited = true;
            std::thread::sleep(self.slot_wait);
        }
        if waited || ring.shown_count() > 0 {
            std::thread::sleep(self.slot_wait);
        }
        !self.sh.interrupted()
            && self
                .sh
                .ring
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(r, ring))
            && *self.sh.out_size.lock().unwrap() == self.out_size
    }

    /// The frame into `slot` as a display plane's surface, with its
    /// subtitles a layer; the slot goes back if it can't be exported.
    fn publish_plane(&mut self, ring: &Ring, slot: usize, pts: i64) {
        match self.media.video_plane(self.bank * HOLD_BANK + slot) {
            Ok(Ok(pf)) => {
                let (surfaces, table_gen) = self.media.plane_surfaces();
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
                    subtitle_layer(&mut self.media, ring, &mut self.subs, &mut self.sub_rows);
                let f = RingPlaneFrame {
                    surface: pf.surface as u32,
                    src: pf.src,
                    dst: pf.dst,
                    encoding: encoding(pf.encoding),
                    full_range: pf.full_range,
                    subtitles,
                    hdr: pf.hdr.map(ring_hdr),
                };
                ring.publish_plane(slot, &f, pts * 1000, self.gen);
                self.published(ring, pts);
            }
            Ok(Err(why)) => {
                // Can't be exported: pixels from the next frame on.
                ring.release(slot);
                log::warn!("video: no display plane: {why}");
                self.export_failed = Some(why);
            }
            Err(e) => {
                ring.release(slot);
                log::warn!("video: {e}");
            }
        }
    }

    /// The frame into `slot` as pixels the CPU converted (or Y'CbCr for
    /// the shell to tone-map).
    fn publish_pixels(&mut self, ring: &Ring, slot: usize, pts: i64) {
        let stride = ring.stride();
        match self.media.video(ring.frame_mut(slot), stride) {
            Ok((picture, yuv)) => {
                match yuv {
                    // HDR left for the shell's GPU to tone-map: its
                    // subtitles a layer, as a plane frame's.
                    Some(p) => {
                        let f = YuvPixels {
                            dst: p.dst,
                            encoding: encoding(p.encoding),
                            full_range: p.full_range,
                            subtitles: subtitle_layer(
                                &mut self.media,
                                ring,
                                &mut self.subs,
                                &mut self.sub_rows,
                            ),
                            hdr: ring_hdr(p.hdr),
                        };
                        ring.publish_yuv(slot, &f, pts * 1000, self.gen);
                    }
                    None => ring.publish_picture(slot, picture, pts * 1000, self.gen),
                }
                self.published(ring, pts);
            }
            Err(e) => {
                ring.release(slot);
                log::warn!("video: {e}");
            }
        }
    }

    /// A frame at `pts` is in the ring: counted, and the shell told of it
    /// while the clock stands still.
    fn published(&mut self, ring: &Ring, pts: i64) {
        self.sh.last_video_pts.store(pts, Ordering::Relaxed);
        self.stats.0 += 1;
        if ring.clock().rate == 0 {
            (self.sh.send)(PlayerEvent::Frame);
        }
    }
}
