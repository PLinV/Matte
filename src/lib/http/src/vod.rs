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
//! the next one opened while it plays. One that can't be had at its
//! address is looked for in the playlist again (Twitch renames a passage
//! whose sound it cuts), else passed over, as null packets.
//!
//! The variants of a master playlist whose segments line up (the same
//! numbers, of the same durations: Twitch's) are moved between as the
//! network allows (`hls::Rate`), segment by segment: the places are sized
//! for the best one, so any of them fills a place.
//!
//! A growing playlist is read again now and then, and when the reading
//! reaches its end: the length told to the player grows with it.

use crate::hls::{choose, ladder, parse, Fetched, Media, Playlist, Rate, Segment, Variant};
use crate::stream::{Cancel, Stream};
use crate::{builder, with, Headers};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Arc};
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
/// A growing playlist is read again this many target durations after it
/// last was.
const REFRESH: f64 = 3.0;
/// The same segment in two variants is this close in duration (s), or
/// they don't line up.
const SAME_DURATION: f64 = 0.1;

struct Slot {
    /// Its address in each variant.
    uris: Vec<String>,
    sequence: u64,
    start: u64,
    /// Its size in the variant it was last opened in, once known; 0 when
    /// it couldn't be had.
    size: Option<u64>,
    variant: usize,
}

type Opening = mpsc::Receiver<Result<Stream, String>>;
type Loading = mpsc::Receiver<Result<Vec<Media>, String>>;

/// What an HLS address is.
pub enum Opened {
    Recording(Box<Vod>),
    /// Not a recording this can read (a live channel, fragmented MP4,
    /// encrypted segments): it plays as live then, from what was read.
    Other(Fetched),
}

pub struct Vod {
    /// The variants read from, the cheapest first: one, unless their
    /// segments line up.
    variants: Vec<Variant>,
    /// The one read now.
    at: usize,
    abr: Rate,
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
    /// Its length (µs), shared with the player while it grows.
    duration_us: Arc<AtomicI64>,
    pos: u64,
    /// The segment being read, and its stream.
    current: Option<(usize, Stream)>,
    /// The next one, being opened, and in which variant.
    next: Option<(usize, usize, Opening)>,
    /// A growing playlist being read again, and when it last was.
    loading: Option<Loading>,
    loaded: Instant,
}

fn agent() -> ureq::Agent {
    builder(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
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

/// The media playlists at `urls`, asked together: all of them.
fn load(urls: &[String], headers: &Headers) -> Result<Vec<Media>, String> {
    load_each(urls, headers).into_iter().collect()
}

/// The same, each as it went.
fn load_each(urls: &[String], headers: &Headers) -> Vec<Result<Media, String>> {
    let agent = agent();
    std::thread::scope(|scope| {
        let asked: Vec<_> = urls
            .iter()
            .map(|u| {
                let (agent, headers) = (&agent, headers);
                scope.spawn(move || fetch(agent, u, headers))
            })
            .collect();
        asked
            .into_iter()
            .map(|h| match h.join() {
                Ok(Ok((Playlist::Media(m), _))) => Ok(m),
                Ok(Ok(_)) => Err("a playlist of playlists, twice".to_string()),
                Ok(Err(e)) => Err(e),
                Err(_) => Err("a playlist couldn't be read".to_string()),
            })
            .collect()
    })
}

/// Segment `sequence` of a playlist.
fn by_sequence(m: &Media, sequence: u64) -> Option<&Segment> {
    let first = m.segments.first()?.sequence;
    let i = usize::try_from(sequence.checked_sub(first)?).ok()?;
    m.segments
        .get(i)
        .filter(|s| s.sequence == sequence)
        .or_else(|| m.segments.iter().find(|s| s.sequence == sequence))
}

/// Whether a variant's playlist lines up with another's: the same
/// segments, of the same durations, in the clear; as far as each goes
/// when they grow.
fn lines_up(m: &Media, with: &Media) -> bool {
    (m.segments.len() == with.segments.len() || !(m.ended && with.ended))
        && m.segments.iter().zip(&with.segments).all(|(a, b)| {
            a.sequence == b.sequence && (a.duration - b.duration).abs() < SAME_DURATION && plain(a)
        })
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
        let agent = agent();
        let first = fetch(&agent, url, &headers)?;
        let (media, at, offered, first) = match first {
            (Playlist::Master(variants), master_at) => {
                let v = choose(&variants)
                    .ok_or("the playlist offers no stream")?
                    .clone();
                let offered = ladder(&variants);
                let first = (Playlist::Master(variants), master_at);
                if v.separate_audio {
                    return Ok(Opened::Other(Fetched { first, media: None }));
                }
                let (playlist, at) = fetch(&agent, &v.uri, &headers)?;
                let Playlist::Media(media) = playlist else {
                    return Err("a playlist of playlists, twice".into());
                };
                (media, at, Some((offered, v)), Some(first))
            }
            (Playlist::Media(media), at) => (media, at, None, None),
        };
        let recording = (media.ended || media.event)
            && !media.segments.is_empty()
            && media.segments.iter().all(plain);
        if !recording {
            return Ok(Opened::Other(match (first, offered) {
                (Some(first), Some((_, v))) => Fetched {
                    first,
                    media: Some((v.uri, media)),
                },
                _ => Fetched {
                    first: (Playlist::Media(media), at),
                    media: None,
                },
            }));
        }
        let only = |v: Option<&Variant>| Variant {
            uri: at.clone(),
            bandwidth: v.map_or(0, |v| v.bandwidth),
            resolution: v.and_then(|v| v.resolution),
            codecs: v.map(|v| v.codecs.clone()).unwrap_or_default(),
            separate_audio: false,
        };
        let (mut variants, mut medias) = (vec![only(None)], vec![media.clone()]);
        if let Some((offered, chosen)) = offered {
            let others: Vec<String> = offered
                .iter()
                .filter(|v| v.uri != chosen.uri)
                .map(|v| v.uri.clone())
                .collect();
            let mut theirs = load_each(&others, &headers).into_iter();
            (variants, medias) = (Vec::new(), Vec::new());
            // The others that line up with the chosen one; one that can't
            // be read or doesn't is left out.
            for v in &offered {
                let m = match v.uri == chosen.uri {
                    true => media.clone(),
                    false => match theirs.next() {
                        Some(Ok(m)) if lines_up(&m, &media) => m,
                        Some(Ok(_)) => {
                            log::info!(
                                "hls: the {} b/s variant doesn't line up: left out",
                                v.bandwidth
                            );
                            continue;
                        }
                        Some(Err(e)) => {
                            log::info!("hls: the {} b/s variant: {e}; left out", v.bandwidth);
                            continue;
                        }
                        None => continue,
                    },
                };
                variants.push(v.clone());
                medias.push(m);
            }
            if variants.len() < 2 {
                (variants, medias) = (vec![only(Some(&chosen))], vec![media.clone()]);
            }
        }
        let best = variants
            .iter()
            .enumerate()
            .max_by_key(|(_, v)| v.bandwidth)
            .map_or(0, |(i, _)| i);
        let segs = &medias[best].segments;
        // The last segment's size, and the rate of a few spread over the
        // recording (its first minutes are often a still picture, of few
        // bytes), asked together: of the best variant, which sizes the
        // places.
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
        let rate = (variants[best].bandwidth as f64 / 8.0).max(measured) * ROOM;
        let rate = rate.max(MIN_RATE);
        let mut v = Self {
            at: best,
            variants,
            abr: Rate::default(),
            headers,
            cancel,
            rate,
            slots: Vec::new(),
            end_t: 0.0,
            last_size: 0,
            target_duration: media.target_duration.max(1.0),
            growing: !media.ended,
            duration_us: Arc::new(AtomicI64::new(0)),
            pos: 0,
            current: None,
            next: None,
            loading: None,
            loaded: Instant::now(),
        };
        v.append(&medias);
        if let Some(n) = last_size.filter(|_| v.slots.len() == segs.len()) {
            v.last_size = n;
            let last = v.slots.last_mut().unwrap();
            last.size = Some(n);
            last.variant = best;
        }
        log::info!(
            "hls: a recording of {} segments, {:.0} s{}, in {} variant{}; {:.0} bytes a second of room",
            v.slots.len(),
            v.end_t,
            if v.growing { ", still growing" } else { "" },
            v.variants.len(),
            if v.variants.len() > 1 { "s" } else { "" },
            v.rate
        );
        Ok(Opened::Recording(Box::new(v)))
    }

    /// Give the segments past the last slot that every variant has their
    /// places. False if one can't take a place: the recording stops there.
    fn append(&mut self, medias: &[Media]) -> bool {
        let after = self.slots.last().map(|s| s.sequence);
        let best = self.at.min(medias.len() - 1);
        for s in medias[best]
            .segments
            .iter()
            .filter(|s| after.is_none_or(|a| s.sequence > a))
        {
            let found: Option<Vec<&Segment>> =
                medias.iter().map(|m| by_sequence(m, s.sequence)).collect();
            // Not in every variant yet.
            let Some(found) = found else { break };
            if !found.iter().all(|f| plain(f)) {
                return false;
            }
            self.slots.push(Slot {
                uris: found.iter().map(|f| f.uri.clone()).collect(),
                sequence: s.sequence,
                start: self.offset_at(self.end_t),
                size: None,
                variant: self.at,
            });
            self.end_t += s.duration.max(0.0);
        }
        // Until its size is known, the last takes a whole place too.
        self.last_size = self.offset_at(self.end_t) - self.slots.last().map_or(0, |s| s.start);
        self.duration_us
            .store((self.end_t * 1e6) as i64, Ordering::Relaxed);
        true
    }

    /// What the playlists say now: segments with a new address (asked
    /// there from now on), segments added, the end. Whether there are
    /// new segments.
    fn take(&mut self, medias: Vec<Media>) -> bool {
        let first = self.slots.first().map_or(0, |s| s.sequence);
        for (v, m) in medias.iter().enumerate() {
            for seg in &m.segments {
                let Some(slot) = usize::try_from(seg.sequence.wrapping_sub(first))
                    .ok()
                    .and_then(|i| self.slots.get_mut(i))
                    .filter(|s| s.sequence == seg.sequence)
                else {
                    continue;
                };
                if let Some(uri) = slot.uris.get_mut(v).filter(|u| **u != seg.uri) {
                    *uri = seg.uri.clone();
                    if slot.variant == v {
                        slot.size = None;
                    }
                }
            }
        }
        let before = self.slots.len();
        if !self.append(&medias) {
            self.growing = false;
        }
        let new = self.slots.len() > before;
        if !new && medias.iter().all(|m| m.ended) {
            self.growing = false;
        }
        self.loaded = Instant::now();
        new
    }

    fn urls(&self) -> Vec<String> {
        self.variants.iter().map(|v| v.uri.clone()).collect()
    }

    fn offset_at(&self, t: f64) -> u64 {
        ((t * self.rate) as u64) / PACKET * PACKET
    }

    pub fn duration_us(&self) -> i64 {
        self.duration_us.load(Ordering::Relaxed)
    }

    /// Its length (µs) as it grows, for whoever shows it.
    pub fn duration(&self) -> Arc<AtomicI64> {
        self.duration_us.clone()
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

    fn open_later(&self, i: usize, v: usize) -> Opening {
        let (tx, rx) = mpsc::channel();
        let (uri, headers, cancel) = (
            self.slots[i].uris[v].clone(),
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

    /// Whether segment `i` has another address in variant `v` now.
    fn moved(&mut self, i: usize, v: usize) -> bool {
        let was = self.slots[i].uris[v].clone();
        match load(&self.urls(), &self.headers) {
            Ok(m) => {
                self.take(m);
                self.slots[i].uris[v] != was
            }
            Err(_) => false,
        }
    }

    /// Slot `i`'s stream, read from `rel`; None if the segment can't be had.
    fn stream(&mut self, i: usize, rel: u64) -> Option<&mut Stream> {
        if self.current.as_ref().is_none_or(|(c, _)| *c != i) {
            self.current = None;
            let (v, opened) = match self.next.take() {
                Some((n, v, rx)) if n == i => (v, rx.recv().unwrap_or_else(|e| Err(e.to_string()))),
                _ => {
                    let v = self.at;
                    let uri = &self.slots[i].uris[v];
                    let s = Stream::open_at(uri, self.headers.clone(), self.cancel.clone(), rel);
                    (v, s)
                }
            };
            if self.slots[i].variant != v {
                self.slots[i].variant = v;
                self.slots[i].size = None;
            }
            let opened = match opened {
                Err(e) if self.moved(i, v) => {
                    log::info!(
                        "hls: segment {} has moved ({e}): read at its new address",
                        self.slots[i].sequence
                    );
                    let uri = &self.slots[i].uris[v];
                    Stream::open_at(uri, self.headers.clone(), self.cancel.clone(), rel)
                }
                o => o,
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

    /// The variant to read the next segment in, from how fast the current
    /// one came.
    fn measure(&mut self) {
        let Some((_, s)) = &self.current else {
            return;
        };
        if self.variants.len() < 2 {
            return;
        }
        let (bytes, took) = s.fetched();
        let bandwidths: Vec<u64> = self.variants.iter().map(|v| v.bandwidth).collect();
        let secs = took.as_secs_f64();
        // How much is left to play isn't known here: the average decides.
        let then = self
            .abr
            .next(&bandwidths, self.at, bytes as usize, secs, f64::INFINITY);
        if then != self.at {
            log::info!(
                "hls: {} b/s from now on, {} b/s before ({bytes} bytes in {secs:.2} s)",
                bandwidths[then],
                bandwidths[self.at]
            );
            self.at = then;
        }
    }

    /// A growing playlist: read again in the background once in a while,
    /// what it says taken when it comes.
    fn refresh(&mut self) {
        if !self.growing {
            return;
        }
        if let Some(rx) = &self.loading {
            match rx.try_recv() {
                Ok(r) => {
                    self.loading = None;
                    match r {
                        Ok(m) => {
                            self.take(m);
                        }
                        Err(e) => {
                            log::info!("hls: reading the playlist again: {e}");
                            self.loaded = Instant::now();
                        }
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => self.loading = None,
            }
            return;
        }
        if self.loaded.elapsed().as_secs_f64() < self.target_duration * REFRESH {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let (urls, headers) = (self.urls(), self.headers.clone());
        if std::thread::Builder::new()
            .name("hls-playlist".into())
            .spawn(move || {
                let _ = tx.send(load(&urls, &headers));
            })
            .is_ok()
        {
            self.loading = Some(rx);
        }
    }

    /// Wait for a growing playlist to have more; false once it has ended.
    fn grow(&mut self) -> Result<bool, String> {
        self.loading = None;
        let since = Instant::now();
        while since.elapsed() < GIVE_UP {
            if (self.cancel)() {
                return Err("stopped".into());
            }
            if let Ok(m) = load(&self.urls(), &self.headers) {
                if self.take(m) {
                    return Ok(true);
                }
                if !self.growing {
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
        self.refresh();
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
            // Halfway through, the next one is opened, in the variant the
            // network allows.
            let half = self.slots[i].size.map_or(len, |n| n.min(len)) / 2;
            if rel + n as u64 >= half
                && i + 1 < self.slots.len()
                && self.next.as_ref().is_none_or(|(k, _, _)| *k != i + 1)
            {
                self.measure();
                self.next = Some((i + 1, self.at, self.open_later(i + 1, self.at)));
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
        let told = v.duration();
        let p = packets(&read_all(&mut v));
        let mut order: Vec<u8> = p.iter().flatten().copied().collect();
        order.dedup();
        assert_eq!(order, [1, 2, 3, 4], "the segment added read too");
        assert!(loads.load(Ordering::SeqCst) >= 3);
        assert_eq!(told.load(Ordering::Relaxed), 8_000_000, "its length grew");
    }

    #[test]
    fn a_growing_recording_is_read_again_while_it_plays() {
        let loads = Arc::new(AtomicU64::new(0));
        let l = loads.clone();
        let base = serve(move |path, _, _| match path {
            "/v.m3u8" => {
                let k = l.fetch_add(1, Ordering::SeqCst);
                let mut p =
                    "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-PLAYLIST-TYPE:EVENT\n".to_string();
                for n in 0..3 + k.min(1) {
                    p.push_str(&format!("#EXTINF:1,\n{n}.ts\n"));
                }
                (200, p.into_bytes())
            }
            _ => (200, vec![1; 188]),
        });
        let mut v = recording(&format!("{base}/v.m3u8"));
        let told = v.duration();
        assert_eq!(told.load(Ordering::Relaxed), 3_000_000);
        let mut buf = [0u8; 188];
        v.read(&mut buf).unwrap();
        // Read again after three target durations, in the background: its
        // answer is taken by a read that follows.
        std::thread::sleep(Duration::from_millis(3100));
        v.read(&mut buf).unwrap();
        assert!(
            wait(|| {
                v.read(&mut buf).unwrap();
                told.load(Ordering::Relaxed) == 4_000_000
            }),
            "its length grew before its end was read"
        );
    }

    /// `f`, until it is true or 3 s have passed.
    fn wait(mut f: impl FnMut() -> bool) -> bool {
        let since = Instant::now();
        while since.elapsed() < Duration::from_secs(3) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    #[test]
    fn a_segment_renamed_while_it_plays_is_read_at_its_new_address() {
        let loads = Arc::new(AtomicU64::new(0));
        let l = loads.clone();
        let base = serve(move |path, _, _| match path {
            "/v.m3u8" => {
                // Its sound cut after it was opened: Twitch's "-muted".
                let renamed = l.fetch_add(1, Ordering::SeqCst) > 0;
                let p = playlist(4, true);
                let p = if renamed {
                    p.replace("2.ts", "2-muted.ts")
                } else {
                    p
                };
                (200, p.into_bytes())
            }
            "/2.ts" => (404, Vec::new()),
            p => {
                let n: u64 = p
                    .trim_start_matches('/')
                    .trim_end_matches(".ts")
                    .trim_end_matches("-muted")
                    .parse()
                    .unwrap();
                (200, vec![n as u8 + 1; len(n)])
            }
        });
        let mut v = recording(&format!("{base}/v.m3u8"));
        let mut order: Vec<u8> = packets(&read_all(&mut v)).into_iter().flatten().collect();
        order.dedup();
        assert_eq!(order, [1, 2, 3, 4], "segment 2 read, not passed over");
    }

    #[test]
    fn a_variant_that_cant_be_read_or_doesnt_line_up_is_left_out_alone() {
        let base = serve(|path, _, _| {
            let variant = |p: &str, n: u8| {
                let mut s = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n".to_string();
                for n in 0..n {
                    s.push_str(&format!("#EXTINF:2,\n{p}{n}.ts\n"));
                }
                s.push_str("#EXT-X-ENDLIST\n");
                s.into_bytes()
            };
            match path {
                "/master.m3u8" => (
                    200,
                    b"#EXTM3U\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=1920x1080\nhi.m3u8\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\nmid.m3u8\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360\nodd.m3u8\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=100000,RESOLUTION=160x90\nlo.m3u8\n"
                        .to_vec(),
                ),
                "/hi.m3u8" => (200, variant("hi", 5)),
                "/mid.m3u8" => (404, vec![]),
                "/odd.m3u8" => (200, variant("odd", 4)),
                "/lo.m3u8" => (200, variant("lo", 5)),
                _ => (200, vec![1; 10 * 188]),
            }
        });
        let v = recording(&format!("{base}/master.m3u8"));
        let kept: Vec<u64> = v.variants.iter().map(|v| v.bandwidth).collect();
        assert_eq!(kept, [100000, 4000000]);
    }

    #[test]
    fn a_recording_comes_down_to_a_cheaper_variant_when_the_network_is_slow() {
        let base = serve(|path, range, _| {
            let variant = |p: &str| {
                let mut s = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n".to_string();
                for n in 0..5 {
                    s.push_str(&format!("#EXTINF:2,\n{p}{n}.ts\n"));
                }
                s.push_str("#EXT-X-ENDLIST\n");
                s.into_bytes()
            };
            match path {
                "/master.m3u8" => (
                    200,
                    b"#EXTM3U\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360\nhi.m3u8\n\
                    #EXT-X-STREAM-INF:BANDWIDTH=100000,RESOLUTION=160x90\nlo.m3u8\n"
                        .to_vec(),
                ),
                "/hi.m3u8" => (200, variant("hi")),
                "/lo.m3u8" => (200, variant("lo")),
                p => {
                    let n: u8 = p[3..].trim_end_matches(".ts").parse().unwrap();
                    if p.starts_with("/hi") {
                        // 100 kB in a second: 800 kb/s, for 1 Mb/s.
                        if range.is_some_and(|(_, end)| end.is_none()) {
                            std::thread::sleep(Duration::from_millis(1000));
                        }
                        (200, vec![n + 1; 532 * 188])
                    } else {
                        (200, vec![n + 101; 10 * 188])
                    }
                }
            }
        });
        let mut v = recording(&format!("{base}/master.m3u8"));
        assert_eq!(v.variants.len(), 2);
        let mut order: Vec<u8> = packets(&read_all(&mut v)).into_iter().flatten().collect();
        order.dedup();
        assert_eq!(
            order,
            [1, 102, 103, 104, 105],
            "the best first, then the cheaper one"
        );
    }
}
