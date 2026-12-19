//! What a live channel sends, kept so that it can be paused (decision
//! 0034, "Pausing live TV"): the fetching side appends as the stream comes
//! and never waits, the reading side reads anywhere in what is kept.
//!
//! Until it is armed (the viewer's first pause), only a little is kept
//! behind the reader, as before. Armed, everything is kept up to the limits
//! (bytes, minutes): the oldest goes first. A reader the oldest went past
//! (paused longer than what is kept) is moved forward to what is left, and
//! that is told (`take_pushed`).
//!
//! A time line goes with the bytes: when each part arrived (a stream that
//! comes at its pace) or where it is in the playlist (HLS, from its
//! segments' durations). That is what lets the player say how far behind
//! live it is and seek by time without reading timestamps.
//!
//! Kept in memory, or in one file of a fixed size written round and round
//! (`Store::Disk`): made when armed (what was kept in memory goes there),
//! removed with the buffer.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// Kept behind the reader until armed: demuxers step back a little.
const BEHIND: u64 = 8 << 20;
/// A mark on the time line at most this often (a stream that comes at its
/// pace).
const MARK_EVERY_MS: f64 = 250.0;
/// Memory is taken in chunks of this size.
const CHUNK: usize = 1 << 20;
/// The most kept in memory until armed, or when the file can't be made.
const RAM_UNARMED: u64 = 64 << 20;

/// Where what is kept goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Store {
    Ram,
    /// A file in this folder.
    Disk(PathBuf),
}

/// How much is kept once armed.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub store: Store,
    pub max_bytes: u64,
    pub max_age: Duration,
}

impl Default for Config {
    /// What a stream nobody pauses needs (a preview): a little, in memory.
    fn default() -> Self {
        Self {
            store: Store::Ram,
            max_bytes: 64 << 20,
            max_age: Duration::from_secs(60),
        }
    }
}

/// What is kept, on the time line (ms).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Window {
    /// The oldest byte kept.
    pub start_ms: f64,
    /// The newest, moving on in real time between arrivals.
    pub edge_ms: f64,
}

// ------------------------------------------------------------- storage --

enum Storage {
    /// Chunks of CHUNK bytes; chunk 0 starts at `first`, a multiple of
    /// CHUNK.
    Ram {
        chunks: VecDeque<Box<[u8]>>,
        first: u64,
    },
    /// Offset `o` is at `o % cap` in the file.
    File {
        file: std::fs::File,
        path: PathBuf,
        cap: u64,
    },
}

impl Storage {
    fn ram() -> Self {
        Self::Ram {
            chunks: VecDeque::new(),
            first: 0,
        }
    }

    /// A file of `cap` bytes in `dir`.
    fn file(dir: &Path, cap: u64) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        remove_stale(dir);
        let path = dir.join(format!("timeshift-{}.bin", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        let made = Self::File { file, path, cap };
        if let Self::File { file, .. } = &made {
            file.set_len(cap)?;
        }
        Ok(made)
    }

    /// Write `data` at `at` (where the last write ended, or past it after
    /// a `release`).
    fn write(&mut self, mut at: u64, mut data: &[u8]) -> std::io::Result<()> {
        match self {
            Self::Ram { chunks, first } => {
                while !data.is_empty() {
                    let k = ((at - *first) / CHUNK as u64) as usize;
                    while chunks.len() <= k {
                        chunks.push_back(vec![0u8; CHUNK].into_boxed_slice());
                    }
                    let o = ((at - *first) % CHUNK as u64) as usize;
                    let n = data.len().min(CHUNK - o);
                    chunks[k][o..o + n].copy_from_slice(&data[..n]);
                    (at, data) = (at + n as u64, &data[n..]);
                }
                Ok(())
            }
            Self::File { file, cap, .. } => {
                use std::os::unix::fs::FileExt;
                while !data.is_empty() {
                    let o = at % *cap;
                    let n = data.len().min((*cap - o) as usize);
                    file.write_all_at(&data[..n], o)?;
                    (at, data) = (at + n as u64, &data[n..]);
                }
                Ok(())
            }
        }
    }

    fn read(&self, mut at: u64, mut out: &mut [u8]) -> std::io::Result<()> {
        match self {
            Self::Ram { chunks, first } => {
                while !out.is_empty() {
                    let k = ((at - *first) / CHUNK as u64) as usize;
                    let o = ((at - *first) % CHUNK as u64) as usize;
                    let n = out.len().min(CHUNK - o);
                    out[..n].copy_from_slice(&chunks[k][o..o + n]);
                    (at, out) = (at + n as u64, &mut out[n..]);
                }
                Ok(())
            }
            Self::File { file, cap, .. } => {
                use std::os::unix::fs::FileExt;
                while !out.is_empty() {
                    let o = at % *cap;
                    let n = out.len().min((*cap - o) as usize);
                    file.read_exact_at(&mut out[..n], o)?;
                    (at, out) = (at + n as u64, &mut out[n..]);
                }
                Ok(())
            }
        }
    }

    /// Nothing before `start` is read again.
    fn release(&mut self, start: u64) {
        if let Self::Ram { chunks, first } = self {
            while *first + CHUNK as u64 <= start {
                chunks.pop_front();
                *first += CHUNK as u64;
            }
            if chunks.is_empty() {
                *first = start - start % CHUNK as u64;
            }
        }
    }

    /// Memory or disk in use.
    fn bytes(&self) -> u64 {
        match self {
            Self::Ram { chunks, .. } => (chunks.len() * CHUNK) as u64,
            Self::File { cap, .. } => *cap,
        }
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        if let Self::File { path, .. } = self {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Files left by a player that stopped without removing them.
fn remove_stale(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with("timeshift-") && name.ends_with(".bin") {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

// -------------------------------------------------------------- buffer --

/// A point of the time line: the byte at `offset` is at `t` ms.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Mark {
    offset: u64,
    t: f64,
}

struct State {
    storage: Storage,
    /// The most kept now.
    max_bytes: u64,
    /// Bytes `[start, end)` are kept; the reader is at `pos`.
    start: u64,
    end: u64,
    pos: u64,
    armed: bool,
    /// The time line, oldest first; `end` is at `end_t`.
    marks: VecDeque<Mark>,
    end_t: f64,
    /// When the last bytes came, and how far the edge may move on from
    /// `end_t` until more come (the stream's pace).
    last_push: Instant,
    slack_ms: f64,
    /// How far behind the edge playing "live" is (the pre-roll, or the
    /// segments a playlist is joined from).
    lag_ms: f64,
    /// The reader was moved forward since last asked.
    pushed: bool,
    done: Option<Result<(), String>>,
    closed: bool,
}

impl State {
    /// The time of `offset`, between the marks around it.
    fn t_at(&self, offset: u64) -> f64 {
        let end = Mark {
            offset: self.end,
            t: self.end_t,
        };
        let mut prev = match self.marks.front() {
            Some(m) => *m,
            None => return self.end_t,
        };
        if offset <= prev.offset {
            return prev.t;
        }
        for m in self.marks.iter().skip(1).chain(std::iter::once(&end)) {
            if offset < m.offset {
                let f = (offset - prev.offset) as f64 / (m.offset - prev.offset) as f64;
                return prev.t + f * (m.t - prev.t);
            }
            prev = *m;
        }
        self.end_t
    }

    /// The first byte at `t` or later, within what is kept.
    fn offset_at(&self, t: f64) -> u64 {
        let end = Mark {
            offset: self.end,
            t: self.end_t,
        };
        let mut prev: Option<Mark> = None;
        for m in self.marks.iter().chain(std::iter::once(&end)) {
            if t <= m.t {
                let o = match prev {
                    Some(p) if m.t > p.t => {
                        let f = (t - p.t) / (m.t - p.t);
                        p.offset + (f * (m.offset - p.offset) as f64) as u64
                    }
                    _ => m.offset,
                };
                return o.clamp(self.start, self.end);
            }
            prev = Some(*m);
        }
        self.end
    }

    /// The oldest kept now starts at `start` (or later).
    fn drop_before(&mut self, start: u64) {
        if start <= self.start {
            return;
        }
        self.start = start.min(self.end);
        while self.marks.len() >= 2 && self.marks[1].offset <= self.start {
            self.marks.pop_front();
        }
        if self.pos < self.start {
            self.pos = self.start;
            self.pushed = true;
        }
        self.storage.release(self.start);
    }

    fn edge(&self) -> f64 {
        self.end_t + (self.last_push.elapsed().as_secs_f64() * 1000.0).min(self.slack_ms)
    }
}

/// See the module's documentation. Shared by the thread that fetches and
/// the reader (and whoever asks where they are).
pub struct Buffer {
    config: Config,
    created: Instant,
    state: Mutex<State>,
    cv: Condvar,
}

impl Buffer {
    pub fn new(config: Config) -> Result<Self, String> {
        Ok(Self {
            created: Instant::now(),
            state: Mutex::new(State {
                storage: Storage::ram(),
                max_bytes: match config.store {
                    Store::Ram => config.max_bytes,
                    Store::Disk(_) => config.max_bytes.min(RAM_UNARMED),
                },
                start: 0,
                end: 0,
                pos: 0,
                armed: false,
                marks: VecDeque::new(),
                end_t: 0.0,
                last_push: Instant::now(),
                slack_ms: 0.0,
                lag_ms: 0.0,
                pushed: false,
                done: None,
                closed: false,
            }),
            cv: Condvar::new(),
            config,
        })
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    // ---------------------------------------------------- fetching side --

    /// Bytes as they arrive, now (a stream that comes at its pace).
    pub fn push(&self, bytes: &[u8]) {
        let t = self.created.elapsed().as_secs_f64() * 1000.0;
        self.append(bytes, t, t, 1000.0);
    }

    /// A segment of `duration` (a playlist's): it follows the last one on
    /// the time line, whenever it arrives.
    pub fn push_timed(&self, bytes: &[u8], duration: Duration) {
        let st = self.state.lock().unwrap();
        let t = st.end_t;
        drop(st);
        let d = duration.as_secs_f64() * 1000.0;
        self.append(bytes, t, t + d, d);
    }

    fn append(&self, bytes: &[u8], t0: f64, t1: f64, slack_ms: f64) {
        let mut st = self.state.lock().unwrap();
        if st.closed || bytes.is_empty() {
            return;
        }
        let n = bytes.len() as u64;
        let at = st.end;
        let new_end = at + n;
        // Room for it: the oldest goes. Of a part larger than everything
        // that is kept, only its end.
        let new_start = new_end.saturating_sub(st.max_bytes.max(1)).max(st.start);
        let skip = new_start.saturating_sub(at);
        if st
            .marks
            .back()
            .is_none_or(|m| t0 - m.t >= MARK_EVERY_MS || t1 > t0)
        {
            st.marks.push_back(Mark { offset: at, t: t0 });
        }
        st.end = new_end;
        st.end_t = t1;
        st.last_push = Instant::now();
        st.slack_ms = slack_ms;
        st.drop_before(new_start);
        if let Err(e) = st.storage.write(at + skip, &bytes[skip as usize..]) {
            log::error!("timeshift: {e}");
            st.done = Some(Err(format!("can't keep the channel: {e}")));
            drop(st);
            return self.cv.notify_all();
        }
        if st.armed {
            // Older than the limit: gone.
            let cutoff = st.end_t - self.config.max_age.as_secs_f64() * 1000.0;
            let o = st.offset_at(cutoff);
            st.drop_before(o);
        } else {
            let keep = st.pos.saturating_sub(BEHIND);
            st.drop_before(keep);
        }
        drop(st);
        self.cv.notify_all();
    }

    /// Wait while the reader is more than `ahead` behind the end (a
    /// playlist that ends need not be fetched faster than it is read).
    /// False once closed.
    pub fn wait_room(&self, ahead: u64) -> bool {
        let mut st = self.state.lock().unwrap();
        while st.end.saturating_sub(st.pos) > ahead && !st.closed {
            st = self
                .cv
                .wait_timeout(st, Duration::from_millis(200))
                .unwrap()
                .0;
        }
        !st.closed
    }

    /// Nothing more will come: the end (Ok), or why not.
    pub fn finish(&self, r: Result<(), String>) {
        let mut st = self.state.lock().unwrap();
        if st.done.is_none() {
            st.done = Some(r);
        }
        drop(st);
        self.cv.notify_all();
    }

    /// Nothing more is read nor kept: a file goes at once (the fetching
    /// thread may hold the buffer a moment longer).
    pub fn close(&self) {
        let mut st = self.state.lock().unwrap();
        st.closed = true;
        if matches!(st.storage, Storage::File { .. }) {
            st.storage = Storage::ram();
            (st.start, st.pos) = (st.end, st.end);
        }
        drop(st);
        self.cv.notify_all();
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    // ----------------------------------------------------- reading side --

    pub fn position(&self) -> u64 {
        self.state.lock().unwrap().pos
    }

    /// Wait until there are bytes at the reader (true) or it is all read
    /// (false). `cancel`: give up.
    pub fn wait_data(&self, cancel: &dyn Fn() -> bool) -> Result<bool, String> {
        let mut st = self.state.lock().unwrap();
        loop {
            if cancel() {
                return Err("stopped".into());
            }
            if st.pos < st.end {
                return Ok(true);
            }
            match &st.done {
                Some(Ok(())) => return Ok(false),
                Some(Err(e)) => return Err(e.clone()),
                None => {}
            }
            // Short: `cancel` has no way to wake us.
            st = self
                .cv
                .wait_timeout(st, Duration::from_millis(50))
                .unwrap()
                .0;
        }
    }

    /// Read at the reader's position: 0 at the end.
    pub fn read(&self, out: &mut [u8], cancel: &dyn Fn() -> bool) -> Result<usize, String> {
        if out.is_empty() || !self.wait_data(cancel)? {
            return Ok(0);
        }
        let mut st = self.state.lock().unwrap();
        // Moved forward meanwhile: from where it is now.
        let n = (out.len() as u64).min(st.end - st.pos) as usize;
        st.storage
            .read(st.pos, &mut out[..n])
            .map_err(|e| format!("can't read what was kept: {e}"))?;
        st.pos += n as u64;
        if !st.armed {
            let keep = st.pos.saturating_sub(BEHIND);
            st.drop_before(keep);
        }
        drop(st);
        self.cv.notify_all();
        Ok(n)
    }

    /// The next read is at `pos`, within what is kept.
    pub fn seek(&self, pos: u64) {
        let mut st = self.state.lock().unwrap();
        st.pos = pos.clamp(st.start, st.end);
        drop(st);
        self.cv.notify_all();
    }

    // ---------------------------------------------------------- control --

    /// Keep everything from now on, up to the limits.
    pub fn arm(&self) {
        let mut st = self.state.lock().unwrap();
        if !st.armed {
            st.armed = true;
            if let Store::Disk(dir) = &self.config.store {
                // What was kept in memory goes into the file.
                let moved = Storage::file(dir, self.config.max_bytes).and_then(|mut f| {
                    let (mut at, end) = (st.start, st.end);
                    let mut chunk = vec![0u8; CHUNK];
                    while at < end {
                        let n = ((end - at) as usize).min(CHUNK);
                        st.storage.read(at, &mut chunk[..n])?;
                        f.write(at, &chunk[..n])?;
                        at += n as u64;
                    }
                    Ok(f)
                });
                match moved {
                    Ok(f) => {
                        st.storage = f;
                        st.max_bytes = self.config.max_bytes;
                    }
                    Err(e) => {
                        log::warn!("timeshift: {}: {e}; kept in memory", dir.display());
                        return;
                    }
                }
            }
            log::info!(
                "timeshift: kept from now on, up to {} MB and {} min, {}",
                st.max_bytes >> 20,
                self.config.max_age.as_secs() / 60,
                match &self.config.store {
                    Store::Ram => "in memory".to_string(),
                    Store::Disk(d) => format!("in {}", d.display()),
                }
            );
        }
    }

    pub fn armed(&self) -> bool {
        self.state.lock().unwrap().armed
    }

    pub fn window(&self) -> Window {
        let st = self.state.lock().unwrap();
        Window {
            start_ms: st.t_at(st.start),
            edge_ms: st.edge(),
        }
    }

    /// Where `offset` is on the time line.
    pub fn t_at(&self, offset: u64) -> f64 {
        self.state.lock().unwrap().t_at(offset)
    }

    /// How much the reader has still to read, on the time line (ms).
    pub fn ahead_ms(&self) -> f64 {
        let st = self.state.lock().unwrap();
        (st.end_t - st.t_at(st.pos)).max(0.0)
    }

    /// Where the reader is on the time line.
    pub fn t_at_reader(&self) -> f64 {
        let st = self.state.lock().unwrap();
        st.t_at(st.pos)
    }

    /// The byte for `t` on the time line, within what is kept.
    pub fn offset_at(&self, t: f64) -> u64 {
        self.state.lock().unwrap().offset_at(t)
    }

    pub fn set_lag(&self, ms: f64) {
        self.state.lock().unwrap().lag_ms = ms;
    }

    /// How far behind the edge playing live is.
    pub fn lag(&self) -> f64 {
        self.state.lock().unwrap().lag_ms
    }

    /// The reader was moved forward (the oldest went past it) since last
    /// asked.
    pub fn take_pushed(&self) -> bool {
        std::mem::take(&mut self.state.lock().unwrap().pushed)
    }

    /// Bytes kept, and memory or disk used.
    pub fn usage(&self) -> (u64, u64) {
        let st = self.state.lock().unwrap();
        (st.end - st.start, st.storage.bytes())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn never() -> bool {
        false
    }

    fn data(from: u64, n: usize) -> Vec<u8> {
        (from..from + n as u64).map(|i| (i % 251) as u8).collect()
    }

    fn read_all(b: &Buffer, n: usize) -> Vec<u8> {
        let mut out = vec![0; n];
        let mut at = 0;
        while at < n {
            at += b.read(&mut out[at..], &never).unwrap();
        }
        out
    }

    fn cfg(max_bytes: u64, secs: u64) -> Config {
        Config {
            store: Store::Ram,
            max_bytes,
            max_age: Duration::from_secs(secs),
        }
    }

    #[test]
    fn the_fetching_side_never_waits_and_the_oldest_goes() {
        let b = Buffer::new(cfg(3 << 20, 600)).unwrap();
        b.arm();
        // Nobody reads: 10 MB go in at once, only the last 3 MB stay.
        let at = Instant::now();
        for k in 0..10u64 {
            b.push(&data(k << 20, 1 << 20));
        }
        assert!(at.elapsed() < Duration::from_secs(1), "never blocked");
        let (kept, used) = b.usage();
        assert_eq!(kept, 3 << 20);
        assert!(used <= 4 << 20, "chunks let go: {used}");
        // The reader was at 0: moved forward to the oldest kept.
        assert!(b.take_pushed());
        assert!(!b.take_pushed(), "told once");
        assert_eq!(b.position(), 7 << 20);
        assert!(read_all(&b, 1000) == data(7 << 20, 1000));
        // Anywhere in what is kept.
        b.seek(9 << 20);
        assert!(read_all(&b, 5000) == data(9 << 20, 5000));
        b.seek(0);
        assert_eq!(b.position(), 7 << 20, "kept within");
    }

    #[test]
    fn unarmed_it_keeps_only_a_little_behind_the_reader() {
        let b = Buffer::new(cfg(64 << 20, 600)).unwrap();
        b.push(&data(0, 20 << 20));
        read_all(&b, 20 << 20);
        assert_eq!(b.usage().0, BEHIND);
        assert!(!b.take_pushed());
    }

    #[test]
    fn the_oldest_goes_by_age_and_the_time_line_maps_offsets() {
        let b = Buffer::new(cfg(64 << 20, 10)).unwrap();
        b.arm();
        // Twenty 1 s segments of 1000 bytes: only the last 10 s stay.
        for k in 0..20u64 {
            b.push_timed(&data(k * 1000, 1000), Duration::from_secs(1));
        }
        let w = b.window();
        assert!((w.start_ms - 10_000.0).abs() < 1.0, "{w:?}");
        assert!(w.edge_ms >= 20_000.0 && w.edge_ms <= 21_000.0, "{w:?}");
        assert_eq!(b.offset_at(12_500.0), 12_500);
        assert_eq!(b.offset_at(0.0), 10_000, "within what is kept");
        assert!((b.t_at(15_250) - 15_250.0).abs() < 1.0);
        b.seek(12_500);
        assert!((b.t_at_reader() - 12_500.0).abs() < 1.0);
    }

    #[test]
    fn arrival_is_the_time_line_of_a_stream_at_its_pace() {
        let b = Buffer::new(cfg(64 << 20, 600)).unwrap();
        b.arm();
        for k in 0..6u64 {
            b.push(&data(k * 100, 100));
            std::thread::sleep(Duration::from_millis(100));
        }
        let t0 = b.t_at(0);
        let t5 = b.t_at(500);
        assert!((t5 - t0 - 500.0).abs() < 150.0, "{t0} {t5}");
        let o = b.offset_at(t0 + 300.0);
        assert!((200..=400).contains(&o), "{o}");
    }

    #[test]
    fn a_reader_waits_for_what_comes_and_the_end() {
        let b = std::sync::Arc::new(Buffer::new(Config::default()).unwrap());
        let w = b.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            w.push(b"abc");
            w.finish(Ok(()));
        });
        assert_eq!(read_all(&b, 3), b"abc");
        assert_eq!(b.read(&mut [0; 4], &never).unwrap(), 0);
        t.join().unwrap();
        assert!(b.read(&mut [0; 4], &|| true).is_err(), "given up");
    }

    #[test]
    fn the_file_store_wraps_and_is_removed() {
        let dir = std::env::temp_dir().join(format!("matte-timeshift-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        std::fs::write(dir.join("timeshift-1.bin"), b"left over").unwrap();
        let b = Buffer::new(Config {
            store: Store::Disk(dir.clone()),
            max_bytes: 1 << 20,
            max_age: Duration::from_secs(600),
        })
        .unwrap();
        b.push(&data(0, 300_000));
        assert!(
            dir.join("timeshift-1.bin").exists(),
            "in memory until armed"
        );
        b.arm();
        assert!(
            !dir.join("timeshift-1.bin").exists(),
            "a crash's file removed"
        );
        for k in 1..5u64 {
            b.push(&data(k * 300_000, 300_000));
        }
        // 1.5 MB in a 1 MB file: wrapped.
        assert_eq!(b.usage().0, 1 << 20);
        let from = 1_500_000 - (1 << 20);
        assert_eq!(b.position(), from);
        assert!(read_all(&b, 1 << 20) == data(from, 1 << 20));
        let files = || std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(files(), 1);
        drop(b);
        assert_eq!(files(), 0, "removed with the buffer");
        let _ = std::fs::remove_dir(&dir);
    }
}
