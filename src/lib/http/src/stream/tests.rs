use super::*;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn never() -> Cancel {
    Arc::new(|| false)
}

fn data(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

/// A range server. `cut`: each connection sends at most this much.
/// Counts its requests; needs the header "X-Key: k".
fn serve(file: Vec<u8>, cut: usize) -> (String, Arc<AtomicUsize>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/f", l.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let (c, file) = (count.clone(), Arc::new(file));
    std::thread::spawn(move || {
        for s in l.incoming() {
            let (mut s, c, file) = (s.unwrap(), c.clone(), file.clone());
            std::thread::spawn(move || {
                let mut from = 0usize;
                let mut key = false;
                for line in BufReader::new(s.try_clone().unwrap()).lines() {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    let low = line.to_ascii_lowercase();
                    if let Some(r) = low.strip_prefix("range: bytes=") {
                        from = r.trim_end_matches('-').parse().unwrap();
                    }
                    key |= low == "x-key: k";
                }
                c.fetch_add(1, Ordering::SeqCst);
                if !key {
                    let _ = s.write_all(
                        b"HTTP/1.1 401 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    return;
                }
                let total = file.len();
                let _ = write!(
                    s,
                    "HTTP/1.1 206 OK\r\nContent-Range: bytes {from}-{}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    total - 1,
                    total - from
                );
                let _ = s.write_all(&file[from..total.min(from.saturating_add(cut))]);
            });
        }
    });
    (url, count)
}

fn key() -> Headers {
    vec![("X-Key".into(), "k".into())]
}

fn read_n(s: &mut Stream, n: usize) -> Vec<u8> {
    let mut out = vec![0; n];
    let mut at = 0;
    while at < n {
        match s.read(&mut out[at..]).unwrap() {
            0 => break,
            k => at += k,
        }
    }
    out.truncate(at);
    out
}

#[test]
fn reads_whole_and_stops_at_the_end() {
    let d = data(3_000_000);
    let (url, _) = serve(d.clone(), usize::MAX);
    let mut s = Stream::open(&url, key(), never()).unwrap();
    assert_eq!(s.size(), Some(3_000_000));
    assert!(read_n(&mut s, 4_000_000) == d);
    assert_eq!(s.read(&mut [0; 10]).unwrap(), 0);
    // Past the end is the end, not an error.
    s.seek(5_000_000);
    assert_eq!(s.read(&mut [0; 10]).unwrap(), 0);
    s.seek(10);
    assert!(read_n(&mut s, 100) == d[10..110]);
}

#[test]
fn seeks_everywhere() {
    let d = data(60 << 20);
    let (url, count) = serve(d.clone(), usize::MAX);
    let mut s = Stream::open(&url, key(), never()).unwrap();
    for at in [
        0usize,
        59 << 20,
        5,
        30 << 20,
        (30 << 20) + 100_000,
        29 << 20,
        20 << 20,
    ] {
        s.seek(at as u64);
        assert!(read_n(&mut s, 200_000) == d[at..at + 200_000], "at {at}");
    }
    // The near one (30 MB + 100 kB) used the same connection.
    assert!(count.load(Ordering::SeqCst) <= 6, "{count:?}");
    // Sequential reading far past the buffer sizes, trimming as it goes.
    s.seek(0);
    assert!(read_n(&mut s, 60 << 20) == d);
}

#[test]
fn a_seek_past_the_end_buffers_nothing() {
    let d = data(60 << 20);
    let (url, _) = serve(d.clone(), usize::MAX);
    let mut s = Stream::open(&url, key(), never()).unwrap();
    s.seek(100 << 20);
    std::thread::sleep(Duration::from_millis(500));
    assert!(s.inner.state.lock().unwrap().buf.is_empty());
    assert_eq!(s.read(&mut [0; 10]).unwrap(), 0);
    s.seek(7);
    assert!(read_n(&mut s, 100) == d[7..107]);
}

#[test]
fn a_dropped_connection_is_picked_up_where_it_stopped() {
    let d = data(500_000);
    let (url, count) = serve(d.clone(), 200_000);
    let mut s = Stream::open(&url, key(), never()).unwrap();
    assert!(read_n(&mut s, 500_000) == d);
    assert_eq!(count.load(Ordering::SeqCst), 3);
}

/// A server (or a proxy on the way) that answers `odd` once, to the
/// second request: that is no reason to fail a file it was serving. A
/// Matroska file whose index can't be read makes each skip read
/// everything up to its target.
#[test]
fn a_passing_refusal_is_tried_again() {
    for odd in [
        "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "HTTP/1.1 200 OK\r\nContent-Length: 3000000\r\nConnection: close\r\n\r\n",
    ] {
        let d = data(3_000_000);
        let (inner, _) = serve(d.clone(), usize::MAX);
        let to = inner["http://".len()..].trim_end_matches("/f").to_string();
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/f", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for (n, s) in l.incoming().enumerate() {
                let (mut s, to) = (s.unwrap(), to.clone());
                std::thread::spawn(move || {
                    if n == 1 {
                        for line in BufReader::new(s.try_clone().unwrap()).lines() {
                            if line.map_or(true, |l| l.is_empty()) {
                                break;
                            }
                        }
                        let _ = s.write_all(odd.as_bytes());
                        return;
                    }
                    let mut up = std::net::TcpStream::connect(to).unwrap();
                    let (mut a, mut b) = (s.try_clone().unwrap(), up.try_clone().unwrap());
                    std::thread::spawn(move || std::io::copy(&mut a, &mut b));
                    let _ = std::io::copy(&mut up, &mut s);
                    let _ = s.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        let mut s = Stream::open(&url, key(), never()).unwrap();
        assert!(read_n(&mut s, 100) == d[..100]);
        // Far from what the first connection has sent, if it is slow; the
        // buffer is dropped so that it is asked for again in any case.
        s.connect(&mut s.inner.state.lock().unwrap(), 2_900_000);
        assert!(read_n(&mut s, 1000) == d[2_900_000..2_901_000], "{odd}");
    }
}

#[test]
fn refused_access_fails_at_open() {
    let (url, count) = serve(data(10), usize::MAX);
    let e = Stream::open(&url, vec![], never()).err().unwrap();
    assert!(e.contains("sign in"), "{e}");
    assert_eq!(count.load(Ordering::SeqCst), 1, "not tried again");
}

#[test]
fn cancel_is_immediate_when_the_server_stalls() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/f", l.local_addr().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let c = stop.clone();
    let t = std::thread::spawn(move || {
        Stream::open(&url, vec![], Arc::new(move || c.load(Ordering::SeqCst))).err()
    });
    std::thread::sleep(Duration::from_millis(200));
    let at = Instant::now();
    stop.store(true, Ordering::SeqCst);
    assert_eq!(t.join().unwrap().as_deref(), Some("stopped"));
    assert!(at.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_live_stream_goes_on_over_dropped_connections() {
    // Each connection sends the next 100 kB of an endless stream, no
    // length, then closes. Asked by range, it fails the test.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live.ts", l.local_addr().unwrap());
    let ranged = Arc::new(AtomicBool::new(false));
    let r = ranged.clone();
    std::thread::spawn(move || {
        for (n, s) in l.incoming().enumerate() {
            let mut s = s.unwrap();
            for line in BufReader::new(s.try_clone().unwrap()).lines() {
                let Ok(line) = line else { return };
                if line.is_empty() {
                    break;
                }
                if line.to_ascii_lowercase().starts_with("range:") {
                    r.store(true, Ordering::SeqCst);
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            let _ = s.write_all(&vec![n as u8; 100_000]);
        }
    });
    let mut s = Stream::open_live(&url, vec![], never(), Config::default()).unwrap();
    assert_eq!(s.size(), None);
    let got = read_n(&mut s, 350_000);
    assert_eq!(got.len(), 350_000, "not an end");
    assert_eq!(got[0], 0);
    assert_eq!(got[349_999], 3, "the fourth connection");
    assert!(!ranged.load(Ordering::SeqCst), "never by range");
    // Back within the buffer works; far ahead stays at its end.
    s.seek(300_000);
    assert_eq!(read_n(&mut s, 1)[0], 3);
    s.seek(1 << 40);
    let at = s.position();
    assert!(at > 300_001, "kept within what is buffered");
    let ts = s.timeshift().unwrap();
    assert!(
        at <= ts.offset_at(f64::MAX),
        "at its end (more may have come)"
    );
}

#[test]
fn a_live_stream_paused_is_kept_without_holding_the_connection_up() {
    // One connection sends 40 MB at once, more than was ever read
    // ahead before; nobody reads.
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live.ts", l.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let mut s = s.unwrap();
            c.fetch_add(1, Ordering::SeqCst);
            for line in BufReader::new(s.try_clone().unwrap()).lines() {
                if line.map_or(true, |l| l.is_empty()) {
                    break;
                }
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n");
            for k in 0..40u8 {
                let _ = s.write_all(&vec![k; 1 << 20]);
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
    let keep = Config {
        max_bytes: 256 << 20,
        ..Config::default()
    };
    let mut s = Stream::open_live(&url, vec![], never(), keep).unwrap();
    let ts = s.timeshift().unwrap();
    ts.arm();
    let at = Instant::now();
    while ts.usage().0 < 40 << 20 && at.elapsed() < Duration::from_secs(10) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(ts.usage().0, 40 << 20, "all of it kept");
    assert_eq!(count.load(Ordering::SeqCst), 1, "one connection");
    assert_eq!(read_n(&mut s, 1)[0], 0, "from where it was");
    s.seek(39 << 20);
    assert_eq!(read_n(&mut s, 1)[0], 39);
}

#[test]
fn content_range_header() {
    assert_eq!(content_range("bytes 5-9/10"), Some((5, Some(10))));
    assert_eq!(content_range("bytes 0-9/*"), Some((0, None)));
    assert_eq!(content_range("items 0-9/10"), None);
}
