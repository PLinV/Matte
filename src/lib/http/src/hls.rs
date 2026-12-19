//! HLS (RFC 8216) read as one stream of bytes, for live TV (decision 0034):
//! the playlist is read and reloaded here, its segments fetched in order,
//! decrypted when they are AES-128, and handed on one after the other, as
//! the bytes of one endless MPEG-TS (or fragmented MP4, after its
//! initialisation section). FFmpeg reads them as it reads any stream, with
//! no network of its own (decision 0024).
//!
//! A live playlist is joined three segments and 10 s from its end, and reloaded
//! once its last segment's duration has passed since the load began; its
//! segments go into a time-shift
//! buffer (`timeshift`), on a time line made of their durations. A
//! playlist with an end (a recording) is read from its start to its end,
//! no faster than it is read. Seeking only moves within what is kept.
//!
//! Not yet: sound in a rendition of its own (`EXT-X-MEDIA` with a URI:
//! the variant then plays without it), SAMPLE-AES, choosing the variant
//! from the network's speed.

use crate::timeshift::{Buffer, Config};
use crate::{builder, with, Headers};
use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
use std::collections::HashMap;
use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A playlist that ends is fetched at most this far ahead of the player.
const AHEAD: u64 = 32 << 20;
/// A playlist larger than this is refused.
const PLAYLIST_LIMIT: u64 = 4 << 20;
/// A segment larger than this is refused.
const SEGMENT_LIMIT: u64 = 64 << 20;
/// A live playlist is joined at least this many segments from its end...
const LIVE_EDGE: usize = 3;
/// ...and at least this long: three of Twitch's 2 s segments leave too
/// little to ride out one slow download.
const LIVE_AHEAD: f64 = 10.0;
/// It fails after this long without a new byte.
const GIVE_UP: Duration = Duration::from_secs(30);
/// Variants taller than this aren't chosen when others are offered.
const MAX_HEIGHT: u32 = 2160;

/// Whether `url` names an HLS playlist (by its path's extension).
pub fn is_playlist_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_ascii_lowercase().ends_with(".m3u8")
}

/// Whether `bytes` (the start of an answer) are a playlist.
pub fn is_playlist(bytes: &[u8]) -> bool {
    let b = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let start = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    b[start..].starts_with(b"#EXTM3U")
}

// ------------------------------------------------------------ parsing ----

#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    pub uri: String,
    pub bandwidth: u64,
    pub resolution: Option<(u32, u32)>,
    pub codecs: String,
    /// Its sound is in another playlist (`AUDIO` names a group whose
    /// renditions have a URI).
    pub separate_audio: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Key {
    /// "AES-128"; "NONE" isn't kept.
    pub method: String,
    pub uri: String,
    pub iv: Option<[u8; 16]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub uri: String,
    pub sequence: u64,
    pub duration: f64,
    /// `EXT-X-BYTERANGE`: (length, offset).
    pub range: Option<(u64, u64)>,
    pub key: Option<Key>,
    /// The initialisation section before it (`EXT-X-MAP`): its URI and
    /// range.
    pub map: Option<(String, Option<(u64, u64)>)>,
    pub discontinuity: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Media {
    pub target_duration: f64,
    pub segments: Vec<Segment>,
    /// `EXT-X-ENDLIST`: nothing will be added.
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Playlist {
    Master(Vec<Variant>),
    Media(Media),
}

/// `KEY=VALUE,KEY="VALUE, with commas"`.
fn attributes(s: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        let Some((key, after)) = rest.split_once('=') else {
            break;
        };
        let (value, after) = if let Some(q) = after.strip_prefix('"') {
            match q.find('"') {
                Some(e) => (&q[..e], q[e + 1..].trim_start_matches(',')),
                None => (q, ""),
            }
        } else {
            match after.find(',') {
                Some(e) => (&after[..e], &after[e + 1..]),
                None => (after, ""),
            }
        };
        out.insert(key.trim().to_ascii_uppercase(), value.to_string());
        rest = after.trim_start();
    }
    out
}

/// "1000@200" or "1000" (after `last_end`): (length, offset).
fn byterange(s: &str, last_end: u64) -> Option<(u64, u64)> {
    let (len, off) = match s.split_once('@') {
        Some((l, o)) => (l.trim().parse().ok()?, o.trim().parse().ok()?),
        None => (s.trim().parse().ok()?, last_end),
    };
    Some((len, off))
}

fn iv(s: &str) -> Option<[u8; 16]> {
    let hex = s
        .trim()
        .strip_prefix("0x")
        .or_else(|| s.trim().strip_prefix("0X"))?;
    let hex = format!("{hex:0>32}");
    let mut out = [0u8; 16];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Read a playlist; its URIs resolved against `base` (where it came from).
pub fn parse(text: &str, base: &url::Url) -> Result<Playlist, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next() != Some("#EXTM3U") {
        return Err("not an HLS playlist".into());
    }
    let resolve = |u: &str| -> Result<String, String> {
        base.join(u)
            .map(|u| u.to_string())
            .map_err(|e| format!("a bad address in the playlist: {e}"))
    };
    let mut variants = Vec::new();
    let mut audio_with_uri: Vec<String> = Vec::new();
    let mut pending_variant: Option<HashMap<String, String>> = None;
    let mut media = Media::default();
    let mut sequence = 0u64;
    let mut duration = 0.0;
    let mut range = None;
    let mut last_end = 0u64;
    let mut key: Option<Key> = None;
    let mut map = None;
    let mut discontinuity = false;
    let mut is_media = false;
    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            let (name, value) = tag.split_once(':').unwrap_or((tag, ""));
            match name {
                "EXT-X-STREAM-INF" => pending_variant = Some(attributes(value)),
                "EXT-X-MEDIA" => {
                    let a = attributes(value);
                    if a.get("TYPE").map(String::as_str) == Some("AUDIO") && a.contains_key("URI") {
                        if let Some(g) = a.get("GROUP-ID") {
                            audio_with_uri.push(g.clone());
                        }
                    }
                }
                "EXT-X-TARGETDURATION" => {
                    is_media = true;
                    media.target_duration = value.trim().parse().unwrap_or(6.0);
                }
                "EXT-X-MEDIA-SEQUENCE" => sequence = value.trim().parse().unwrap_or(0),
                "EXTINF" => {
                    is_media = true;
                    duration = value
                        .split(',')
                        .next()
                        .unwrap_or("0")
                        .trim()
                        .parse()
                        .unwrap_or(0.0);
                }
                "EXT-X-BYTERANGE" => range = byterange(value, last_end),
                "EXT-X-KEY" => {
                    let a = attributes(value);
                    key = match a.get("METHOD").map(String::as_str) {
                        Some("NONE") | None => None,
                        Some(m) => Some(Key {
                            method: m.to_string(),
                            uri: resolve(a.get("URI").map_or("", String::as_str))?,
                            iv: a.get("IV").and_then(|v| iv(v)),
                        }),
                    };
                }
                "EXT-X-MAP" => {
                    let a = attributes(value);
                    if let Some(u) = a.get("URI") {
                        let r = a.get("BYTERANGE").and_then(|r| byterange(r, 0));
                        map = Some((resolve(u)?, r));
                    }
                }
                "EXT-X-DISCONTINUITY" => discontinuity = true,
                "EXT-X-ENDLIST" => media.ended = true,
                _ => {}
            }
            continue;
        }
        // A URI.
        if let Some(a) = pending_variant.take() {
            variants.push((
                Variant {
                    uri: resolve(line)?,
                    bandwidth: a.get("BANDWIDTH").and_then(|b| b.parse().ok()).unwrap_or(0),
                    resolution: a.get("RESOLUTION").and_then(|r| {
                        let (w, h) = r.split_once(['x', 'X'])?;
                        Some((w.parse().ok()?, h.parse().ok()?))
                    }),
                    codecs: a.get("CODECS").cloned().unwrap_or_default(),
                    separate_audio: false,
                },
                a.get("AUDIO").cloned(),
            ));
            continue;
        }
        if let Some((len, off)) = range {
            last_end = off + len;
        }
        media.segments.push(Segment {
            uri: resolve(line)?,
            sequence,
            duration,
            range: range.take(),
            key: key.clone(),
            map: map.clone(),
            discontinuity: std::mem::take(&mut discontinuity),
        });
        sequence += 1;
    }
    if !variants.is_empty() && !is_media {
        return Ok(Playlist::Master(
            variants
                .into_iter()
                .map(|(mut v, group)| {
                    v.separate_audio = group.is_some_and(|g| audio_with_uri.contains(&g));
                    v
                })
                .collect(),
        ));
    }
    if media.target_duration <= 0.0 {
        media.target_duration = 6.0;
    }
    Ok(Playlist::Media(media))
}

/// The variant to play: the best one up to 2160 lines whose sound is in
/// it, else the best of those whose sound isn't (then played without).
pub fn choose(variants: &[Variant]) -> Option<&Variant> {
    let fits = |v: &&Variant| v.resolution.is_none_or(|(_, h)| h <= MAX_HEIGHT);
    let best = |muxed: bool| {
        variants
            .iter()
            .filter(fits)
            .filter(|v| v.separate_audio != muxed)
            .max_by_key(|v| v.bandwidth)
    };
    best(true)
        .or_else(|| best(false))
        .or_else(|| variants.iter().max_by_key(|v| v.bandwidth))
}

/// Where a live playlist is joined: `LIVE_EDGE` segments and `LIVE_AHEAD`
/// seconds from its end, or its start if it is shorter.
fn live_start(segs: &[Segment]) -> u64 {
    let mut ahead = 0.0;
    for (n, seg) in segs.iter().rev().enumerate() {
        ahead += seg.duration;
        if n + 1 >= LIVE_EDGE && ahead >= LIVE_AHEAD {
            return seg.sequence;
        }
    }
    segs.first().map_or(0, |s| s.sequence)
}

// ------------------------------------------------------------ reading ----

struct Inner {
    headers: Headers,
    agent: ureq::Agent,
    buf: Arc<Buffer>,
}

/// An HLS playlist's segments, one after the other, as a stream.
pub struct Stream {
    inner: Arc<Inner>,
    cancel: crate::stream::Cancel,
}

/// Why fetching stopped.
enum Stop {
    Closed,
    Failed(String),
    /// The server no longer has it (404, 410): no use asking again.
    Gone(String),
}

impl Inner {
    fn closed(&self) -> bool {
        self.buf.is_closed()
    }

    /// GET `url` (a `range` of it), whole: (its bytes, where it ended up
    /// after redirects).
    fn get(
        &self,
        url: &str,
        range: Option<(u64, u64)>,
        limit: u64,
    ) -> Result<(Vec<u8>, String), Stop> {
        let mut req = with(self.agent.get(url), &self.headers);
        if let Some((len, off)) = range {
            req = req.set(
                "Range",
                &format!("bytes={off}-{}", off + len.saturating_sub(1)),
            );
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(401 | 403, _)) => {
                return Err(Stop::Failed("the server refused access".into()))
            }
            Err(ureq::Error::Status(s @ (404 | 410), _)) => {
                return Err(Stop::Gone(format!("the server answered {s}")))
            }
            Err(e) => return Err(Stop::Failed(crate::Error::from(e).to_string())),
        };
        let at = resp.get_url().to_string();
        let mut out = Vec::new();
        resp.into_reader()
            .take(limit + 1)
            .read_to_end(&mut out)
            .map_err(|e| Stop::Failed(e.to_string()))?;
        if out.len() as u64 > limit {
            return Err(Stop::Failed("the server sent too much".into()));
        }
        Ok((out, at))
    }

    /// A segment's bytes, asked again when the network fails: a live one
    /// while it would still play in time (its own duration), one of a
    /// playlist that ends until `GIVE_UP`. Skipping it would jump over its
    /// seconds of picture and sound.
    fn segment(&self, seg: &Segment, ended: bool) -> Result<Vec<u8>, Stop> {
        let started = Instant::now();
        let patience = if ended {
            GIVE_UP
        } else {
            Duration::from_secs_f64(seg.duration.clamp(1.0, 10.0))
        };
        let mut wait = Duration::from_millis(250);
        loop {
            match self.get(&seg.uri, seg.range, SEGMENT_LIMIT) {
                Ok((b, _)) => return Ok(b),
                Err(Stop::Failed(e)) if started.elapsed() + wait < patience => {
                    log::warn!("hls: segment {}: {e}; again", seg.sequence);
                    self.pause(wait)?;
                    wait = (wait * 2).min(Duration::from_secs(2));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// The media playlist at `url`: (it, where it is).
    fn media(&self, url: &str) -> Result<(Media, String), Stop> {
        let (bytes, at) = self.get(url, None, PLAYLIST_LIMIT)?;
        let base = url::Url::parse(&at).map_err(|e| Stop::Failed(e.to_string()))?;
        match parse(&String::from_utf8_lossy(&bytes), &base).map_err(Stop::Failed)? {
            Playlist::Media(m) => Ok((m, at)),
            Playlist::Master(_) => Err(Stop::Failed("a playlist of playlists, twice".into())),
        }
    }

    /// Queue `bytes`, which play for `secs`. A live playlist's never
    /// wait (it comes at its pace); one that ends waits while the player
    /// is far enough behind.
    fn push(&self, bytes: &[u8], secs: f64, ended: bool) -> Result<(), Stop> {
        if ended && !self.buf.wait_room(AHEAD) {
            return Err(Stop::Closed);
        }
        if self.closed() {
            return Err(Stop::Closed);
        }
        self.buf
            .push_timed(bytes, Duration::from_secs_f64(secs.clamp(0.0, 3600.0)));
        Ok(())
    }

    /// Wait `d`, unless the stream is closed first.
    fn pause(&self, d: Duration) -> Result<(), Stop> {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if self.closed() {
                return Err(Stop::Closed);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }

    /// Fetch the segments of the playlist at `url` for as long as there
    /// are some.
    fn run(&self, url: String) -> Result<(), Stop> {
        let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
        let mut next: Option<u64> = None;
        let mut last_map: Option<(String, Option<(u64, u64)>)> = None;
        let mut last_progress = Instant::now();
        let mut failures = 0u32;
        loop {
            if self.closed() {
                return Err(Stop::Closed);
            }
            let loaded_at = Instant::now();
            let (media, _) = match self.media(&url) {
                Ok(m) => {
                    failures = 0;
                    m
                }
                Err(Stop::Failed(e)) if last_progress.elapsed() < GIVE_UP => {
                    failures += 1;
                    log::warn!("hls: the playlist: {e}; again");
                    self.pause(Duration::from_millis(500 * failures.min(8) as u64))?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            let segs = &media.segments;
            let first = segs.first().map(|s| s.sequence);
            let last = segs.last().map(|s| s.sequence);
            let start = match (next, first, last) {
                // Joined: near the live edge, or at the start of a
                // playlist that ends.
                (None, Some(_), Some(_)) if !media.ended => live_start(segs),
                (None, Some(f), _) => f,
                // Fallen behind: the segments missed are gone.
                (Some(n), Some(f), _) if n < f => {
                    log::warn!(
                        "hls: segments {n} to {} expired before they were read",
                        f - 1
                    );
                    f
                }
                (Some(n), _, _) => n,
                (None, None, _) => 0,
            };
            if next.is_none() {
                // Live is as far behind the edge as it was joined.
                let lag: f64 = segs
                    .iter()
                    .filter(|s| s.sequence >= start)
                    .map(|s| s.duration)
                    .sum();
                self.buf.set_lag(lag * 1000.0);
            }
            let mut got_new = false;
            for seg in segs.iter().filter(|s| s.sequence >= start) {
                if seg.discontinuity && next.is_some() {
                    log::info!("hls: a discontinuity at segment {}", seg.sequence);
                }
                if seg.map.is_some() && seg.map != last_map {
                    let (u, r) = seg.map.clone().unwrap();
                    let (init, _) = self.get(&u, r, SEGMENT_LIMIT)?;
                    self.push(&init, 0.0, media.ended)?;
                    last_map = seg.map.clone();
                }
                let bytes = match self.segment(seg, media.ended) {
                    Ok(b) => b,
                    Err(Stop::Failed(e) | Stop::Gone(e)) => {
                        // A live segment can expire between the playlist
                        // and the request, or keep failing: the next one.
                        log::warn!("hls: segment {}: {e}; skipped", seg.sequence);
                        next = Some(seg.sequence + 1);
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                let bytes = match &seg.key {
                    None => bytes,
                    Some(k) if k.method == "AES-128" => {
                        let key = match keys.get(&k.uri) {
                            Some(key) => *key,
                            None => {
                                let (b, _) = self.get(&k.uri, None, 64)?;
                                let key: [u8; 16] = b.as_slice().try_into().map_err(|_| {
                                    Stop::Failed(format!("a key of {} bytes, not 16", b.len()))
                                })?;
                                keys.insert(k.uri.clone(), key);
                                key
                            }
                        };
                        // Without an IV: the segment's sequence number.
                        let iv = k.iv.unwrap_or_else(|| {
                            let mut iv = [0u8; 16];
                            iv[8..].copy_from_slice(&seg.sequence.to_be_bytes());
                            iv
                        });
                        let mut b = bytes;
                        let n = cbc::Decryptor::<aes::Aes128>::new(&key.into(), &iv.into())
                            .decrypt_padded_mut::<Pkcs7>(&mut b)
                            .map_err(|_| Stop::Failed("a segment couldn't be decrypted".into()))?
                            .len();
                        b.truncate(n);
                        b
                    }
                    Some(k) => {
                        return Err(Stop::Failed(format!(
                            "this channel is encrypted with {}, which Matte can't read",
                            k.method
                        )))
                    }
                };
                self.push(&bytes, seg.duration, media.ended)?;
                next = Some(seg.sequence + 1);
                last_progress = Instant::now();
                got_new = true;
            }
            if next.is_none() {
                next = Some(start);
            }
            if media.ended && last.is_none_or(|l| next.unwrap_or(0) > l) {
                return Ok(());
            }
            if last_progress.elapsed() > GIVE_UP {
                return Err(Stop::Failed("the channel stopped sending".into()));
            }
            // Reloaded once the last segment's time has passed since this
            // load began, half that when it had nothing new: waiting the
            // target duration after the segments were fetched leaves a
            // playlist of short segments under a long target (Twitch: 2 s
            // and 6 s) behind its edge by more than it was joined.
            let step = segs
                .last()
                .map_or(media.target_duration, |s| s.duration)
                .clamp(0.5, media.target_duration.max(0.5));
            let wait = if got_new { step } else { step / 2.0 };
            let wait = (wait - loaded_at.elapsed().as_secs_f64()).clamp(0.0, 10.0);
            self.pause(Duration::from_secs_f64(wait))?;
        }
    }
}

impl Stream {
    /// Open the playlist at `url` (a master playlist: its variant chosen)
    /// and wait for the first segment.
    pub fn open(
        url: &str,
        headers: Headers,
        cancel: crate::stream::Cancel,
        keep: Config,
    ) -> Result<Self, String> {
        let inner = Arc::new(Inner {
            headers,
            agent: builder(Duration::from_secs(5))
                .timeout_read(Duration::from_secs(10))
                .timeout_write(Duration::from_secs(10))
                .build(),
            buf: Arc::new(Buffer::new(keep)?),
        });
        // The variant, from a master playlist.
        let (bytes, at) = inner.get(url, None, PLAYLIST_LIMIT).map_err(|e| match e {
            Stop::Failed(e) | Stop::Gone(e) => e,
            Stop::Closed => "stopped".into(),
        })?;
        let base = url::Url::parse(&at).map_err(|e| e.to_string())?;
        let media_url = match parse(&String::from_utf8_lossy(&bytes), &base)? {
            Playlist::Media(_) => at,
            Playlist::Master(variants) => {
                let v = choose(&variants).ok_or("the playlist offers no stream")?;
                log::info!(
                    "hls: {} variants; {} b/s{}{}",
                    variants.len(),
                    v.bandwidth,
                    v.resolution
                        .map(|(w, h)| format!(", {w}x{h}"))
                        .unwrap_or_default(),
                    if v.separate_audio {
                        ", its sound apart: played without it"
                    } else {
                        ""
                    }
                );
                v.uri.clone()
            }
        };
        let s = Self { inner, cancel };
        let inner = s.inner.clone();
        std::thread::Builder::new()
            .name("hls".into())
            .spawn(move || {
                let r = match inner.run(media_url) {
                    Ok(()) => Ok(()),
                    Err(Stop::Closed) => return,
                    Err(Stop::Failed(e) | Stop::Gone(e)) => Err(e),
                };
                inner.buf.finish(r);
            })
            .map_err(|e| e.to_string())?;
        s.wait_for_data()?;
        Ok(s)
    }

    /// The time-shift buffer the segments go into.
    pub fn timeshift(&self) -> Arc<Buffer> {
        self.inner.buf.clone()
    }

    pub fn position(&self) -> u64 {
        self.inner.buf.position()
    }

    /// Read at the current position: 0 at the end of a playlist that ends.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        self.inner.buf.read(out, &*self.cancel)
    }

    /// The next read is at `pos`, within what is kept.
    pub fn seek(&mut self, pos: u64) {
        self.inner.buf.seek(pos);
    }

    fn wait_for_data(&self) -> Result<bool, String> {
        self.inner.buf.wait_data(&*self.cancel)
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.inner.buf.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::BlockEncryptMut;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    fn base() -> url::Url {
        url::Url::parse("http://h/live/index.m3u8?t=1").unwrap()
    }

    #[test]
    fn a_master_playlist_and_the_variant_chosen() {
        let text = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"English\",URI=\"audio/en.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=900000,RESOLUTION=640x360,CODECS=\"avc1.4d401e,mp4a.40.2\"\n\
            low/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080,CODECS=\"avc1.640028,mp4a.40.2\"\n\
            https://cdn/hd.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=9000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\n\
            demuxed.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=40000000,RESOLUTION=7680x4320\n\
            8k.m3u8\n";
        let Playlist::Master(v) = parse(text, &base()).unwrap() else {
            panic!("a master playlist")
        };
        assert_eq!(v.len(), 4);
        assert_eq!(v[0].uri, "http://h/live/low/index.m3u8");
        assert_eq!(v[0].resolution, Some((640, 360)));
        assert!(v[2].separate_audio);
        assert_eq!(
            choose(&v).unwrap().uri,
            "https://cdn/hd.m3u8",
            "the best with its sound, up to 2160 lines"
        );
    }

    #[test]
    fn a_media_playlist_with_keys_ranges_and_an_end() {
        let text =
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MEDIA-SEQUENCE:100\n\
            #EXT-X-MAP:URI=\"init.mp4\"\n\
            #EXTINF:4.0,\nseg100.m4s\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"https://k/key\",IV=0x0102\n\
            #EXT-X-BYTERANGE:1000@0\n#EXTINF:3.5,title\nall.ts\n\
            #EXT-X-BYTERANGE:500\n#EXT-X-DISCONTINUITY\n#EXTINF:4,\nall.ts\n\
            #EXT-X-KEY:METHOD=NONE\n#EXTINF:4,\n/abs/s103.ts\n#EXT-X-ENDLIST\n";
        let Playlist::Media(m) = parse(text, &base()).unwrap() else {
            panic!("a media playlist")
        };
        assert_eq!(m.target_duration, 4.0);
        assert!(m.ended);
        let s = &m.segments;
        assert_eq!(s.len(), 4);
        assert_eq!((s[0].sequence, s[3].sequence), (100, 103));
        assert_eq!(s[0].map.as_ref().unwrap().0, "http://h/live/init.mp4");
        assert_eq!(s[0].key, None);
        let k = s[1].key.as_ref().unwrap();
        assert_eq!(k.uri, "https://k/key");
        assert_eq!(k.iv.unwrap()[14..], [1, 2]);
        assert_eq!(s[1].range, Some((1000, 0)));
        assert_eq!(s[2].range, Some((500, 1000)), "after the last range");
        assert!(s[2].discontinuity && !s[1].discontinuity);
        assert_eq!(s[3].key, None);
        assert_eq!(s[3].uri, "http://h/abs/s103.ts");
        assert!(is_playlist(b"\xEF\xBB\xBF  #EXTM3U\n"));
        assert!(!is_playlist(b"\x47\x40\x00"));
        assert!(is_playlist_url("http://x/a/Index.M3U8?token=1"));
        assert!(!is_playlist_url("http://x/live.ts"));
    }

    const KEY: [u8; 16] = [7; 16];

    fn segment(seq: u64) -> Vec<u8> {
        (0..10_000u32)
            .map(|i| (seq as u32 * 31 + i) as u8)
            .collect()
    }

    /// A live channel: segment n is published at second n / 4 (four a
    /// second), the playlist keeps the last five; odd segments are
    /// AES-128 with the sequence as IV. Needs "X-Key: k".
    fn serve_live(ranged: Arc<AtomicBool>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/live/index.m3u8", l.local_addr().unwrap());
        let t0 = Instant::now();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let ranged = ranged.clone();
                std::thread::spawn(move || {
                    let mut path = String::new();
                    let mut key = false;
                    for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                        let Ok(line) = line else { return };
                        if line.is_empty() {
                            break;
                        }
                        if i == 0 {
                            path = line.split(' ').nth(1).unwrap_or("").to_string();
                        }
                        let low = line.to_ascii_lowercase();
                        key |= low == "x-key: k";
                        if low.starts_with("range:") {
                            ranged.store(true, Ordering::SeqCst);
                        }
                    }
                    if !key {
                        let _ = s.write_all(b"HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n");
                        return;
                    }
                    let now = (t0.elapsed().as_millis() / 250) as u64 + 10;
                    let body: Vec<u8> = if path.ends_with(".m3u8") {
                        let first = now.saturating_sub(4);
                        let mut p = format!(
                            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
                        );
                        for n in first..=now {
                            if n % 2 == 1 {
                                p.push_str("#EXT-X-KEY:METHOD=AES-128,URI=\"/key\"\n");
                            } else {
                                p.push_str("#EXT-X-KEY:METHOD=NONE\n");
                            }
                            p.push_str(&format!("#EXTINF:0.25,\nseg/{n}.ts\n"));
                        }
                        p.into_bytes()
                    } else if path == "/key" {
                        KEY.to_vec()
                    } else if let Some(n) = path
                        .strip_prefix("/live/seg/")
                        .and_then(|p| p.strip_suffix(".ts"))
                    {
                        let n: u64 = n.parse().unwrap();
                        let plain = segment(n);
                        if n % 2 == 1 {
                            let mut iv = [0u8; 16];
                            iv[8..].copy_from_slice(&n.to_be_bytes());
                            let mut buf = plain.clone();
                            buf.resize(plain.len() + 16, 0);
                            cbc::Encryptor::<aes::Aes128>::new(&KEY.into(), &iv.into())
                                .encrypt_padded_mut::<Pkcs7>(&mut buf, plain.len())
                                .unwrap()
                                .to_vec()
                        } else {
                            plain
                        }
                    } else {
                        let _ = s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                        return;
                    };
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = s.write_all(&body);
                });
            }
        });
        url
    }

    #[test]
    fn a_live_channel_is_read_from_near_its_end_decrypted_and_reloaded() {
        let ranged = Arc::new(AtomicBool::new(false));
        let url = serve_live(ranged.clone());
        let headers = vec![("X-Key".to_string(), "k".to_string())];
        let mut s = Stream::open(&url, headers, Arc::new(|| false), Config::default()).unwrap();
        // 20 segments' worth: the playlist (6..=10 when joined) is
        // shorter than LIVE_AHEAD, so it starts at its first, 6 (a little
        // later if the test is slow), then
        // they follow in order, the odd ones decrypted, as they are
        // published (about five seconds).
        let mut got = vec![0u8; 20 * 10_000];
        let mut at = 0;
        while at < got.len() {
            at += s.read(&mut got[at..]).unwrap();
        }
        let first = (0u64..40)
            .find(|n| got[..10_000] == segment(*n)[..])
            .expect("a whole segment first");
        assert!((6..=8).contains(&first), "joined at {first}");
        for (k, chunk) in got.chunks(10_000).enumerate() {
            assert!(
                chunk == &segment(first + k as u64)[..],
                "segment {} in order, decrypted",
                first + k as u64
            );
        }
        assert!(!ranged.load(Ordering::SeqCst));
        drop(s);
    }

    #[test]
    fn a_live_channel_paused_keeps_coming_on_its_time_line() {
        let url = serve_live(Arc::new(AtomicBool::new(false)));
        let headers = vec![("X-Key".to_string(), "k".to_string())];
        let mut s = Stream::open(&url, headers, Arc::new(|| false), Config::default()).unwrap();
        let ts = s.timeshift();
        ts.arm();
        // Joined at the first of its five segments of 0.25 s.
        assert!((ts.lag() - 1250.0).abs() < 1.0, "{}", ts.lag());
        // Nobody reads for two seconds: the segments still come.
        std::thread::sleep(Duration::from_secs(2));
        let w = ts.window();
        assert!(w.edge_ms - w.start_ms >= 2000.0, "{w:?}");
        // Segment k (of 10 000 bytes) starts at k * 250 ms.
        assert_eq!(ts.offset_at(w.start_ms + 500.0), 20_000);
        let mut got = vec![0u8; 10_000];
        let mut at = 0;
        while at < got.len() {
            at += s.read(&mut got[at..]).unwrap();
        }
        let first = (0u64..40).find(|n| got[..] == segment(*n)[..]);
        assert!(first.is_some(), "from where it was");
    }

    #[test]
    fn refused_access_fails_at_open() {
        let url = serve_live(Arc::new(AtomicBool::new(false)));
        let e = Stream::open(&url, vec![], Arc::new(|| false), Config::default())
            .err()
            .unwrap();
        assert!(e.contains("refused"), "{e}");
    }

    #[test]
    fn a_playlist_that_ends_ends() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/vod.m3u8", l.local_addr().unwrap());
        let hits = Arc::new(AtomicU64::new(0));
        let h = hits.clone();
        std::thread::spawn(move || {
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let mut path = String::new();
                for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    if i == 0 {
                        path = line.split(' ').nth(1).unwrap_or("").to_string();
                    }
                }
                h.fetch_add(1, Ordering::SeqCst);
                let body: Vec<u8> = if path.ends_with(".m3u8") {
                    b"#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXTINF:2,\nb.ts\n#EXT-X-ENDLIST\n".to_vec()
                } else if path.ends_with("a.ts") {
                    vec![1; 1000]
                } else {
                    vec![2; 500]
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(&body);
            }
        });
        let mut s = Stream::open(&url, vec![], Arc::new(|| false), Config::default()).unwrap();
        let mut all = Vec::new();
        let mut buf = [0u8; 300];
        loop {
            match s.read(&mut buf).unwrap() {
                0 => break,
                n => all.extend_from_slice(&buf[..n]),
            }
        }
        assert_eq!(all.len(), 1500, "from its start to its end");
        assert!(all[..1000].iter().all(|b| *b == 1) && all[1000..].iter().all(|b| *b == 2));
        // Back within what is buffered.
        s.seek(10);
        assert_eq!(s.read(&mut buf[..1]).unwrap(), 1);
        assert_eq!(buf[0], 1);
    }

    /// A server answering each request with `answer(path, range, n)`, n
    /// counting the requests for that path: (status, whole body), sent
    /// in part for a Range. Its base address.
    fn serve(
        answer: impl Fn(&str, Option<(u64, Option<u64>)>, u64) -> (u16, Vec<u8>) + Send + 'static,
    ) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let mut counts: HashMap<String, u64> = HashMap::new();
            for s in l.incoming() {
                let Ok(mut s) = s else { return };
                let (mut path, mut range) = (String::new(), None);
                for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    if i == 0 {
                        path = line.split(' ').nth(1).unwrap_or("").to_string();
                    }
                    if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        let (a, b) = r.split_once('-').unwrap_or((r, ""));
                        range = a.trim().parse().ok().map(|a| (a, b.trim().parse().ok()));
                    }
                }
                let n = counts.entry(path.clone()).or_default();
                *n += 1;
                let (status, body) = answer(&path, range, *n);
                let (status, body, extra) = match (status, range) {
                    (200, Some((a, b))) if !path.ends_with(".m3u8") => {
                        let total = body.len() as u64;
                        if a >= total {
                            (
                                416,
                                Vec::new(),
                                format!("Content-Range: bytes */{total}\r\n"),
                            )
                        } else {
                            let end = b.map_or(total - 1, |b| b.min(total - 1));
                            let part = body[a as usize..=end as usize].to_vec();
                            (
                                206,
                                part,
                                format!("Content-Range: bytes {a}-{end}/{total}\r\n"),
                            )
                        }
                    }
                    (s, _) => (s, body, String::new()),
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(&body);
            }
        });
        base
    }

    #[test]
    fn a_live_playlist_is_joined_three_segments_and_ten_seconds_from_its_end() {
        let segs = |n: u64, d: f64| -> Vec<Segment> {
            (0..n)
                .map(|i| Segment {
                    uri: format!("http://h/{i}.ts"),
                    sequence: 100 + i,
                    duration: d,
                    range: None,
                    key: None,
                    map: None,
                    discontinuity: false,
                })
                .collect()
        };
        // Twitch: 2 s segments, fifteen of them; five make 10 s.
        assert_eq!(live_start(&segs(15, 2.0)), 110);
        // Long segments: three, whatever their length.
        assert_eq!(live_start(&segs(10, 6.0)), 107);
        // Shorter than that: from its start.
        assert_eq!(live_start(&segs(4, 2.0)), 100);
        assert_eq!(live_start(&[]), 0);
    }

    #[test]
    fn a_segment_that_fails_once_is_asked_again() {
        let base = serve(|path, _, n| {
            if path.ends_with(".m3u8") {
                let p = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\na.ts\n#EXTINF:2,\nb.ts\n#EXT-X-ENDLIST\n";
                (200, p.as_bytes().to_vec())
            } else if path.ends_with("a.ts") {
                (200, vec![1; 1000])
            } else if n == 1 {
                (503, Vec::new())
            } else {
                (200, vec![2; 500])
            }
        });
        let url = format!("{base}/vod.m3u8");
        let mut s = Stream::open(&url, vec![], Arc::new(|| false), Config::default()).unwrap();
        let mut all = Vec::new();
        let mut buf = [0u8; 300];
        loop {
            match s.read(&mut buf).unwrap() {
                0 => break,
                n => all.extend_from_slice(&buf[..n]),
            }
        }
        assert_eq!(all.len(), 1500, "b.ts is there, not skipped");
    }
}
