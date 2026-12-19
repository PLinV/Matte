//! An HLS recording read as one file that can be sought in (decision
//! 0034): a playlist that ends (`EXT-X-ENDLIST`) or that only grows at its
//! end (`EXT-X-PLAYLIST-TYPE:EVENT`, a recording of a channel still on),
//! of MPEG-TS segments in the clear.
//!
//! The segments' sizes aren't known before they are read, and asking for
//! each of hours of them would take long. Each segment is given a place in
//! the file in proportion to its duration instead, at a rate well above
//! the stream's: the file's bytes follow its time, which is what a demuxer
//! bisecting on timestamps wants, and a seek lands near its time at once.
//! What a segment doesn't fill of its place reads as MPEG-TS null packets,
//! which demuxers drop. The last segment takes its exact size, so that
//! the file ends with pictures.
//!
//! A segment is read by range from where it is asked (`stream::Stream`),
//! the next one opened while it plays. One that can't be had is passed
//! over, as null packets.

use crate::hls::{choose, parse, Fetched, Playlist, Segment};
use crate::stream::{Cancel, Stream};
use crate::{builder, with, Headers};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const PLAYLIST_LIMIT: u64 = 4 << 20;
const PACKET: u64 = 188;
/// A segment's place is this many times what its stream's bandwidth
/// gives it...
const ROOM: f64 = 3.0;
/// ...and at least this many bytes a second.
const MIN_RATE: f64 = 64.0 * 1024.0;
/// Segments whose sizes are asked for at the start, spread over it, the
/// last among them.
const SAMPLES: usize = 5;
/// A growing playlist with nothing new for this long is taken as ended.
const GIVE_UP: Duration = Duration::from_secs(60);

struct Slot {
    uri: String,
    sequence: u64,
    start: u64,
    /// Its size, once known; 0 when it couldn't be had.
    size: Option<u64>,
}

type Opening = mpsc::Receiver<Result<Stream, String>>;

/// What an HLS address is.
pub enum Opened {
    Recording(Box<Vod>),
    /// Not a recording this can read (a live channel, fragmented MP4,
    /// encrypted segments): it plays as live then, from what was read.
    Other(Fetched),
}

pub struct Vod {
    url: String,
    headers: Headers,
    cancel: Cancel,
    /// Bytes a second of time.
    rate: f64,
    slots: Vec<Slot>,
    /// The time of the end of the last slot (s).
    end_t: f64,
    /// The size of the last slot (it ends the file).
    last_size: u64,
    target_duration: f64,
    growing: bool,
    duration_us: i64,
    pos: u64,
    /// The segment being read, and its stream.
    current: Option<(usize, Stream)>,
    /// The next one, being opened.
    next: Option<(usize, Opening)>,
}

/// `uri` and its answer, as `Playlist`.
fn fetch(agent: &ureq::Agent, url: &str, headers: &Headers) -> Result<(Playlist, String), String> {
    let r = with(agent.get(url), headers)
        .call()
        .map_err(|e| crate::Error::from(e).to_string())?;
    let at = r.get_url().to_string();
    let bytes = crate::read(r, PLAYLIST_LIMIT).map_err(|e| e.to_string())?;
    let base = url::Url::parse(&at).map_err(|e| e.to_string())?;
    Ok((parse(&String::from_utf8_lossy(&bytes), &base)?, at))
}

/// A file's length: HEAD, or else the first byte by range.
fn length(agent: &ureq::Agent, url: &str, headers: &Headers) -> Option<u64> {
    if let Ok(r) = with(agent.head(url), headers).call() {
        if let Some(n) = r.header("Content-Length").and_then(|v| v.parse().ok()) {
            return Some(n);
        }
    }
    let r = with(agent.get(url), headers)
        .set("Range", "bytes=0-0")
        .call()
        .ok()?;
    let total = r.header("Content-Range")?.rsplit('/').next()?.parse().ok();
    total
}

fn null_packet_byte(i: u64) -> u8 {
    match i % PACKET {
        0 => 0x47,
        1 => 0x1F,
        2 => 0xFF,
        3 => 0x10,
        _ => 0xFF,
    }
}

/// Whether a segment can take a place in the file: MPEG-TS in the clear,
/// whole.
fn plain(s: &Segment) -> bool {
    s.key.is_none() && s.map.is_none() && s.range.is_none()
}

impl Vod {
    pub fn open(url: &str, headers: Headers, cancel: Cancel) -> Result<Opened, String> {
        let agent = builder(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build();
        let first = fetch(&agent, url, &headers)?;
        let (media, at, bandwidth, first) = match first {
            (Playlist::Master(variants), master_at) => {
                let v = choose(&variants).ok_or("the playlist offers no stream")?;
                let first = (Playlist::Master(variants.clone()), master_at);
                if v.separate_audio {
                    return Ok(Opened::Other(Fetched { first, media: None }));
                }
                let (playlist, at) = fetch(&agent, &v.uri, &headers)?;
                let Playlist::Media(media) = playlist else {
                    return Err("a playlist of playlists, twice".into());
                };
                (media, at, v.bandwidth, Some((first, v.uri.clone())))
            }
            (Playlist::Media(media), at) => (media, at, 0, None),
        };
        let recording = (media.ended || media.event)
            && !media.segments.is_empty()
            && media.segments.iter().all(plain);
        if !recording {
            return Ok(Opened::Other(match first {
                Some((first, asked)) => Fetched {
                    first,
                    media: Some((asked, media)),
                },
                None => Fetched {
                    first: (Playlist::Media(media), at),
                    media: None,
                },
            }));
        }
        let segs = &media.segments;
        // The last segment's size, and the rate of a few spread over the
        // recording (its first minutes are often a still picture, of few
        // bytes), asked together.
        let samples: Vec<&Segment> = (0..SAMPLES)
            .map(|k| &segs[k * (segs.len() - 1) / (SAMPLES - 1)])
            .collect();
        let sizes: Vec<Option<u64>> = std::thread::scope(|scope| {
            let asked: Vec<_> = samples
                .iter()
                .map(|s| scope.spawn(|| length(&agent, &s.uri, &headers)))
                .collect();
            asked.into_iter().map(|h| h.join().ok().flatten()).collect()
        });
        let last_size = *sizes.last().unwrap();
        let measured = samples
            .iter()
            .zip(&sizes)
            .filter(|(s, _)| s.duration > 0.0)
            .filter_map(|(s, n)| Some((*n)? as f64 / s.duration))
            .fold(0.0, f64::max);
        let rate = (bandwidth as f64 / 8.0).max(measured) * ROOM;
        let rate = rate.max(MIN_RATE);
        let mut v = Self {
            url: at,
            headers,
            cancel,
            rate,
            slots: Vec::new(),
            end_t: 0.0,
            last_size: 0,
            target_duration: media.target_duration.max(1.0),
            growing: !media.ended,
            duration_us: 0,
            pos: 0,
            current: None,
            next: None,
        };
        v.append(segs);
        if let Some(n) = last_size {
            v.last_size = n;
            v.slots.last_mut().unwrap().size = Some(n);
        }
        v.duration_us = (v.end_t * 1e6) as i64;
        log::info!(
            "hls: a recording of {} segments, {:.0} s{}; {:.0} bytes a second of room",
            v.slots.len(),
            v.end_t,
            if v.growing { ", still growing" } else { "" },
            v.rate
        );
        Ok(Opened::Recording(Box::new(v)))
    }

    /// Give `segs` (those past the last slot) their places.
    fn append(&mut self, segs: &[Segment]) {
        let after = self.slots.last().map(|s| s.sequence);
        for s in segs.iter().filter(|s| after.is_none_or(|a| s.sequence > a)) {
            self.slots.push(Slot {
                uri: s.uri.clone(),
                sequence: s.sequence,
                start: self.offset_at(self.end_t),
                size: None,
            });
            self.end_t += s.duration.max(0.0);
        }
        // Until its size is known, the last takes a whole place too.
        self.last_size = self.offset_at(self.end_t) - self.slots.last().map_or(0, |s| s.start);
    }

    fn offset_at(&self, t: f64) -> u64 {
        ((t * self.rate) as u64) / PACKET * PACKET
    }

    pub fn duration_us(&self) -> i64 {
        self.duration_us
    }

    pub fn size(&self) -> u64 {
        self.slots.last().map_or(0, |s| s.start + self.last_size)
    }

    pub fn position(&self) -> u64 {
        self.pos
    }

    pub fn seek(&mut self, pos: u64) {
        self.pos = pos;
    }

    /// The place of slot `i`: (start, length).
    fn place(&self, i: usize) -> (u64, u64) {
        let start = self.slots[i].start;
        let end = self
            .slots
            .get(i + 1)
            .map_or(start + self.last_size, |s| s.start);
        (start, end - start)
    }

    fn slot_at(&self, pos: u64) -> usize {
        self.slots
            .partition_point(|s| s.start <= pos)
            .saturating_sub(1)
    }

    fn open_later(&self, i: usize) -> Opening {
        let (tx, rx) = mpsc::channel();
        let (uri, headers, cancel) = (
            self.slots[i].uri.clone(),
            self.headers.clone(),
            self.cancel.clone(),
        );
        let _ = std::thread::Builder::new()
            .name("hls-next".into())
            .spawn(move || {
                let _ = tx.send(Stream::open(&uri, headers, cancel));
            });
        rx
    }

    /// Slot `i`'s stream, read from `rel`; None if the segment can't be had.
    fn stream(&mut self, i: usize, rel: u64) -> Option<&mut Stream> {
        if self.current.as_ref().is_none_or(|(c, _)| *c != i) {
            self.current = None;
            let opened = match self.next.take() {
                Some((n, rx)) if n == i => rx.recv().unwrap_or_else(|e| Err(e.to_string())),
                _ => Stream::open_at(
                    &self.slots[i].uri,
                    self.headers.clone(),
                    self.cancel.clone(),
                    rel,
                ),
            };
            match opened {
                Ok(s) => self.current = Some((i, s)),
                Err(e) => {
                    log::warn!("hls: segment {}: {e}; passed over", self.slots[i].sequence);
                    self.slots[i].size = Some(0);
                    return None;
                }
            }
        }
        let (_, s) = self.current.as_mut().unwrap();
        if s.position() != rel {
            s.seek(rel);
        }
        // A guess from a read past its end gives way to what the server says.
        if let Some(n) = s.size() {
            self.slots[i].size = Some(n);
        }
        self.current.as_mut().map(|(_, s)| s)
    }

    /// Wait for a growing playlist to have more; false once it has ended.
    fn grow(&mut self) -> Result<bool, String> {
        let agent = builder(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build();
        let since = Instant::now();
        while since.elapsed() < GIVE_UP {
            if (self.cancel)() {
                return Err("stopped".into());
            }
            if let Ok((Playlist::Media(m), _)) = fetch(&agent, &self.url, &self.headers) {
                let last_seq = self.slots.last().map(|s| s.sequence);
                let new: Vec<Segment> = m
                    .segments
                    .into_iter()
                    .filter(|s| last_seq.is_none_or(|l| s.sequence > l))
                    .collect();
                if !new.iter().all(plain) {
                    return Ok(false);
                }
                if !new.is_empty() {
                    self.append(&new);
                    return Ok(true);
                }
                if m.ended {
                    self.growing = false;
                    return Ok(false);
                }
            }
            let until = Instant::now() + Duration::from_secs_f64(self.target_duration / 2.0);
            while Instant::now() < until {
                if (self.cancel)() {
                    return Err("stopped".into());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        self.growing = false;
        Ok(false)
    }

    /// Read at the current position: 0 at the end.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        loop {
            if (self.cancel)() {
                return Err("stopped".into());
            }
            if out.is_empty() {
                return Ok(0);
            }
            if self.pos >= self.size() {
                if self.growing && self.grow()? {
                    continue;
                }
                return Ok(0);
            }
            let i = self.slot_at(self.pos);
            let (start, len) = self.place(i);
            let rel = self.pos - start;
            let room = (len - rel).min(out.len() as u64) as usize;
            let filled = self.slots[i].size.map(|n| n.min(len));
            if filled.is_some_and(|n| rel >= n) {
                let from = rel - filled.unwrap();
                for (k, b) in out[..room].iter_mut().enumerate() {
                    *b = null_packet_byte(from + k as u64);
                }
                self.pos += room as u64;
                return Ok(room);
            }
            let room = filled.map_or(room, |n| room.min((n - rel) as usize));
            let Some(s) = self.stream(i, rel) else {
                continue;
            };
            let n = match s.read(&mut out[..room]) {
                Ok(n) => n,
                Err(e) if (self.cancel)() => return Err(e),
                Err(e) => {
                    log::warn!("hls: segment {}: {e}; passed over", self.slots[i].sequence);
                    self.current = None;
                    self.slots[i].size = Some(rel);
                    continue;
                }
            };
            if n == 0 {
                // It ends there, or before: the rest of its place is
                // padding.
                self.slots[i].size = Some(self.slots[i].size.map_or(rel, |s| s.min(rel)));
                continue;
            }
            if self.slots[i].size.is_some_and(|size| size > len) && rel + n as u64 >= len {
                log::warn!(
                    "hls: segment {} is larger than its place: its end is dropped",
                    self.slots[i].sequence
                );
            }
            self.pos += n as u64;
            // Halfway through, the next one is opened.
            let half = self.slots[i].size.map_or(len, |n| n.min(len)) / 2;
            if rel + n as u64 >= half
                && i + 1 < self.slots.len()
                && self.next.as_ref().is_none_or(|(k, _)| *k != i + 1)
            {
                self.next = Some((i + 1, self.open_later(i + 1)));
            }
            return Ok(n);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hls::tests::serve;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    /// Segment n: `len(n)` bytes of n, whole packets.
    fn len(n: u64) -> usize {
        [3000, 1880, 2820, 940][n as usize % 4] / 188 * 188
    }

    fn playlist(count: u64, end: bool) -> String {
        let mut p = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-PLAYLIST-TYPE:EVENT\n".to_string();
        for n in 0..count {
            p.push_str(&format!("#EXTINF:2,\n{n}.ts\n"));
        }
        if end {
            p.push_str("#EXT-X-ENDLIST\n");
        }
        p
    }

    fn recording(url: &str) -> Box<Vod> {
        match Vod::open(url, vec![], Arc::new(|| false)).unwrap() {
            Opened::Recording(v) => v,
            Opened::Other(_) => panic!("{url}: not a recording"),
        }
    }

    fn read_all(v: &mut Vod) -> Vec<u8> {
        let mut all = Vec::new();
        let mut buf = vec![0u8; 700];
        loop {
            match v.read(&mut buf).unwrap() {
                0 => return all,
                n => all.extend_from_slice(&buf[..n]),
            }
        }
    }

    /// What `all` holds, packet by packet: Some(n) for segment n's, None
    /// for null packets.
    fn packets(all: &[u8]) -> Vec<Option<u8>> {
        all.chunks(188)
            .map(|p| {
                if p[..4] == [0x47, 0x1F, 0xFF, 0x10] {
                    None
                } else {
                    assert!(p.iter().all(|b| *b == p[0]), "a whole packet");
                    Some(p[0])
                }
            })
            .collect()
    }

    #[test]
    fn a_recording_reads_as_one_file_with_its_places_by_time() {
        let base = serve(|path, _, _| match path {
            "/master.m3u8" => (
                200,
                b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=8000,RESOLUTION=640x360\nv.m3u8\n".to_vec(),
            ),
            "/v.m3u8" => (200, playlist(5, true).into_bytes()),
            "/2.ts" => (404, Vec::new()),
            p => {
                let n: u64 = p
                    .trim_start_matches('/')
                    .trim_end_matches(".ts")
                    .parse()
                    .unwrap();
                (200, vec![n as u8 + 1; len(n)])
            }
        });
        let url = format!("{base}/master.m3u8");
        let mut v = recording(&url);
        assert_eq!(v.duration_us(), 10_000_000);
        // 8000 b/s and the segments' 1500 bytes a second are below the
        // least room given.
        assert_eq!(v.rate, MIN_RATE);
        let place = v.offset_at(2.0);
        assert_eq!(v.size(), 4 * place + len(4) as u64, "the last, exact");
        let all = read_all(&mut v);
        assert_eq!(all.len() as u64, v.size());
        let p = packets(&all);
        let per = place as usize / 188;
        for n in 0..5u64 {
            let got = &p[n as usize * per..(n as usize * per + per).min(p.len())];
            let real = if n == 2 { 0 } else { len(n) / 188 };
            assert!(
                got[..real].iter().all(|b| *b == Some(n as u8 + 1)),
                "segment {n}"
            );
            assert!(got[real..].iter().all(Option::is_none), "then padding: {n}");
        }
        // A seek into the middle of segment 3: its bytes from there.
        v.seek(3 * place + 376);
        let mut buf = [0u8; 188];
        assert_eq!(v.read(&mut buf).unwrap(), 188);
        assert!(buf.iter().all(|b| *b == 4));
        // Into its padding: null packets, without asking the server.
        v.seek(3 * place + len(3) as u64);
        assert_eq!(v.read(&mut buf).unwrap(), 188);
        assert_eq!(buf[..4], [0x47, 0x1F, 0xFF, 0x10]);
    }

    #[test]
    fn a_live_channel_or_encrypted_segments_are_not_a_recording() {
        let base = serve(|path, _, _| {
            match path {
            "/live.m3u8" => (200, b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n".to_vec()),
            "/aes.m3u8" => (
                200,
                b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-KEY:METHOD=AES-128,URI=\"k\"\n#EXTINF:2,\na.ts\n#EXT-X-ENDLIST\n"
                    .to_vec(),
            ),
            _ => (200, vec![0; 188]),
        }
        });
        for p in ["live", "aes"] {
            let url = format!("{base}/{p}.m3u8");
            assert!(
                matches!(
                    Vod::open(&url, vec![], Arc::new(|| false)).unwrap(),
                    Opened::Other(_)
                ),
                "{p}"
            );
        }
    }

    #[test]
    fn a_live_channel_plays_from_the_playlists_read_to_tell() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let a = asked.clone();
        let base = serve(move |path, _, _| {
            a.lock().unwrap().push(path.to_string());
            match path {
                "/master.m3u8" => (
                    200,
                    b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=8000,RESOLUTION=640x360\nv.m3u8\n"
                        .to_vec(),
                ),
                "/v.m3u8" => (
                    200,
                    b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\n0.ts\n#EXTINF:2,\n1.ts\n"
                        .to_vec(),
                ),
                _ => (200, vec![7; 188]),
            }
        });
        let url = format!("{base}/master.m3u8");
        let Opened::Other(read) = Vod::open(&url, vec![], Arc::new(|| false)).unwrap() else {
            panic!("live, not a recording");
        };
        let mut s = crate::hls::Stream::open_read(
            read,
            vec![],
            Arc::new(|| false),
            crate::timeshift::Config::default(),
        )
        .unwrap();
        let mut buf = [0u8; 188];
        assert_eq!(s.read(&mut buf).unwrap(), 188);
        let asked = asked.lock().unwrap();
        let first_segment = asked.iter().position(|p| p.ends_with(".ts")).unwrap();
        assert_eq!(
            asked[..first_segment],
            ["/master.m3u8", "/v.m3u8"],
            "each playlist once before the first segment"
        );
    }

    #[test]
    fn a_recording_still_growing_goes_on_past_its_end() {
        let loads = Arc::new(AtomicU64::new(0));
        let l = loads.clone();
        let base = serve(move |path, _, _| match path {
            "/v.m3u8" => {
                // Three segments, then four, then it ends.
                let k = l.fetch_add(1, Ordering::SeqCst);
                (200, playlist(3 + k.min(1), k >= 2).into_bytes())
            }
            p => {
                let n: u64 = p
                    .trim_start_matches('/')
                    .trim_end_matches(".ts")
                    .parse()
                    .unwrap();
                (200, vec![n as u8 + 1; len(n)])
            }
        });
        let url = format!("{base}/v.m3u8");
        let mut v = recording(&url);
        assert_eq!(v.duration_us(), 6_000_000, "as it was when opened");
        let p = packets(&read_all(&mut v));
        let mut order: Vec<u8> = p.iter().flatten().copied().collect();
        order.dedup();
        assert_eq!(order, [1, 2, 3, 4], "the segment added read too");
        assert!(loads.load(Ordering::SeqCst) >= 3);
    }
}
