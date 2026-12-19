//! MPEG-TS timestamps moved by an offset, so that a live channel spliced
//! from pieces whose times start over (an ad between two
//! `EXT-X-DISCONTINUITY`) runs on as one: the player takes pictures whose
//! times went back for late ones, and drops them.
//!
//! PTS and DTS in the PES headers, and PCR, are 33-bit counts at 90 kHz
//! that wrap; the offset is added modulo that.

const PACKET: usize = 188;
const SYNC: u8 = 0x47;
const WRAP: i64 = 1 << 33;
const HZ: f64 = 90_000.0;

/// A 5-byte PES timestamp.
fn read_stamp(b: &[u8]) -> i64 {
    (((b[0] as i64 >> 1) & 7) << 30)
        | ((b[1] as i64) << 22)
        | ((b[2] as i64 >> 1) << 15)
        | ((b[3] as i64) << 7)
        | (b[4] as i64 >> 1)
}

/// Written over `b`, its prefix and marker bits kept.
fn write_stamp(b: &mut [u8], t: i64) {
    b[0] = (b[0] & 0xF1) | ((((t >> 30) & 7) as u8) << 1);
    b[1] = (t >> 22) as u8;
    b[2] = ((((t >> 15) & 0x7F) as u8) << 1) | 1;
    b[3] = (t >> 7) as u8;
    b[4] = (((t & 0x7F) as u8) << 1) | 1;
}

/// Where in a packet its PCR is, and its PES timestamps: (PCR, PTS, DTS)
/// offsets, when it has them.
fn stamps(p: &[u8]) -> (Option<usize>, Option<usize>, Option<usize>) {
    let control = (p[3] >> 4) & 3;
    let mut at = 4;
    let mut pcr = None;
    if control & 2 != 0 {
        let len = p[4] as usize;
        if len > 0 && p[5] & 0x10 != 0 && len >= 7 {
            pcr = Some(6);
        }
        at = 5 + len;
    }
    let starts = p[1] & 0x40 != 0;
    if control & 1 == 0 || !starts || at + 19 > PACKET || p[at..at + 3] != [0, 0, 1] {
        return (pcr, None, None);
    }
    // Streams without the optional PES header: program stream map,
    // padding, private stream 2, ECM, EMM, directory, DSM-CC, H.222.1 E.
    if matches!(
        p[at + 3],
        0xBC | 0xBE | 0xBF | 0xF0 | 0xF1 | 0xF2 | 0xF8 | 0xFF
    ) {
        return (pcr, None, None);
    }
    match p[at + 7] >> 6 {
        2 => (pcr, Some(at + 9), None),
        3 => (pcr, Some(at + 9), Some(at + 14)),
        _ => (pcr, None, None),
    }
}

fn packets(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .as_chunks::<PACKET>()
        .0
        .iter()
        .map(|p| &p[..])
        .take_while(|p| p[0] == SYNC)
}

/// The lowest PTS in `bytes`, if it is MPEG-TS that has some.
pub fn first_pts(bytes: &[u8]) -> Option<i64> {
    packets(bytes)
        .filter_map(|p| Some(read_stamp(&p[stamps(p).1?..])))
        .min()
}

/// Add `offset` (90 kHz) to every PTS, DTS and PCR in `bytes`.
pub fn shift(bytes: &mut [u8], offset: i64) {
    for p in bytes.as_chunks_mut::<PACKET>().0 {
        if p[0] != SYNC {
            return;
        }
        let (pcr, pts, dts) = stamps(p);
        for at in [pts, dts].into_iter().flatten() {
            let t = (read_stamp(&p[at..]) + offset).rem_euclid(WRAP);
            write_stamp(&mut p[at..], t);
        }
        if let Some(at) = pcr {
            let b = &mut p[at..at + 6];
            let base = ((b[0] as i64) << 25)
                | ((b[1] as i64) << 17)
                | ((b[2] as i64) << 9)
                | ((b[3] as i64) << 1)
                | (b[4] as i64 >> 7);
            let base = (base + offset).rem_euclid(WRAP);
            b[0] = (base >> 25) as u8;
            b[1] = (base >> 17) as u8;
            b[2] = (base >> 9) as u8;
            b[3] = (base >> 1) as u8;
            b[4] = (((base & 1) as u8) << 7) | (b[4] & 0x7F);
        }
    }
}

/// Segments one after the other: at a discontinuity, the times of those
/// that follow are moved to go on from where the ones before ended.
#[derive(Debug, Default)]
pub struct Retime {
    offset: i64,
    /// Where the last segment ended, as moved.
    end: Option<i64>,
}

impl Retime {
    /// Time went by without segments (an ad left out): the next ones are
    /// where they say, as far from the last as that time.
    pub fn gap(&mut self) {
        self.end = None;
    }

    /// `bytes`, a segment of `secs`, after a discontinuity or not.
    pub fn segment(&mut self, bytes: &mut [u8], discontinuity: bool, secs: f64) {
        let Some(first) = first_pts(bytes) else {
            return;
        };
        if let Some(end) = self.end.filter(|_| discontinuity) {
            self.offset = (end - first).rem_euclid(WRAP);
            log::info!(
                "hls: a discontinuity: its times moved by {:.3} s to go on",
                self.offset as f64 / HZ
            );
        }
        if self.offset != 0 {
            shift(bytes, self.offset);
        }
        self.end = Some((first + self.offset + (secs * HZ) as i64).rem_euclid(WRAP));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A packet starting a PES of `stream` with this PTS (and DTS), and a
    /// PCR if asked.
    fn packet(stream: u8, pts: i64, dts: Option<i64>, pcr: Option<i64>) -> Vec<u8> {
        let mut p = vec![SYNC, 0x41, 0x00];
        let mut body = Vec::new();
        match pcr {
            Some(base) => {
                p.push(0x30);
                body.push(7);
                body.push(0x10);
                body.extend_from_slice(&[
                    (base >> 25) as u8,
                    (base >> 17) as u8,
                    (base >> 9) as u8,
                    (base >> 1) as u8,
                    (((base & 1) as u8) << 7) | 0x7E,
                    0,
                ]);
            }
            None => p.push(0x10),
        }
        body.extend_from_slice(&[0, 0, 1, stream, 0, 0, 0x80]);
        let stamp = |prefix: u8, t: i64| {
            let mut b = [prefix << 4 | 1, 0, 1, 0, 1];
            write_stamp(&mut b, t);
            b
        };
        match dts {
            Some(d) => {
                body.extend_from_slice(&[0xC0, 10]);
                body.extend_from_slice(&stamp(3, pts));
                body.extend_from_slice(&stamp(1, d));
            }
            None => {
                body.extend_from_slice(&[0x80, 5]);
                body.extend_from_slice(&stamp(2, pts));
            }
        }
        p.extend_from_slice(&body);
        p.resize(PACKET, 0xFF);
        p
    }

    fn pcr_of(p: &[u8]) -> i64 {
        let b = &p[6..];
        ((b[0] as i64) << 25)
            | ((b[1] as i64) << 17)
            | ((b[2] as i64) << 9)
            | ((b[3] as i64) << 1)
            | (b[4] as i64 >> 7)
    }

    #[test]
    fn timestamps_are_read_and_moved_their_markers_kept() {
        let mut seg = packet(0xE0, 900_000, Some(897_000), Some(890_000));
        seg.extend(packet(0xC0, 899_000, None, None));
        assert_eq!(first_pts(&seg), Some(899_000));
        let before = seg.clone();
        shift(&mut seg, WRAP - 100);
        assert_eq!(first_pts(&seg), Some(898_900), "modulo 2^33");
        let (_, pts, dts) = stamps(&seg);
        assert_eq!(read_stamp(&seg[pts.unwrap()..]), 899_900);
        assert_eq!(read_stamp(&seg[dts.unwrap()..]), 896_900);
        assert_eq!(pcr_of(&seg), 889_900);
        // Everything but the times as it was.
        let p = pts.unwrap();
        assert_eq!(seg[p] & 0xF1, before[p] & 0xF1);
        assert_eq!(seg[p + 2] & 1, 1);
        assert_eq!(seg[10] & 0x7F, before[10] & 0x7F);
    }

    #[test]
    fn after_a_discontinuity_the_times_go_on() {
        let mut r = Retime::default();
        let mut a = packet(0xE0, 90_000, None, None);
        r.segment(&mut a, false, 2.0);
        assert_eq!(first_pts(&a), Some(90_000), "as it comes until then");
        // An ad whose times start over.
        let mut ad = packet(0xE0, 9_000, None, None);
        r.segment(&mut ad, true, 2.0);
        assert_eq!(first_pts(&ad), Some(270_000), "where the one before ended");
        let mut ad2 = packet(0xE0, 189_000, None, None);
        r.segment(&mut ad2, false, 2.0);
        assert_eq!(first_pts(&ad2), Some(450_000), "and on");
        // Back to the channel, far ahead.
        let mut b = packet(0xE0, 4_500_000, None, None);
        r.segment(&mut b, true, 2.0);
        assert_eq!(first_pts(&b), Some(630_000));
        // An ad left out: the channel's times as far on as it lasted.
        r.gap();
        let mut c = packet(0xE0, 7_380_000, None, None);
        r.segment(&mut c, true, 2.0);
        assert_eq!(first_pts(&c), Some(7_380_000 - 4_500_000 + 630_000));
    }

    #[test]
    fn what_isnt_mpeg_ts_is_left_alone() {
        let mut r = Retime::default();
        let mut mp4 = b"\0\0\0\x18ftypisom".to_vec();
        let before = mp4.clone();
        r.segment(&mut mp4, true, 2.0);
        assert_eq!(mp4, before);
    }
}
