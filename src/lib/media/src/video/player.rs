//! The player's side of a ring: filling slots and handing them over at
//! their presentation time.

use super::*;

impl Ring {
    /// A free slot to decode into, if any.
    pub fn acquire(&self) -> Option<usize> {
        (0..self.slots()).find(|&i| {
            self.slot(i)
                .state
                .compare_exchange(FREE, WRITING, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        })
    }

    /// The decoder's surfaces as they are now (`generation`: the player's
    /// count, a new one when the surfaces are new). Entries are only ever
    /// added within a generation.
    pub fn set_surfaces(&self, generation: u64, list: &[Surface]) {
        let h = self.header() as *const Header as *mut Header;
        let n = list.len().min(MAX_SURFACES);
        unsafe {
            if (*h).table_gen.load(Ordering::Relaxed) != generation {
                (*h).table_len.store(0, Ordering::Release);
                (*h).table_gen.store(generation, Ordering::Release);
            } else if (*h).table_len.load(Ordering::Relaxed) as usize >= n {
                return;
            }
            let old = (*h).table_len.load(Ordering::Relaxed) as usize;
            for (i, s) in list.iter().enumerate().take(n).skip(old) {
                std::ptr::write_volatile(std::ptr::addr_of_mut!((*h).table[i]), *s);
            }
            (*h).table_len.store(n as u32, Ordering::Release);
        }
    }

    /// Hand a filled plane slot to the shell, due at `pts_ns`.
    pub fn publish_plane(&self, i: usize, f: &PlaneFrame, pts_ns: i64, generation: u64) {
        self.describe(i, f, false);
        self.publish_described(i, pts_ns, generation);
    }

    /// Hand a slot of Y'CbCr pixels to the shell, due at `pts_ns`.
    pub fn publish_yuv(&self, i: usize, f: &YuvPixels, pts_ns: i64, generation: u64) {
        let p = PlaneFrame {
            surface: 0,
            src: [0, 0, f.dst.2, f.dst.3],
            dst: f.dst,
            encoding: f.encoding,
            full_range: f.full_range,
            subtitles: f.subtitles,
            hdr: Some(f.hdr),
        };
        self.describe(i, &p, true);
        self.publish_described(i, pts_ns, generation);
    }

    /// Write slot `i`'s description (the player holds it: WRITING).
    fn describe(&self, i: usize, f: &PlaneFrame, yuv: bool) {
        let s = self.slot(i) as *const Slot as *mut Slot;
        unsafe {
            (*s).yuv = yuv as u32;
            (*s).surface = f.surface;
            (*s).src = f.src;
            (*s).dst = [f.dst.0, f.dst.1, f.dst.2 as i32, f.dst.3 as i32];
            (*s).encoding = match f.encoding {
                Encoding::Bt601 => 0,
                Encoding::Bt709 => 1,
                Encoding::Bt2020 => 2,
            };
            (*s).full_range = f.full_range as u32;
            (*s).sub = f.subtitles.map_or(0, |l| l.buffer + 1);
            (*s).sub_rows = f.subtitles.map_or([0, 0], |l| [l.rows.0, l.rows.1]);
            (*s).sub_drawing = f.subtitles.map_or(0, |l| l.drawing);
            (*s).hdr = f.hdr.map_or([0; 3], |(t, c, p)| [t as u32, c as u32, p]);
        }
    }

    /// Hand a slot filled with pixels (BGRX) to the shell, due at `pts_ns`.
    pub fn publish(&self, i: usize, pts_ns: i64, generation: u64) {
        let (w, h) = self.size();
        self.publish_picture(i, (0, 0, w, h), pts_ns, generation);
    }

    /// The same, the picture being at `dst` (x, y, w, h) of the slot, black
    /// bars around it.
    pub fn publish_picture(
        &self,
        i: usize,
        dst: (i32, i32, u32, u32),
        pts_ns: i64,
        generation: u64,
    ) {
        let s = self.slot(i) as *const Slot as *mut Slot;
        unsafe {
            (*s).dst = [dst.0, dst.1, dst.2 as i32, dst.3 as i32];
            (*s).yuv = 0;
            (*s).sub = 0;
            (*s).hdr = [0; 3];
        }
        self.publish_described(i, pts_ns, generation);
    }

    fn publish_described(&self, i: usize, pts_ns: i64, generation: u64) {
        let s = self.slot(i);
        s.pts_ns.store(pts_ns, Ordering::Relaxed);
        s.generation.store(generation, Ordering::Relaxed);
        s.state.store(READY, Ordering::Release);
    }

    /// Give a slot back without showing it.
    pub fn release(&self, i: usize) {
        self.slot(i).state.store(FREE, Ordering::Release);
    }

    /// A seek: frames decoded so far will never be shown. Returns the new
    /// generation.
    pub fn flush(&self) -> u64 {
        let g = self.header().generation.fetch_add(1, Ordering::AcqRel) + 1;
        for i in 0..self.slots() {
            let _ = self.slot(i).state.compare_exchange(
                READY,
                FREE,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
        g
    }

    /// How many frames wait to be shown.
    pub fn queued(&self) -> usize {
        (0..self.slots())
            .filter(|&i| self.slot(i).state.load(Ordering::Acquire) == READY)
            .count()
    }

    /// How many slots are currently held by the shell as shown (1 on
    /// screen, or 2 briefly between `pick` and `release_shown_except`).
    pub fn shown_count(&self) -> usize {
        (0..self.slots())
            .filter(|&i| self.slot(i).state.load(Ordering::Acquire) == SHOWN)
            .count()
    }

    pub fn set_clock(&self, c: ClockPoint) {
        let h = self.header();
        h.clock_seq.fetch_add(1, Ordering::AcqRel);
        h.media_ns.store(c.media_ns, Ordering::Relaxed);
        h.mono_ns.store(c.mono_ns, Ordering::Relaxed);
        h.rate.store(c.rate, Ordering::Relaxed);
        h.clock_seq.fetch_add(1, Ordering::AcqRel);
    }
}
