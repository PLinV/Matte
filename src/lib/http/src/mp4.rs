//! Fragmented MP4 (CMAF) segments moved in time, as [`crate::ts`] does for
//! MPEG-TS: the decode time of each track fragment (`tfdt`), in the
//! timescale its track has in the initialisation section.

use std::collections::HashMap;

/// The boxes in `b`: (type, payload start, end), each at its offset.
fn boxes(b: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= b.len() {
        let size = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = b[at + 4..at + 8].try_into().unwrap();
        let (header, size) = match size {
            0 => (8, (b.len() - at) as u64),
            1 if at + 16 <= b.len() => (
                16,
                u64::from_be_bytes(b[at + 8..at + 16].try_into().unwrap()),
            ),
            1 => return out,
            s => (8, s),
        };
        let Some(end) = (at as u64)
            .checked_add(size)
            .filter(|e| size >= header && *e <= b.len() as u64)
        else {
            return out;
        };
        out.push((kind, at + header as usize, end as usize));
        at = end as usize;
    }
    out
}

fn children<'a>(b: &'a [u8], kind: &'a [u8; 4]) -> impl Iterator<Item = (usize, usize)> + 'a {
    boxes(b)
        .into_iter()
        .filter(move |(k, _, _)| k == kind)
        .map(|(_, s, e)| (s, e))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A full box's field after its version and flags: at `v0` in version 0,
/// `v1` in version 1.
fn field(b: &[u8], v0: usize, v1: usize) -> Option<usize> {
    match b.first()? {
        0 => Some(v0),
        1 => Some(v1),
        _ => None,
    }
}

/// The timescale of each track of an initialisation section, by track ID.
pub fn timescales(init: &[u8]) -> HashMap<u32, u32> {
    let mut out = HashMap::new();
    for (ms, me) in children(init, b"moov") {
        let moov = &init[ms..me];
        for (ts, te) in children(moov, b"trak") {
            let trak = &moov[ts..te];
            let id = children(trak, b"tkhd").next().and_then(|(s, e)| {
                let tkhd = &trak[s..e];
                u32_at(tkhd, field(tkhd, 12, 20)?)
            });
            let scale = children(trak, b"mdia").next().and_then(|(s, e)| {
                let mdia = &trak[s..e];
                let (s, e) = children(mdia, b"mdhd").next()?;
                let mdhd = &mdia[s..e];
                u32_at(mdhd, field(mdhd, 12, 20)?)
            });
            if let (Some(id), Some(scale)) = (id, scale.filter(|s| *s > 0)) {
                out.insert(id, scale);
            }
        }
    }
    out
}

/// Each track fragment's decode time: (track ID, offset of the `tfdt`
/// payload, its version).
fn decode_times(b: &[u8]) -> Vec<(u32, usize, u8)> {
    let mut out = Vec::new();
    for (ms, me) in children(b, b"moof") {
        let moof = &b[ms..me];
        for (ts, te) in children(moof, b"traf") {
            let traf = &moof[ts..te];
            let id = children(traf, b"tfhd")
                .next()
                .and_then(|(s, _)| u32_at(traf, s + 4));
            let tfdt = children(traf, b"tfdt")
                .next()
                .and_then(|(s, _)| Some((s, *traf.get(s)?)));
            if let (Some(id), Some((at, version))) = (id, tfdt) {
                out.push((id, ms + ts + at, version));
            }
        }
    }
    out
}

fn read_time(b: &[u8], at: usize, version: u8) -> u64 {
    match version {
        1 => u64::from_be_bytes(b[at + 4..at + 12].try_into().unwrap()),
        _ => u32::from_be_bytes(b[at + 4..at + 8].try_into().unwrap()) as u64,
    }
}

/// Where a segment starts, in seconds: its earliest track fragment.
pub fn first_time(b: &[u8], scales: &HashMap<u32, u32>) -> Option<f64> {
    decode_times(b)
        .into_iter()
        .filter(|(_, at, v)| at + if *v == 1 { 12 } else { 8 } <= b.len())
        .filter_map(|(id, at, v)| Some(read_time(b, at, v) as f64 / *scales.get(&id)? as f64))
        .min_by(f64::total_cmp)
}

/// Add `secs` to every track fragment's decode time in `b`.
pub fn shift(b: &mut [u8], secs: f64, scales: &HashMap<u32, u32>) {
    for (id, at, v) in decode_times(b) {
        let Some(scale) = scales.get(&id) else {
            continue;
        };
        let end = at + if v == 1 { 12 } else { 8 };
        if end > b.len() {
            continue;
        }
        let t = read_time(b, at, v) as i128 + (secs * *scale as f64).round() as i128;
        let t = t.max(0);
        match v {
            1 => b[at + 4..end].copy_from_slice(&(t as u64).to_be_bytes()),
            _ => match u32::try_from(t) {
                Ok(t) => b[at + 4..end].copy_from_slice(&t.to_be_bytes()),
                Err(_) => log::warn!("hls: a fragment's time doesn't fit in 32 bits: left"),
            },
        }
    }
}

/// [`crate::ts::Retime`] for fragmented MP4: at a discontinuity, the
/// segments that follow go on from where the ones before ended.
#[derive(Debug, Default)]
pub struct Retime {
    scales: HashMap<u32, u32>,
    offset: f64,
    end: Option<f64>,
}

impl Retime {
    /// The initialisation section the segments that follow are read with.
    pub fn init(&mut self, init: &[u8]) {
        self.scales = timescales(init);
    }

    /// Time went by without segments (an ad left out): the next ones are
    /// where they say, as far from the last as that time.
    pub fn gap(&mut self) {
        self.end = None;
    }

    pub fn segment(&mut self, bytes: &mut [u8], discontinuity: bool, secs: f64) {
        let Some(first) = first_time(bytes, &self.scales) else {
            return;
        };
        if let Some(end) = self.end.filter(|_| discontinuity) {
            self.offset = end - first;
            log::info!(
                "hls: a discontinuity: its times moved by {:.3} s to go on",
                self.offset
            );
        }
        if self.offset != 0.0 {
            shift(bytes, self.offset, &self.scales);
        }
        self.end = Some(first + self.offset + secs);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut b = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.extend_from_slice(payload);
        b
    }

    fn trak(id: u32, scale: u32) -> Vec<u8> {
        let mut tkhd = vec![0, 0, 0, 7];
        tkhd.extend_from_slice(&[0; 8]);
        tkhd.extend_from_slice(&id.to_be_bytes());
        tkhd.extend_from_slice(&[0; 60]);
        let mut mdhd = vec![1, 0, 0, 0];
        mdhd.extend_from_slice(&[0; 16]);
        mdhd.extend_from_slice(&scale.to_be_bytes());
        mdhd.extend_from_slice(&[0; 12]);
        let mdia = boxed(b"mdia", &boxed(b"mdhd", &mdhd));
        boxed(b"trak", &[boxed(b"tkhd", &tkhd), mdia].concat())
    }

    fn init() -> Vec<u8> {
        [
            boxed(b"ftyp", b"iso6\0\0\0\0"),
            boxed(b"moov", &[trak(1, 90_000), trak(2, 48_000)].concat()),
        ]
        .concat()
    }

    fn traf(id: u32, time: u64, version: u8) -> Vec<u8> {
        let mut tfhd = vec![0, 2, 0, 0];
        tfhd.extend_from_slice(&id.to_be_bytes());
        let mut tfdt = vec![version, 0, 0, 0];
        match version {
            1 => tfdt.extend_from_slice(&time.to_be_bytes()),
            _ => tfdt.extend_from_slice(&(time as u32).to_be_bytes()),
        }
        boxed(
            b"traf",
            &[boxed(b"tfhd", &tfhd), boxed(b"tfdt", &tfdt)].concat(),
        )
    }

    /// A segment: video at `secs`, sound a little after, then its data.
    fn segment(secs: f64) -> Vec<u8> {
        let moof = boxed(
            b"moof",
            &[
                boxed(b"mfhd", &[0; 8]),
                traf(1, (secs * 90_000.0) as u64, 1),
                traf(2, ((secs + 0.01) * 48_000.0) as u64, 0),
            ]
            .concat(),
        );
        [moof, boxed(b"mdat", &[7; 32])].concat()
    }

    #[test]
    fn the_timescales_come_from_the_initialisation() {
        let s = timescales(&init());
        assert_eq!((s[&1], s[&2]), (90_000, 48_000));
        let seg = segment(100.0);
        assert_eq!(first_time(&seg, &s), Some(100.0));
    }

    #[test]
    fn after_a_discontinuity_the_times_go_on() {
        let mut r = Retime::default();
        r.init(&init());
        let mut a = segment(1000.0);
        r.segment(&mut a, false, 2.0);
        assert_eq!(a, segment(1000.0), "as it comes until then");
        let mut b = segment(1032.0);
        r.segment(&mut b, true, 2.0);
        let s = timescales(&init());
        assert_eq!(first_time(&b, &s), Some(1002.0));
        let mut c = segment(1034.0);
        r.segment(&mut c, false, 2.0);
        assert_eq!(first_time(&c, &s), Some(1004.0), "and on");
        let sound = decode_times(&c)
            .into_iter()
            .find(|(id, _, _)| *id == 2)
            .unwrap();
        assert_eq!(
            read_time(&c, sound.1, sound.2),
            (1004.01 * 48_000.0) as u64,
            "each track in its timescale"
        );
        assert_eq!(&c[c.len() - 32..], &[7; 32], "the data as it was");
    }

    #[test]
    fn what_isnt_fragmented_mp4_is_left_alone() {
        let mut r = Retime::default();
        r.init(&init());
        let mut ts = vec![0x47; 188 * 2];
        let before = ts.clone();
        r.segment(&mut ts, true, 2.0);
        assert_eq!(ts, before);
        assert!(timescales(b"\0\0\0\x01").is_empty());
    }
}
