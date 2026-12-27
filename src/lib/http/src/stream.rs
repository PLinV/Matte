//! A media file read over HTTP, as if it were local: any position can be
//! read, a thread reads ahead of the player, and a connection that drops or
//! stalls is opened again where it stopped.
//!
//! Reading never blocks on the network itself, only on the buffer, so
//! giving up (`cancel`) is immediate whatever the server does.
//!
//! A live stream ([`Stream::open_live`], an endless MPEG-TS) has no length
//! and no ranges: it is read as it comes, into a time-shift buffer
//! (`timeshift`) that never holds the connection up, and a connection that
//! drops is opened again on the stream as it is then (what aired meanwhile
//! is missed, the demuxer picks up at the next packet).

use crate::timeshift::{Buffer, Config};
use crate::{builder, with, Headers};
use std::collections::VecDeque;
use std::io::Read;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Read ahead of the player at most this far (2 s at 100 Mb/s).
const AHEAD: u64 = 24 << 20;
/// Kept behind the player: demuxers step back a little (MP4 that isn't
/// interleaved, Matroska cues).
const BEHIND: usize = 8 << 20;
/// A seek this far past the buffer waits for it instead of reconnecting.
const SKIP: u64 = 512 << 10;
/// A connection silent for this long is opened again.
const STALL: Duration = Duration::from_secs(6);
/// A read fails after this long without a byte, reconnections included.
const GIVE_UP: Duration = Duration::from_secs(30);

#[derive(Default)]
struct State {
    /// `buf` holds the bytes from `start`; the reader is at `pos`.
    buf: VecDeque<u8>,
    start: u64,
    pos: u64,
    /// The file's length, once known.
    len: Option<u64>,
    /// The server sent a part of the file when asked for one.
    ranges: bool,
    /// The connection that may write to `buf`; a seek elsewhere makes the
    /// older ones stop.
    generation: u64,
    /// It reached the end of the file, or failed for good.
    done: Option<Result<(), String>>,
    closed: bool,
}

impl State {
    fn end(&self) -> u64 {
        self.start + self.buf.len() as u64
    }

    /// Drop the bytes read and far enough behind not to be needed again.
    fn trim(&mut self) {
        let behind = (self.pos.saturating_sub(self.start) as usize).min(self.buf.len());
        if behind > BEHIND {
            self.buf.drain(..behind - BEHIND);
            self.start += (behind - BEHIND) as u64;
        }
    }
}

struct Inner {
    url: String,
    /// An endless stream: no ranges, its end is a dropped connection. What
    /// it sends goes there rather than in `State::buf`.
    live: Option<Arc<Buffer>>,
    headers: Headers,
    agent: ureq::Agent,
    state: Mutex<State>,
    cv: Condvar,
}

/// Whether the reader should give up now (the title is being closed).
pub type Cancel = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct Stream {
    inner: Arc<Inner>,
    cancel: Cancel,
}

impl Stream {
    /// Open and wait for the first bytes, so that a wrong address or an
    /// expired sign-in fails here, with its reason.
    pub fn open(url: &str, headers: Headers, cancel: Cancel) -> Result<Self, String> {
        Self::start(url, headers, cancel, None)
    }

    /// A live stream: read as it comes, never by range, kept as `keep`
    /// says; seeking only moves within what is kept.
    pub fn open_live(
        url: &str,
        headers: Headers,
        cancel: Cancel,
        keep: Config,
    ) -> Result<Self, String> {
        Self::start(url, headers, cancel, Some(Arc::new(Buffer::new(keep)?)))
    }

    fn start(
        url: &str,
        headers: Headers,
        cancel: Cancel,
        live: Option<Arc<Buffer>>,
    ) -> Result<Self, String> {
        let inner = Arc::new(Inner {
            url: url.into(),
            live,
            headers,
            agent: builder(Duration::from_secs(5))
                .timeout_read(STALL)
                .timeout_write(STALL)
                .build(),
            state: Mutex::default(),
            cv: Condvar::new(),
        });
        let s = Self { inner, cancel };
        s.connect(&mut s.inner.state.lock().unwrap(), 0);
        s.wait_for_data()?;
        Ok(s)
    }

    /// The file's length, if the server says.
    pub fn size(&self) -> Option<u64> {
        self.inner.state.lock().unwrap().len
    }

    /// A live stream's time-shift buffer.
    pub fn timeshift(&self) -> Option<Arc<Buffer>> {
        self.inner.live.clone()
    }

    pub fn position(&self) -> u64 {
        match &self.inner.live {
            Some(b) => b.position(),
            None => self.inner.state.lock().unwrap().pos,
        }
    }

    /// Read at the current position: 0 at the end of the file.
    pub fn read(&mut self, out: &mut [u8]) -> Result<usize, String> {
        if let Some(b) = &self.inner.live {
            return b.read(out, &*self.cancel);
        }
        if out.is_empty() || !self.wait_for_data()? {
            return Ok(0);
        }
        let mut st = self.inner.state.lock().unwrap();
        let from = (st.pos - st.start) as usize;
        let n = out.len().min(st.buf.len() - from);
        let (a, b) = st.buf.as_slices();
        let in_a = n.min(a.len().saturating_sub(from));
        if in_a > 0 {
            out[..in_a].copy_from_slice(&a[from..from + in_a]);
        }
        let b_from = from.saturating_sub(a.len());
        out[in_a..n].copy_from_slice(&b[b_from..b_from + (n - in_a)]);
        st.pos += n as u64;
        st.trim();
        drop(st);
        self.inner.cv.notify_all();
        Ok(n)
    }

    /// The next read is at `pos`.
    pub fn seek(&mut self, pos: u64) {
        if let Some(b) = &self.inner.live {
            // Nothing else of a live stream can be had: as near as it gets.
            return b.seek(pos);
        }
        let mut st = self.inner.state.lock().unwrap();
        let near = pos >= st.start && pos <= st.end() + SKIP && !matches!(st.done, Some(Err(_)));
        let past_end = st.len.is_some_and(|l| pos >= l);
        if near {
            st.pos = pos;
            st.trim();
        } else if past_end {
            // Nothing to read there: stop the connection, or it would see a
            // reader far ahead and buffer the whole file. A seek back opens
            // another.
            st.buf.clear();
            st.start = pos;
            st.pos = pos;
            st.generation += 1;
            st.done = Some(Ok(()));
        } else {
            self.connect(&mut st, pos);
        }
        drop(st);
        self.inner.cv.notify_all();
    }

    /// Drop the buffer and read from `pos` on a new connection.
    fn connect(&self, st: &mut State, pos: u64) {
        st.buf.clear();
        st.start = pos;
        st.pos = pos;
        st.done = None;
        st.generation += 1;
        let (inner, generation) = (self.inner.clone(), st.generation);
        // Not joined: one left behind by a seek or a close stops by itself
        // at its next byte, or when the connection times out.
        if let Err(e) = std::thread::Builder::new()
            .name("http".into())
            .spawn(move || inner.run(generation))
        {
            st.done = Some(Err(e.to_string()));
        }
    }

    /// Wait until there are bytes at `pos` (true) or the file ends (false).
    fn wait_for_data(&self) -> Result<bool, String> {
        if let Some(b) = &self.inner.live {
            return b.wait_data(&*self.cancel);
        }
        let mut st = self.inner.state.lock().unwrap();
        loop {
            if (self.cancel)() {
                return Err("stopped".into());
            }
            if st.pos >= st.start && st.pos < st.end() {
                return Ok(true);
            }
            if st.len.is_some_and(|l| st.pos >= l) {
                return Ok(false);
            }
            match &st.done {
                Some(Ok(())) => return Ok(false),
                Some(Err(e)) => return Err(e.clone()),
                None => {}
            }
            // Short: `cancel` has no way to wake us.
            st = self
                .inner
                .cv
                .wait_timeout(st, Duration::from_millis(50))
                .unwrap()
                .0;
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.inner.state.lock().unwrap().closed = true;
        self.inner.cv.notify_all();
        if let Some(b) = &self.inner.live {
            b.close();
        }
    }
}

enum Stop {
    /// Another connection took over, or the stream was closed.
    Replaced,
    End,
    /// Worth another try.
    Retry(String),
    /// No use trying again.
    Failed(String),
}

impl Inner {
    /// Fill the buffer from its end until the file's end, reconnecting.
    fn run(&self, generation: u64) {
        let mut last_byte = Instant::now();
        let mut wait = Duration::from_millis(250);
        loop {
            let before = Instant::now();
            let done = match self.one(generation, &mut last_byte) {
                Stop::Replaced => return,
                Stop::End => Ok(()),
                // Said here too: a demuxer may go on without what it asked
                // for (Matroska without its index reads through to a seek).
                Stop::Failed(e) => {
                    log::warn!("http: {e}");
                    Err(e)
                }
                Stop::Retry(e) if last_byte.elapsed() > GIVE_UP => {
                    log::warn!("http: {e}; giving up");
                    Err(e)
                }
                Stop::Retry(e) => {
                    log::warn!("http: {e}; connecting again");
                    if last_byte >= before {
                        wait = Duration::from_millis(250);
                    }
                    std::thread::sleep(wait);
                    wait = (wait * 2).min(Duration::from_secs(4));
                    continue;
                }
            };
            let mut st = self.state.lock().unwrap();
            if st.generation == generation {
                if let Some(b) = &self.live {
                    b.finish(done.clone());
                }
                st.done = Some(done);
            }
            drop(st);
            return self.cv.notify_all();
        }
    }

    /// One connection.
    fn one(&self, generation: u64, last_byte: &mut Instant) -> Stop {
        let from = {
            let st = self.state.lock().unwrap();
            if st.generation != generation || st.closed {
                return Stop::Replaced;
            }
            st.end()
        };
        let req = with(self.agent.get(&self.url), &self.headers);
        let req = if self.live.is_some() {
            req
        } else {
            req.set("Range", &format!("bytes={from}-"))
        };
        let resp = match req.call() {
            Ok(r) => r,
            Err(ureq::Error::Status(416, _)) => return Stop::End,
            Err(ureq::Error::Status(401 | 403, _)) => {
                return Stop::Failed("the server refused access; sign in again".into())
            }
            Err(ureq::Error::Status(404, _)) => {
                return Stop::Failed("the server doesn't have this file any more".into())
            }
            // Busy, or too many requests at once: not about this file.
            Err(ureq::Error::Status(s, _)) if s >= 500 || matches!(s, 408 | 425 | 429) => {
                return Stop::Retry(format!("the server answered {s}"))
            }
            Err(ureq::Error::Status(s, _)) => {
                return Stop::Failed(format!("the server answered {s}"))
            }
            Err(e) => return Stop::Retry(crate::Error::from(e).to_string()),
        };
        let partial = resp.status() == 206;
        let total = match resp.status() {
            // Whatever it sends follows what was read before.
            _ if self.live.is_some() => None,
            206 => {
                let Some((start, total)) = resp.header("Content-Range").and_then(content_range)
                else {
                    return Stop::Failed("the server sent a bad range".into());
                };
                if start != from {
                    return Stop::Failed("the server sent another part of the file".into());
                }
                total
            }
            // The whole file: fine from the start only.
            _ if from == 0 => resp.header("Content-Length").and_then(|l| l.parse().ok()),
            // It could before: a proxy on the way, this once.
            _ if self.state.lock().unwrap().ranges => {
                return Stop::Retry("the server sent the whole file, not the part asked for".into())
            }
            _ => return Stop::Failed("the server can't seek in this file".into()),
        };
        {
            let mut st = self.state.lock().unwrap();
            if st.generation == generation && total.is_some() {
                st.len = total;
            }
            st.ranges |= partial;
        }
        let mut body = resp.into_reader();
        let mut chunk = vec![0u8; 128 << 10];
        loop {
            let n = match body.read(&mut chunk) {
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Stop::Retry(e.to_string()),
            };
            let mut st = self.state.lock().unwrap();
            if st.generation != generation || st.closed {
                return Stop::Replaced;
            }
            if n == 0 && self.live.is_some() {
                return Stop::Retry("the stream ended".into());
            }
            if let Some(b) = &self.live {
                // Never held up: the stream must be drained at its pace.
                drop(st);
                b.push(&chunk[..n]);
                *last_byte = Instant::now();
                continue;
            }
            if n == 0 {
                return match st.len {
                    Some(l) if st.end() < l => Stop::Retry("the connection closed early".into()),
                    _ => Stop::End,
                };
            }
            // A server that sends more than it said is cut there.
            let room = st.len.map_or(n as u64, |l| l.saturating_sub(st.end()));
            st.buf.extend(&chunk[..n.min(room as usize)]);
            self.cv.notify_all();
            if n as u64 >= room && st.len.is_some() {
                return Stop::End;
            }
            // Far enough ahead: let the player catch up.
            while st.end().saturating_sub(st.pos) > AHEAD {
                st = self.cv.wait(st).unwrap();
                if st.generation != generation || st.closed {
                    return Stop::Replaced;
                }
            }
            drop(st);
            *last_byte = Instant::now();
        }
    }
}

/// "bytes 5-9/10" as (5, Some(10)).
fn content_range(h: &str) -> Option<(u64, Option<u64>)> {
    let (range, total) = h.trim().strip_prefix("bytes ")?.split_once('/')?;
    Some((
        range.split_once('-')?.0.trim().parse().ok()?,
        total.trim().parse().ok(),
    ))
}

#[cfg(test)]
mod tests;
