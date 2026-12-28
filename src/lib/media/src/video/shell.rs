//! The shell's side of a ring: the media clock, the frame due at each
//! refresh, and giving shown frames back.

use super::*;

impl Ring {
    pub fn clock(&self) -> ClockPoint {
        let h = self.header();
        loop {
            let s1 = h.clock_seq.load(Ordering::Acquire);
            if !s1.is_multiple_of(2) {
                std::hint::spin_loop();
                continue;
            }
            let c = ClockPoint {
                media_ns: h.media_ns.load(Ordering::Relaxed),
                mono_ns: h.mono_ns.load(Ordering::Relaxed),
                rate: h.rate.load(Ordering::Relaxed),
            };
            // The fields must be read before the sequence is checked again
            // (a seqlock reader; on x86 this costs nothing).
            std::sync::atomic::fence(Ordering::Acquire);
            if h.clock_seq.load(Ordering::Relaxed) == s1 {
                return c;
            }
        }
    }

    /// Whether a frame in the ring is already due by `now_ns` (without
    /// claiming it).
    pub fn has_due(&self, now_ns: i64) -> bool {
        let gen = self.generation();
        (0..self.slots()).any(|i| {
            let s = self.slot(i);
            s.state.load(Ordering::Acquire) == READY
                && s.generation.load(Ordering::Relaxed) == gen
                && s.pts_ns.load(Ordering::Relaxed) <= now_ns
        })
    }

    /// The frame to show at media time `now_ns` (the refresh about to
    /// happen). The newest frame that is due wins; older ones that were
    /// never shown are dropped. While paused, the first frame after a seek
    /// shows even if it starts a little after the position.
    pub fn pick(&self, now_ns: i64, paused: bool) -> Pick {
        let gen = self.generation();
        let mut best: Option<(usize, i64)> = None;
        let mut earliest: Option<(usize, i64)> = None;
        for i in 0..self.slots() {
            let s = self.slot(i);
            if s.state.load(Ordering::Acquire) != READY {
                continue;
            }
            if s.generation.load(Ordering::Relaxed) != gen {
                let _ = s
                    .state
                    .compare_exchange(READY, FREE, Ordering::AcqRel, Ordering::Relaxed);
                continue;
            }
            let pts = s.pts_ns.load(Ordering::Relaxed);
            if pts <= now_ns && best.is_none_or(|b| pts > b.1) {
                best = Some((i, pts));
            }
            if earliest.is_none_or(|e| pts < e.1) {
                earliest = Some((i, pts));
            }
        }
        let shown_gen_ok = (0..self.slots()).any(|i| {
            let s = self.slot(i);
            s.state.load(Ordering::Acquire) == SHOWN && s.generation.load(Ordering::Relaxed) == gen
        });
        let chosen = match best {
            Some(b) => b,
            None if paused && !shown_gen_ok => match earliest {
                Some(e) => e,
                None => return Pick::Keep,
            },
            None => return Pick::Keep,
        };
        // Claim it first: the player may have flushed it (a seek) and even
        // be writing into it again since it was looked at.
        let c = self.slot(chosen.0);
        if c.state
            .compare_exchange(READY, SHOWN, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return Pick::Keep;
        }
        if c.generation.load(Ordering::Relaxed) != self.generation() {
            c.state.store(FREE, Ordering::Release);
            return Pick::Keep;
        }
        let mut dropped = 0;
        let planes = self.kind() == Kind::Planes;
        for i in 0..self.slots() {
            if i == chosen.0 {
                continue;
            }
            let s = self.slot(i);
            match s.state.load(Ordering::Acquire) {
                // What was on screen until now. A plane frame is read by the
                // screen until the flip: freed then, see
                // `release_shown_except`.
                SHOWN if !planes => {
                    let _ =
                        s.state
                            .compare_exchange(SHOWN, FREE, Ordering::AcqRel, Ordering::Relaxed);
                }
                READY
                    if s.pts_ns.load(Ordering::Relaxed) < chosen.1
                        && s.state
                            .compare_exchange(READY, FREE, Ordering::AcqRel, Ordering::Relaxed)
                            .is_ok() =>
                {
                    dropped += 1;
                }
                _ => {}
            }
        }
        Pick::Show {
            slot: chosen.0,
            dropped,
        }
    }

    /// The screen now shows slot `keep` (the flip happened): every other
    /// shown frame is free again.
    pub fn release_shown_except(&self, keep: usize) {
        for i in (0..self.slots()).filter(|&i| i != keep) {
            let _ = self.slot(i).state.compare_exchange(
                SHOWN,
                FREE,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
    }

    /// The shell lets go of what it shows (playback ended).
    pub fn release_shown(&self) {
        for i in 0..self.slots() {
            let _ = self.slot(i).state.compare_exchange(
                SHOWN,
                FREE,
                Ordering::AcqRel,
                Ordering::Relaxed,
            );
        }
    }
}
