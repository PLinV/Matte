use super::*;
use std::path::PathBuf;

/// A file made by the ffmpeg CLI (`args` between the inputs and the
/// output). None without it.
fn make(name: &str, args: &[&str]) -> Option<String> {
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path: PathBuf = dir.join(name);
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI: skipped");
    }
    ok.then(|| path.to_string_lossy().into_owned())
}

fn srt(name: &str, text: &str) -> String {
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(
        &path,
        format!("1\n00:00:00,500 --> 00:00:02,500\n{text}\n\n"),
    )
    .unwrap();
    path.to_string_lossy().into_owned()
}

fn raw(uri: String, format: &str) -> SourceSpec {
    SourceSpec {
        format: Some(format.into()),
        frame_rate: Some((25, 1)),
        ..SourceSpec::new(uri)
    }
}

fn audio(uri: String, language: &str, default: bool) -> AudioSpec {
    AudioSpec {
        source: raw(uri, "ac3"),
        language: Some(language.into()),
        title: None,
        default,
    }
}

fn sub(uri: String, language: &str, audio: Vec<usize>) -> SubtitleSpec {
    SubtitleSpec {
        source: SourceSpec {
            format: Some("srt".into()),
            ..SourceSpec::new(uri)
        },
        language: Some(language.into()),
        title: None,
        default: false,
        forced: false,
        hearing_impaired: false,
        audio,
    }
}

/// Video as raw HEVC, and two sounds as raw AC-3: made once, the tests
/// run together.
fn clips() -> Option<(String, String, String)> {
    static CLIPS: std::sync::OnceLock<Option<(String, String, String)>> =
        std::sync::OnceLock::new();
    CLIPS
        .get_or_init(|| {
            let v = make(
                "v.hevc",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x240:rate=25:duration=3",
                    "-c:v",
                    "libx265",
                    "-f",
                    "hevc",
                ],
            )?;
            let a1 = make(
                "en.ac3",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=3",
                    "-f",
                    "ac3",
                ],
            )?;
            let a2 = make(
                "fr.ac3",
                &[
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=880:duration=3",
                    "-f",
                    "ac3",
                ],
            )?;
            Some((v, a1, a2))
        })
        .clone()
}

fn input(v: &str, a1: &str, a2: &str, subs: Vec<SubtitleSpec>) -> CustomInput {
    CustomInput {
        title: Some("A film".into()),
        duration_ms: Some(3000),
        live: false,
        video: Some(raw(v.into(), "hevc")),
        audio: vec![
            audio(a1.into(), "eng", false),
            audio(a2.into(), "fra", false),
        ],
        subtitles: subs,
        start: Default::default(),
    }
}

#[test]
fn separate_streams_play_on_one_timeline() {
    let Some((v, a1, a2)) = clips() else { return };
    let mut i = input(&v, &a1, &a2, vec![]);
    // The sound starts half a second late.
    i.audio[0].source.offset_ms = 500;
    let mut p = Pipeline::custom(i, Arc::new(|| false)).unwrap();
    let info = p.info();
    assert_eq!(info.video, Some((320, 240)));
    assert_eq!(info.title.as_deref(), Some("A film"));
    // Two sources, a duration none of them knows for the video: the
    // sound's (3 s + 0.5 s offset).
    assert!(
        info.duration_us
            .is_some_and(|d| (3_300_000..=3_700_000).contains(&d)),
        "{:?}",
        info.duration_us
    );
    let tracks = p.tracks();
    assert_eq!(
        tracks
            .iter()
            .filter(|t| t.audio)
            .map(|t| (t.id, t.codec.as_str(), t.language.as_deref()))
            .collect::<Vec<_>>(),
        [(0, "ac3", Some("eng")), (1, "ac3", Some("fra"))]
    );
    assert_eq!(p.selected().0, Some(0));
    p.set_video_output(320, 240);
    let (mut vf, mut af, mut first_audio, mut last_video) = (0, 0, None, -1);
    loop {
        match p.next_frame().unwrap() {
            Frame::Video(t) => {
                let t = t.unwrap();
                assert!(t > last_video, "video times go up: {t} after {last_video}");
                last_video = t;
                vf += 1;
            }
            Frame::Audio(t) => {
                first_audio.get_or_insert(t.unwrap());
                af += 1;
            }
            Frame::End => break,
        }
    }
    assert_eq!(vf, 75);
    assert!(af > 50);
    assert!(
        first_audio.is_some_and(|t| (450_000..=560_000).contains(&t)),
        "sound began at {first_audio:?}"
    );
    assert!(
        (2_900_000..=3_000_000).contains(&last_video),
        "{last_video}"
    );
    // Seeking puts both back: the video starts over (no timestamps), the
    // sound at the offset.
    p.seek(1_000_000).unwrap();
    let mut got = (false, false);
    while !(got.0 && got.1) {
        match p.next_frame().unwrap() {
            Frame::Video(Some(t)) if !got.0 => {
                assert!(t < 100_000);
                got.0 = true;
            }
            Frame::Audio(Some(t)) if !got.1 => {
                assert!(
                    (900_000..=1_100_000).contains(&t),
                    "sound after the seek at {t}"
                );
                got.1 = true;
            }
            Frame::End => panic!("ended before both came"),
            _ => {}
        }
    }
}

#[test]
fn each_audio_track_has_its_own_subtitles_that_change_live() {
    let Some((v, a1, a2)) = clips() else { return };
    let (en, fr, shared) = (
        srt("en.srt", "ENGLISH"),
        srt("fr.srt", "FRANCAIS"),
        srt("any.srt", "FOR ALL"),
    );
    let subs = vec![
        sub(en.clone(), "eng", vec![0]),
        sub(fr.clone(), "fra", vec![1]),
        sub(shared.clone(), "und", vec![]),
    ];
    let mut p =
        Pipeline::custom(input(&v, &a1, &a2, subs.clone()), Arc::new(|| false)).unwrap();
    let langs = |p: &Pipeline| {
        p.tracks()
            .iter()
            .filter(|t| !t.audio)
            .map(|t| t.language.clone().unwrap())
            .collect::<Vec<_>>()
    };
    // The English sound: its subtitles, and the ones for every sound.
    assert_eq!(langs(&p), ["eng", "und"]);
    assert!(
        p.take_subtitles().is_none(),
        "what is there at the start isn't a change"
    );
    let shown = p
        .tracks()
        .iter()
        .find(|t| !t.audio && t.language.as_deref() == Some("eng"))
        .unwrap()
        .id;
    p.select_subtitle(Some(shown)).unwrap();
    assert_eq!(p.selected().1, Some(shown));
    // The French sound: the list is another, and the one shown, which
    // doesn't go with it, goes off.
    p.select_audio(1, None).unwrap();
    assert_eq!(
        (langs(&p), p.selected()),
        (vec!["fra".to_string(), "und".to_string()], (Some(1), None))
    );
    let told = p.take_subtitles().expect("told");
    assert_eq!(told.len(), 2);
    assert!(p.take_subtitles().is_none(), "told once");
    // The list changes while it plays: one goes, one comes, one stays
    // (and keeps its id).
    let kept = p
        .tracks()
        .iter()
        .find(|t| !t.audio && t.language.as_deref() == Some("und"))
        .unwrap()
        .id;
    let de = sub(srt("de.srt", "DEUTSCH"), "deu", vec![1]);
    p.set_subtitles(&[subs[2].clone(), de]);
    assert_eq!(langs(&p), ["und", "deu"]);
    assert_eq!(
        p.tracks()
            .iter()
            .find(|t| !t.audio && t.language.as_deref() == Some("und"))
            .unwrap()
            .id,
        kept
    );
    assert_eq!(p.take_subtitles().map(|t| t.len()), Some(2));
    // The one that stays can be shown; taking it away turns it off.
    p.select_subtitle(Some(kept)).unwrap();
    p.set_subtitles(&[]);
    assert_eq!((langs(&p), p.selected().1), (vec![], None));
    assert!(p.take_subtitles().is_some());
    // A subtitle that can't be read isn't listed, the rest are.
    p.set_subtitles(&[
        sub("/nope/missing.srt".into(), "eng", vec![]),
        subs[2].clone(),
    ]);
    assert_eq!(langs(&p), ["und"]);
}

#[test]
fn a_default_subtitle_of_the_consumer_starts_shown() {
    let Some((v, a1, a2)) = clips() else { return };
    let mut forced = sub(srt("f.srt", "SIGNS"), "eng", vec![0]);
    forced.default = true;
    let p = Pipeline::custom(input(&v, &a1, &a2, vec![forced]), Arc::new(|| false)).unwrap();
    let id = p
        .default_subtitle()
        .expect("the default one fits the first sound");
    assert!(p.tracks().iter().any(|t| t.id == id && t.default));
    // Not with the other sound.
    let mut p = p;
    p.select_audio(1, None).unwrap();
    assert_eq!(p.default_subtitle(), None);
}

#[test]
fn sound_only_and_video_only_inputs_open() {
    let Some((v, a1, _)) = clips() else { return };
    let sound = CustomInput {
        audio: vec![audio(a1, "eng", false)],
        ..Default::default()
    };
    let p = Pipeline::custom(sound, Arc::new(|| false)).unwrap();
    assert_eq!((p.info().video, p.selected().0), (None, Some(0)));
    let picture = CustomInput {
        video: Some(raw(v, "hevc")),
        ..Default::default()
    };
    let p = Pipeline::custom(picture, Arc::new(|| false)).unwrap();
    assert_eq!(
        (p.info().video.is_some(), p.info().audio, p.selected().0),
        (true, None, None)
    );
    // Nothing, or something that isn't what it is said to be: refused.
    assert!(Pipeline::custom(CustomInput::default(), Arc::new(|| false)).is_err());
    let bad = CustomInput {
        audio: vec![audio("/nope/none.ac3".into(), "eng", false)],
        ..Default::default()
    };
    assert!(Pipeline::custom(bad, Arc::new(|| false)).is_err());
}

/// The header an app writes: 44.1 kHz stereo S16, of no known length.
fn live_wav_header() -> [u8; 44] {
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&2u16.to_le_bytes());
    h[24..28].copy_from_slice(&44_100u32.to_le_bytes());
    h[28..32].copy_from_slice(&176_400u32.to_le_bytes());
    h[32..34].copy_from_slice(&4u16.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
    h
}

/// An app's audio stream (decision 0041): a WAV header then samples,
/// written into a pipe as the app makes them, read as a sound-only
/// custom input with no length. It opens on the header and a little
/// sound, plays what comes, and ends when the app closes the pipe.
#[test]
fn an_apps_audio_stream_plays_from_a_pipe() {
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("stream.wav");
    let _ = std::fs::remove_file(&path);
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let p = path.clone();
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        let h = live_wav_header();
        f.write_all(&h).unwrap();
        // One second, in pieces of 100 ms, as an app would.
        let piece = vec![0x10u8; 17_640];
        for _ in 0..10 {
            f.write_all(&piece).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let input = CustomInput {
        live: true,
        audio: vec![AudioSpec {
            source: SourceSpec {
                format: Some("wav".into()),
                ..SourceSpec::new(path.to_string_lossy())
            },
            language: None,
            title: None,
            default: true,
        }],
        ..Default::default()
    };
    let mut p = Pipeline::custom(input, Arc::new(|| false)).expect("opens");
    assert_eq!((p.info().video, p.selected().0), (None, Some(0)));
    assert_eq!(p.set_audio_output(44_100, 2, 16).unwrap(), 2);
    let (mut bytes, mut last) = (0usize, -1i64);
    loop {
        match p.next_frame().unwrap() {
            Frame::Audio(t) => {
                if let Some(t) = t {
                    assert!(t > last, "times go up");
                    last = t;
                }
                bytes += p.audio().unwrap().len();
            }
            Frame::End => break,
            Frame::Video(_) => panic!("no video"),
        }
    }
    writer.join().unwrap();
    assert!(bytes > 0, "sound came through");
    assert!(
        (900_000..=1_000_000).contains(&last),
        "a second of it: last at {last}"
    );
}

/// The same stream made in real time (music): it opens on a little of
/// it, not on the seconds FFmpeg would read of a file. An app restarts
/// its stream at each skip and seek, so that wait would be silence.
#[test]
fn an_apps_audio_stream_opens_at_once() {
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("realtime.wav");
    let _ = std::fs::remove_file(&path);
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let p = path.clone();
    let writer = std::thread::spawn(move || {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.write_all(&live_wav_header()).unwrap();
        // Until the player closes it, 8 s at most.
        for _ in 0..80 {
            if f.write_all(&[0x10u8; 17_640]).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    let input = CustomInput {
        live: true,
        audio: vec![AudioSpec {
            source: SourceSpec {
                format: Some("wav".into()),
                ..SourceSpec::new(path.to_string_lossy())
            },
            language: None,
            title: None,
            default: true,
        }],
        ..Default::default()
    };
    let t = std::time::Instant::now();
    let mut p = Pipeline::custom(input, Arc::new(|| false)).expect("opens");
    let took = t.elapsed();
    assert_eq!(p.set_audio_output(44_100, 2, 16).unwrap(), 2);
    assert!(matches!(p.next_frame(), Ok(Frame::Audio(_))));
    drop(p);
    writer.join().unwrap();
    assert!(took < Duration::from_millis(1500), "opened after {took:?}");
}

/// An app-fed stream, as Cobalt's punch-out
/// player writes it: VP9 in IVF and AAC in ADTS, each into a pipe of
/// its own, in pieces. Both play, on one timeline, until the app closes
/// the pipes.
#[test]
fn an_apps_video_stream_plays_from_two_pipes() {
    let Some(v) = make(
        "app.ivf",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=2",
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-f",
            "ivf",
        ],
    ) else {
        return;
    };
    let Some(a) = make(
        "app.aac",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:a",
            "aac",
            "-f",
            "adts",
        ],
    ) else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    let fifo = |name: &str, from: String| {
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let p = path.clone();
        let writer = std::thread::spawn(move || {
            use std::io::Write;
            let bytes = std::fs::read(from).unwrap();
            let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
            for piece in bytes.chunks(4096) {
                if f.write_all(piece).is_err() {
                    return;
                }
            }
        });
        (path.to_string_lossy().into_owned(), writer)
    };
    let (vp, vw) = fifo("app-video.ivf", v);
    let (ap, aw) = fifo("app-audio.aac", a);
    let input = CustomInput {
        live: true,
        video: Some(SourceSpec {
            format: Some("ivf".into()),
            ..SourceSpec::new(vp)
        }),
        audio: vec![AudioSpec {
            source: SourceSpec {
                format: Some("aac".into()),
                ..SourceSpec::new(ap)
            },
            language: None,
            title: None,
            default: true,
        }],
        ..Default::default()
    };
    let mut p = Pipeline::custom(input, Arc::new(|| false)).expect("opens");
    assert!(p.info().video.is_some(), "it has a picture");
    p.set_video_output(320, 240);
    p.set_audio_output(48_000, 2, 16).unwrap();
    let (mut frames, mut last_v, mut last_a, mut sound) = (0, -1i64, -1i64, 0usize);
    loop {
        match p.next_frame().unwrap() {
            Frame::Video(Some(t)) => {
                assert!(t > last_v, "video times go up");
                last_v = t;
                frames += 1;
            }
            Frame::Audio(t) => {
                if let Some(t) = t {
                    last_a = last_a.max(t);
                }
                sound += p.audio().unwrap().len();
            }
            Frame::End => break,
            _ => {}
        }
    }
    vw.join().unwrap();
    aw.join().unwrap();
    assert!(frames >= 45, "two seconds of pictures: {frames}");
    assert!(sound > 0, "sound came through");
    assert!(
        (1_800_000..=2_100_000).contains(&last_v) && (1_800_000..=2_100_000).contains(&last_a),
        "both reach two seconds: video {last_v}, sound {last_a}"
    );
}

/// The first video frame from here on: its time.
fn next_video(p: &mut Pipeline) -> i64 {
    loop {
        match p.next_frame().unwrap() {
            Frame::Video(Some(t)) => return t,
            Frame::End => panic!("no more video"),
            _ => {}
        }
    }
}

#[test]
fn raw_video_reads_on_to_a_target_near_where_it_is() {
    let Some((v, a1, a2)) = clips() else { return };
    let mut p = Pipeline::custom(input(&v, &a1, &a2, vec![]), Arc::new(|| false)).unwrap();
    p.set_video_output(320, 240);
    let mut last = 0;
    while last < 2_000_000 {
        last = next_video(&mut p);
    }
    // A track switch seeks to where it plays, a little behind what was
    // read (the ring): the video reads on rather than start over.
    p.seek(1_600_000).unwrap();
    let t = next_video(&mut p);
    assert!(t > last, "read on: {t} after {last}");
    // Further on too.
    p.seek(2_600_000).unwrap();
    assert!(next_video(&mut p) > t);
    // Further behind than RAW_SLACK_US: only starting over gets there.
    p.seek(0).unwrap();
    let back = next_video(&mut p);
    assert!(back < 100_000, "started over: {back}");
}

#[test]
fn subtitles_follow_the_timeline_when_the_video_starts_late() {
    let Some(v) = make(
        "black.hevc",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=black:size=320x240:rate=25:duration=3",
            "-c:v",
            "libx265",
            "-f",
            "hevc",
        ],
    ) else {
        return;
    };
    // The cue is at 0.5-2.5 s on the timeline; the video starts at 1 s.
    let video = SourceSpec {
        offset_ms: 1000,
        ..raw(v, "hevc")
    };
    let input = CustomInput {
        video: Some(video),
        duration_ms: Some(4000),
        subtitles: vec![sub(srt("late.srt", "LATE VIDEO"), "eng", vec![])],
        ..Default::default()
    };
    let mut p = Pipeline::custom(input, Arc::new(|| false)).unwrap();
    let id = p.tracks().iter().find(|t| !t.audio).unwrap().id;
    p.select_subtitle(Some(id)).unwrap();
    let (w, h) = (320usize, 240usize);
    p.set_video_output(w as u32, h as u32);
    // Its only source, moved by its offset.
    let first = next_video(&mut p);
    assert!((1_000_000..1_050_000).contains(&first), "{first}");
    let mut lit = |at: i64| {
        while next_video(&mut p) < at {}
        let mut frame = vec![0u8; w * h * 4];
        p.video(&mut frame, w * 4).unwrap();
        frame
            .chunks(4)
            .filter(|px| px[0] > 200 && px[1] > 200 && px[2] > 200)
            .count()
    };
    // Shown from the video's start (1.2 s on the timeline), gone after
    // 2.5 s: not 1 s late, as the video source's own times would have it.
    assert!(lit(1_200_000) > 50, "shown at 1.2 s");
    assert_eq!(lit(2_800_000), 0, "gone at 2.8 s");
}

/// A server answering every request with `body`, after `delay`: its URL.
fn serve(body: String, delay: Duration) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let body = body.clone();
            std::thread::spawn(move || {
                let mut conn = conn;
                let mut req = Vec::new();
                let mut b = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    match conn.read(&mut b) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => req.extend_from_slice(&b[..n]),
                    }
                }
                std::thread::sleep(delay);
                let _ = write!(
                    conn,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://{addr}/sub.srt")
}

#[test]
fn a_subtitle_on_a_server_is_fetched_without_holding_up_the_decode_thread() {
    let Some((v, a1, a2)) = clips() else { return };
    let mut p = Pipeline::custom(input(&v, &a1, &a2, vec![]), Arc::new(|| false)).unwrap();
    let url = serve(
        "1\n00:00:00,500 --> 00:00:02,500\nFROM A SERVER\n\n".into(),
        Duration::from_millis(400),
    );
    let t = std::time::Instant::now();
    p.set_subtitles(&[sub(url.clone(), "deu", vec![])]);
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "set_subtitles waited for the server"
    );
    // Not listed until it is in.
    assert!(p.subtitles_loading() && p.take_subtitles().is_none());
    let t = std::time::Instant::now();
    while !p.poll_subtitles() {
        assert!(t.elapsed() < Duration::from_secs(5), "never fetched");
        std::thread::sleep(Duration::from_millis(10));
    }
    let told = p.take_subtitles().expect("told once in");
    assert_eq!(
        told.iter()
            .map(|t| t.language.as_deref())
            .collect::<Vec<_>>(),
        [Some("deu")]
    );
    assert!(!p.subtitles_loading());
    // The same list again: kept, not fetched again.
    p.set_subtitles(&[sub(url.clone(), "deu", vec![])]);
    assert!(!p.subtitles_loading() && p.take_subtitles().is_none());
    // Taken away while it loads: dropped when it comes in.
    let slow = serve(
        "1\n00:00:01,000 --> 00:00:02,000\nX\n\n".into(),
        Duration::from_millis(200),
    );
    p.set_subtitles(&[sub(slow, "ita", vec![])]);
    p.set_subtitles(&[]);
    std::thread::sleep(Duration::from_millis(500));
    p.poll_subtitles();
    assert!(p.tracks().iter().all(|t| t.audio));
    // At open, a server's subtitle is read before it returns.
    let input = input(&v, &a1, &a2, vec![sub(url, "deu", vec![])]);
    let p = Pipeline::custom(input, Arc::new(|| false)).unwrap();
    assert_eq!(p.tracks().iter().filter(|t| !t.audio).count(), 1);
}

#[test]
fn sidecar_subtitles_share_the_films_demuxer() {
    let Some(uri) = make(
        "shared.mkv",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x72:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=duration=3",
            "-c:v",
            "mpeg4",
            "-c:a",
            "aac",
        ],
    ) else {
        return;
    };
    let source = SourceSpec::new(uri.clone());
    let mut i = CustomInput {
        video: Some(source.clone()),
        audio: vec![AudioSpec {
            source,
            ..audio(uri, "eng", true)
        }],
        subtitles: vec![sub(srt("shared.srt", "Test"), "eng", vec![])],
        ..Default::default()
    };
    let mut p = Pipeline::custom(i.clone(), Arc::new(|| false)).unwrap();
    assert_eq!(p.parts.len(), 1);
    assert_eq!(p.audio, Some(0));
    assert_eq!(p.video, Some(0));
    assert_eq!(p.tracks().len(), 2);
    p.seek(1_000_000).unwrap();
    let (mut video, mut sound) = (false, false);
    while !(video && sound) {
        match p.next_frame().unwrap() {
            Frame::Video(_) => video = true,
            Frame::Audio(_) => sound = true,
            Frame::End => panic!("missing track after seek"),
        }
    }
    i.audio[0].source.offset_ms = 25;
    let separate = Pipeline::custom(i, Arc::new(|| false)).unwrap();
    assert_eq!(separate.parts.len(), 2);
}

#[test]
fn subtitle_sources_are_capped() {
    let Some((v, a1, a2)) = clips() else { return };
    let big =
        std::env::temp_dir().join(format!("matte-pipeline-big-{}.srt", std::process::id()));
    let f = std::fs::File::create(&big).unwrap();
    f.set_len(SUBTITLE_MAX_BYTES + 1).unwrap();
    let p = Pipeline::custom(
        input(
            &v,
            &a1,
            &a2,
            vec![sub(big.to_string_lossy().into_owned(), "eng", vec![])],
        ),
        Arc::new(|| false),
    )
    .unwrap();
    let _ = std::fs::remove_file(&big);
    assert!(p.tracks().iter().all(|t| t.audio), "too big: not read");
}

fn av(id: usize, audio: bool, external: bool) -> AvTrack {
    AvTrack {
        id,
        audio,
        codec: String::new(),
        language: None,
        title: None,
        channels: None,
        default: false,
        forced: false,
        hearing_impaired: false,
        bitmap: false,
        external,
    }
}

#[test]
fn an_audio_stream_is_found_by_its_place_in_the_file() {
    // A file: video 0, audio 1 and 2, subtitle 3, a subtitle file 10000.
    let tracks = [
        av(1, true, false),
        av(2, true, false),
        av(3, false, false),
        av(10000, false, true),
    ];
    assert_eq!(audio_stream_in(&tracks, 2), Some(2));
    // Not an audio stream, not there, or not a stream of the file.
    assert_eq!(audio_stream_in(&tracks, 3), None);
    assert_eq!(audio_stream_in(&tracks, 0), None);
    assert_eq!(audio_stream_in(&tracks, 10000), None);
}

#[test]
fn the_subtitles_a_title_starts_with_follow_the_choice() {
    let tracks = [av(1, true, false), av(3, false, false), av(4, false, false)];
    let ext = |n: usize| (n == 0).then_some(10000);
    let pick = |c| start_subtitle(c, &tracks, ext, Some(3));
    assert_eq!(pick(SubtitleChoice::Auto), Some(3));
    assert_eq!(pick(SubtitleChoice::Off), None);
    assert_eq!(pick(SubtitleChoice::Stream(4)), Some(4));
    assert_eq!(pick(SubtitleChoice::External(0)), Some(10000));
    // Naming no subtitle track: the player's own pick, not an error
    // (1 is audio).
    assert_eq!(pick(SubtitleChoice::Stream(9)), Some(3));
    assert_eq!(pick(SubtitleChoice::Stream(1)), Some(3));
    assert_eq!(pick(SubtitleChoice::External(5)), Some(3));
    assert_eq!(
        start_subtitle(SubtitleChoice::Stream(9), &tracks, ext, None),
        None
    );
}

/// A pipe's reader waits for its writer and what it writes, and no longer
/// than the title is open: one that never comes, or stops writing, must
/// not hold the player.
#[test]
fn a_pipe_is_waited_for_until_the_title_closes() {
    use matte_av::Source;
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("matte-pipeline-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("waited.wav");
    let _ = std::fs::remove_file(&path);
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let path = path.to_str().unwrap();
    assert!(Pipe::is_at(path));

    // Its writer comes late, and a pause between writes isn't the end.
    let p = path.to_string();
    let mut pipe = Pipe::open(path, Arc::new(|| false)).unwrap();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(60));
        let mut f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
        f.write_all(b"ab").unwrap();
        std::thread::sleep(Duration::from_millis(60));
        f.write_all(b"cd").unwrap();
    });
    let mut buf = [0u8; 8];
    assert_eq!(pipe.read(&mut buf), Ok(2));
    assert_eq!(pipe.read(&mut buf), Ok(2));
    assert_eq!(&buf[..2], b"cd");
    assert_eq!(pipe.read(&mut buf), Ok(0));
    assert_eq!(pipe.position(), 4);
    writer.join().unwrap();

    // Closed while nobody writes, then while a writer says nothing.
    for silent_writer in [false, true] {
        let until = std::time::Instant::now() + Duration::from_millis(80);
        let closed: Cancel = Arc::new(move || std::time::Instant::now() >= until);
        let mut pipe = Pipe::open(path, closed).unwrap();
        let _w = silent_writer.then(|| std::fs::OpenOptions::new().write(true).open(path).unwrap());
        assert!(pipe.read(&mut buf).is_err());
    }
}

/// A lost picture must not leave the app playing sound indefinitely.
#[test]
fn a_fatal_live_video_error_reaches_the_app_player() {
    let Some(v) = make(
        "broken.ivf",
        &[
            "-f", "lavfi", "-i", "color=size=64x64:rate=25:duration=1",
            "-c:v", "libvpx-vp9", "-deadline", "realtime",
        ],
    ) else {
        return;
    };
    // Valid IVF packet headers, but no decodable VP9 after the first second.
    let mut bytes = std::fs::read(&v).unwrap();
    for pts in 25u64..175 {
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&pts.to_le_bytes());
        bytes.extend_from_slice(&[0; 16]);
    }
    std::fs::write(&v, bytes).unwrap();
    let Some(a) = make(
        "sound.ac3",
        &["-f", "lavfi", "-i", "sine=duration=8", "-c:a", "ac3"],
    ) else {
        return;
    };
    for audio in [vec![], vec![audio(a, "en", true)]] {
        let input = CustomInput {
            live: true,
            video: Some(raw(v.clone(), "ivf")),
            audio,
            ..Default::default()
        };
        let mut p = Pipeline::custom(input, Arc::new(|| false)).unwrap();
        let mut shown = false;
        loop {
            match p.next_frame() {
                Ok(Frame::Video(_)) => shown = true,
                Ok(Frame::Audio(_)) => {}
                Ok(Frame::End) => panic!("a failed video decoder was treated as clean EOF"),
                Err(_) => break,
            }
        }
        assert!(shown);
    }
}
