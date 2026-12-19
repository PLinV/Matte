use super::{
    audio_ahead_us, hw_device, output_bits, output_rate, passthrough_mode, scale, summary,
    take_back, timeshift, volume_now, AudioFormat, Merger, OutSize, SentVolume, Session, Sink,
    AUDIO_AHEAD_US, LIVE_AUDIO_AHEAD_US,
};
use matte_ipc::PlayerEvent;
use matte_ipc::{CustomInput, DynamicRange, PlaybackStats, PlayerInput, VideoStats};
use matte_media::video::{mono_ns, Pick};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// What the CPU may decode (decision 0063): the setting, the board's list,
/// the viewer's where the board lets them have one.
#[test]
fn software_video_follows_the_setting_and_the_board() {
    use matte_av::SoftwareVideo as V;
    use matte_settings::SoftwareDecoding as S;
    let path = std::path::Path::new("video-decoders.toml");
    let policy = |viewer: bool| {
        matte_policy::VideoDecoderPolicy::parse(
            path,
            &format!("v4l2_m2m = []\nno_software = [\"hevc\"]\nviewer_sets_no_software = {viewer}"),
        )
    };
    let unreadable = || matte_policy::VideoDecoderPolicy::parse(path, "v4l2_m2m = [");
    let mine = ["av1".to_string(), "vp9".to_string()];
    for viewer in [false, true] {
        assert_eq!(
            super::software_video_for(S::Allowed, None, policy(viewer)),
            V::Allowed
        );
        assert_eq!(
            super::software_video_for(S::Disallowed, Some(&mine[..]), policy(viewer)),
            V::Refused
        );
        assert_eq!(
            super::software_video_for(S::Partial, None, policy(viewer)),
            V::RefusedFor(vec!["hevc".into()])
        );
    }
    assert_eq!(
        super::software_video_for(S::Partial, Some(&mine[..]), policy(false)),
        V::RefusedFor(vec!["hevc".into()]),
        "a Pi: the board's list"
    );
    assert_eq!(
        super::software_video_for(S::Partial, Some(&mine[..]), policy(true)),
        V::RefusedFor(mine.to_vec()),
        "a PC: the viewer's"
    );
    assert_eq!(
        super::software_video_for(S::Partial, Some(&[] as &[String]), policy(true)),
        V::Allowed,
        "a PC, every codec allowed"
    );
    assert_eq!(
        super::software_video_for(S::Partial, None, unreadable()),
        V::Allowed
    );
    assert_eq!(
        super::software_video_for(S::Disallowed, None, unreadable()),
        V::Refused
    );
}

/// Video the CPU must not decode: the viewer reads why, and where to
/// change it; other failures keep the shell's words.
#[test]
fn a_refused_video_is_explained() {
    let PlayerEvent::Error { message, plain } =
        super::cant_play("software video decoding is off for hevc")
    else {
        panic!("an error");
    };
    assert_eq!(
        message,
        "Can't play this: software video decoding is off for hevc"
    );
    assert_eq!(
        plain.as_deref(),
        Some(
            "HEVC video can't be decoded in hardware here, and software decoding is off for it \
             (Settings > Display)."
        )
    );
    let PlayerEvent::Error { plain, .. } = super::cant_play("no video decoder for prores") else {
        panic!("an error");
    };
    assert_eq!(plain, None);
}

#[test]
fn live_audio_has_a_short_decode_queue() {
    let normal = PlayerInput::container("film.mkv", vec![]);
    let live = PlayerInput::Custom(CustomInput {
        live: true,
        ..Default::default()
    });
    assert_eq!(audio_ahead_us(&normal), AUDIO_AHEAD_US);
    assert_eq!(audio_ahead_us(&live), LIVE_AUDIO_AHEAD_US);
}

/// A Blu-ray's folder made by tools/make-test-disc.py, in
/// MATTE_TEST_BLURAY (skipped without): its film opens with the
/// playlist's languages and length, plays, and seeks.
#[test]
fn plays_a_blu_ray_title() {
    let Ok(root) = std::env::var("MATTE_TEST_BLURAY") else {
        return;
    };
    let at = matte_disc::Location {
        kind: matte_disc::Kind::Bluray,
        root: root.into(),
        title: 800,
    };
    let mut m = super::open_disc(&at).unwrap();
    let info = m.info();
    assert_eq!(info.duration_us, Some(64_000_000));
    assert_eq!(info.video, Some((1280, 720)));
    let langs: Vec<_> = m
        .tracks()
        .into_iter()
        .filter(|t| t.audio)
        .map(|t| t.language)
        .collect();
    assert_eq!(langs, [Some("eng".to_string()), Some("fra".to_string())]);
    let mut video = 0;
    while video < 24 {
        if let matte_av::Frame::Video(_) = m.next_frame().unwrap() {
            video += 1;
        }
    }
    m.seek(40_000_000).unwrap();
    let pts = loop {
        if let matte_av::Frame::Video(Some(p)) = m.next_frame().unwrap() {
            break p;
        }
    };
    assert!((39_000_000..41_000_000).contains(&pts), "{pts}");
}

#[test]
fn a_cd_track_plays_whole_and_seeks() {
    struct Tone;
    impl matte_cdda::Sectors for Tone {
        fn read_sectors(&mut self, lba: u32, buf: &mut [u8]) -> std::io::Result<()> {
            buf.fill(lba as u8);
            Ok(())
        }
    }
    let track = matte_cdda::Track {
        number: 1,
        start: 0,
        sectors: 4 * matte_cdda::RATE,
    };
    let mut m = super::open_cd(matte_cdda::Reader::new(Box::new(Tone), track)).unwrap();
    let i = m.info();
    assert_eq!(i.duration_us, Some(4_000_000));
    assert_eq!((i.video, i.details.audio_bits), (None, 16));
    m.set_audio_output(44_100, 2, 16).unwrap();
    let heard = |m: &mut matte_av::Media| {
        let mut bytes = 0;
        while m.next_frame().unwrap() != matte_av::Frame::End {
            bytes += m.audio().unwrap().len();
        }
        bytes as f64 / 176_400.0
    };
    assert!((heard(&mut m) - 4.0).abs() < 0.01);
    m.seek(3_000_000).unwrap();
    assert!((heard(&mut m) - 1.0).abs() < 0.1);
}

#[test]
fn playback_summary_says_how_frames_get_to_the_screen() {
    let v = VideoStats {
        codec: "hevc".into(),
        profile: "Main 10".into(),
        width: 3840,
        height: 2160,
        frame_rate: 23.976,
        gpu: true,
        frame_format: "p010le".into(),
        output_width: 3840,
        output_height: 2160,
        frames_decoded: 240,
        frames_queued: 3,
        plane_note: "subtitles are drawn into the picture".into(),
        ..Default::default()
    };
    let s = PlaybackStats {
        position_ms: 3_725_000,
        clock: "sound".into(),
        video: Some(v),
        ..Default::default()
    };
    assert_eq!(
        summary(&s),
        "at 1:02:05 · clock sound · hevc Main 10 3840x2160 23.976 fps, GPU decode · p010le converted by the CPU to 3840x2160 (subtitles are drawn into the picture) · 240 decoded, 3 queued, 0 skipped late"
    );
}

#[test]
fn volume_ramps_across_a_chunk() {
    // Stereo S16 at full scale, from 1.0 down to 0.5 over 4 frames.
    let mut s: Vec<u8> = [16000i16; 8].iter().flat_map(|v| v.to_le_bytes()).collect();
    scale(&mut s, 16, 2, 1.0, 0.5);
    let v: Vec<i16> = s
        .chunks(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect();
    assert_eq!(v, [14000, 14000, 12000, 12000, 10000, 10000, 8000, 8000]);
    // S32, steady gain; full level leaves samples untouched.
    let mut s: Vec<u8> = [-1_000_000i32, 1_000_000]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect();
    scale(&mut s, 24, 1, 0.25, 0.25);
    let v: Vec<i32> = s
        .chunks(4)
        .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(v, [-250_000, 250_000]);
    let mut s = vec![1u8, 2, 3, 4];
    scale(&mut s, 16, 2, 1.0, 1.0);
    assert_eq!(s, [1, 2, 3, 4]);
}

const PCM: AudioFormat = AudioFormat {
    rate: 48000,
    channels: 2,
    bits: 16,
    passthrough: None,
};

#[test]
fn small_audio_frames_are_queued_in_chunks() {
    // TrueHD-sized pieces (40 samples, 833 µs) gathered into 20 ms
    // chunks, each stamped with its first piece's time.
    let mut m = Merger::new();
    let mut out = Vec::new();
    let piece = vec![1u8; 40 * 4];
    for i in 0..100i64 {
        m.push(i * 40 * 1_000_000 / 48000, &piece, PCM, |p, d| {
            out.push((p, d.len()))
        });
    }
    // 24 pieces (960 samples) make the first 20 ms.
    assert_eq!(out.len(), 4);
    assert_eq!(out[0], (0, 24 * 160));
    assert_eq!(out[1], (20_000, 24 * 160));
    assert_eq!(m.take(), Some((80_000, vec![1u8; 4 * 160])));
    assert_eq!(m.take(), None);

    // A jump in the timestamps ends the chunk; so does the end of a
    // passthrough burst that is long enough by itself, kept whole.
    let mut out = Vec::new();
    m.push(0, &piece, PCM, |p, d| out.push((p, d.len())));
    m.push(500_000, &piece, PCM, |p, d| out.push((p, d.len())));
    assert_eq!(out, [(0, 160)]);
    m.clear();
    let iec = AudioFormat {
        rate: 48000,
        channels: 2,
        bits: 16,
        passthrough: Some("ac3"),
    };
    let burst = vec![0u8; 1536 * 4]; // 32 ms
    let mut out = Vec::new();
    m.push(1_000_000, &burst, iec, |p, d| out.push((p, d.len())));
    assert_eq!(out, [(1_000_000, 1536 * 4)]);
    // Another format: what was gathered goes (a seek follows).
    m.push(0, &piece, PCM, |_, _| {});
    let mut out = Vec::new();
    m.push(2_000_000, &[0u8; 64], iec, |p, d| out.push((p, d.len())));
    assert!(out.is_empty());
    assert_eq!(m.take(), Some((2_000_000, vec![0u8; 64])));
}

#[test]
fn a_pause_takes_back_what_the_device_had_not_played() {
    // Three 10 ms chunks written; the device still holds 15 ms.
    let chunk = |pts: i64| (1u64, pts, vec![0u8; 480 * 4]);
    let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
    let back = take_back(&mut written, 15_000, &PCM);
    // The last chunk whole, and the second half of the one before.
    let back: Vec<(i64, usize)> = back.iter().map(|c| (c.1, c.2.len())).collect();
    assert_eq!(back, [(15_000, 240 * 4), (20_000, 480 * 4)]);
    assert_eq!(written.back().map(|c| c.2.len()), Some(240 * 4));
    // A burst is never cut: the one the cut falls in comes back whole.
    let iec = AudioFormat {
        passthrough: Some("ac3"),
        ..PCM
    };
    let mut written: VecDeque<_> = [chunk(0), chunk(10_000), chunk(20_000)].into();
    let back: Vec<i64> = take_back(&mut written, 15_000, &iec)
        .iter()
        .map(|c| c.1)
        .collect();
    assert_eq!(back, [10_000, 20_000]);
    // More than was kept: all of it.
    let mut written: VecDeque<_> = [chunk(0)].into();
    assert_eq!(take_back(&mut written, 1_000_000, &PCM).len(), 1);
    assert!(take_back(&mut VecDeque::new(), 0, &PCM).is_empty());
}

#[test]
fn a_sent_volume_wins_until_it_is_saved() {
    let t0 = Instant::now();
    let mut sent = Some(SentVolume {
        output: "hdmi".into(),
        percent: 40,
        at: t0,
    });
    // The file still has the old level: the sent one plays.
    assert_eq!(
        volume_now(
            Some(50),
            Some("hdmi"),
            &mut sent,
            t0 + Duration::from_millis(500)
        ),
        Some(40)
    );
    // Saved: the file's from now on.
    assert_eq!(
        volume_now(
            Some(40),
            Some("hdmi"),
            &mut sent,
            t0 + Duration::from_millis(900)
        ),
        Some(40)
    );
    assert!(sent.is_none());
    assert_eq!(volume_now(Some(55), Some("hdmi"), &mut sent, t0), Some(55));
    // Another output, not ours any more, or never saved: the file's.
    for (saved, out, at) in [
        (Some(50), Some("usb"), 0),
        (None, Some("hdmi"), 0),
        (Some(50), Some("hdmi"), 6000),
    ] {
        let mut sent = Some(SentVolume {
            output: "hdmi".into(),
            percent: 40,
            at: t0,
        });
        assert_eq!(
            volume_now(saved, out, &mut sent, t0 + Duration::from_millis(at)),
            saved
        );
        assert!(sent.is_none());
    }
}

#[test]
fn passthrough_follows_what_the_output_takes() {
    let all: Vec<String> = ["ac3", "eac3", "dts", "dtshd-ma", "truehd"]
        .map(String::from)
        .to_vec();
    assert_eq!(passthrough_mode("truehd", "", &all), Some("truehd"));
    assert_eq!(
        passthrough_mode("dts", "DTS-HD MA + DTS:X", &all),
        Some("dtshd-ma")
    );
    assert_eq!(passthrough_mode("dts", "DTS", &all), Some("dts"));
    // DTS-HD turned off for the device: its core still passes.
    let core: Vec<String> = vec!["dts".into()];
    assert_eq!(passthrough_mode("dts", "DTS-HD MA", &core), Some("dts"));
    // Not taken, or not a bitstream format: decoded.
    assert_eq!(passthrough_mode("eac3", "", &core), None);
    assert_eq!(passthrough_mode("aac", "LC", &all), None);
    assert_eq!(hw_device("hw:0,3"), Some((0, 3)));
    assert_eq!(
        hw_device("bluealsa:DEV=00:11:22:33:44:55,PROFILE=a2dp"),
        None
    );
}

#[test]
fn bit_depth_follows_content_and_device() {
    // Auto: 16-bit content stays 16; finer content gets 24 bits where
    // the device takes them (an HDMI receiver lists 16 20 24).
    assert_eq!(output_bits(None, "s16", &[16, 24]), 16);
    assert_eq!(output_bits(None, "fltp", &[16, 24]), 24);
    assert_eq!(output_bits(None, "s32", &[16, 24, 32]), 24);
    assert_eq!(output_bits(None, "s32", &[16, 32]), 32);
    // A device that takes only 16 bits (Bluetooth SBC).
    assert_eq!(output_bits(None, "fltp", &[16]), 16);
    // The Bit depth setting wins.
    assert_eq!(output_bits(Some(16), "s32", &[16, 24]), 16);
    assert_eq!(output_bits(Some(24), "s16", &[16, 24]), 24);
}

#[test]
fn rate_follows_content_policy_and_device() {
    let policy = [44100, 48000, 96000];
    // HDMI receiver taking everything: the content's rate.
    assert_eq!(
        output_rate(44100, Some(&policy), &[32000, 44100, 48000, 96000]),
        44100
    );
    // Not allowed by the policy: 48 kHz.
    assert_eq!(output_rate(22050, Some(&policy), &[]), 48000);
    // A Bluetooth stream agreed at 48 kHz: 44.1 kHz content is resampled.
    assert_eq!(output_rate(44100, Some(&policy), &[48000]), 48000);
    // A device without 48 kHz: its highest rate.
    assert_eq!(output_rate(96000, Some(&policy), &[32000, 44100]), 44100);
}

/// Plays a clip made by the ffmpeg CLI (`args`) into ALSA's null device,
/// with a thread showing frames as the shell does. None without the CLI.
fn play_clip(name: &str, args: &[&str]) -> Option<(Session, Showing)> {
    play_clip_on(name, args, OUT)
}

/// A 320x240 SDR screen, no planes, the CPU composing.
const OUT: OutSize = (320, 240, DynamicRange::Sdr, false, false);

/// As [`play_clip`], for the screen `out`.
fn play_clip_on(name: &str, args: &[&str], out: OutSize) -> Option<(Session, Showing)> {
    let dir = std::env::temp_dir().join(format!("matte-player-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut cmd = std::process::Command::new("ffmpeg");
    if !cmd
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success())
    {
        eprintln!("no ffmpeg CLI: skipped");
        return None;
    }
    let s = Session::open(
        &matte_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    let _ = std::fs::remove_file(&path);
    Some(start_on(s, out))
}

/// Sound into ALSA's null device, a thread showing frames as the shell
/// does, and play.
fn start(s: Session) -> (Session, Showing) {
    start_on(s, OUT)
}

/// As [`start`], for the screen `out`. The shell's thread counts the frames
/// it shows, and those in Y'CbCr for its GPU among them.
fn start_on(mut s: Session, out: OutSize) -> (Session, Showing) {
    let sh = s.sh.clone();
    *sh.sink.lock().unwrap() = Some(Sink {
        pcm: "null".into(),
        delay_ms: 0,
    });
    *sh.out_size.lock().unwrap() = Some(out);
    // A device for the sound, if there is any.
    assert!(wait(|| (sh.pcm_open.load(Ordering::Relaxed)
        || sh.fmt().channels == 0)
        && sh.ring.lock().unwrap().is_some()));
    // The ring and the sound queue fill before Play.
    std::thread::sleep(Duration::from_millis(300));
    let shown = Arc::new(AtomicU64::new(0));
    let yuv = Arc::new(AtomicU64::new(0));
    let thread = {
        let (shown, yuv) = (shown.clone(), yuv.clone());
        std::thread::spawn(move || {
            while !sh.stop.load(Ordering::Relaxed) {
                let ring = sh.ring.lock().unwrap().clone().unwrap();
                let c = ring.clock();
                if let Pick::Show { slot, .. } = ring.pick(c.at(mono_ns()), c.rate == 0) {
                    shown.fetch_add(1, Ordering::Relaxed);
                    if ring.yuv_pixels(slot).is_some() {
                        yuv.fetch_add(1, Ordering::Relaxed);
                    }
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    s.play();
    (s, Showing { shown, yuv, thread })
}

struct Showing {
    shown: Arc<AtomicU64>,
    yuv: Arc<AtomicU64>,
    thread: std::thread::JoinHandle<()>,
}

impl Showing {
    fn stop(self, s: Session) {
        drop(s);
        self.thread.join().unwrap();
    }
}

/// Wait for `done`, 6 s at most.
fn wait(mut done: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(6) {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    false
}

/// HDR10 for an SDR screen whose GPU composes (decision 0044): frames not
/// on a plane are left in Y'CbCr for its shader to tone-map, whether
/// decoded in software or copied out of the GPU.
#[test]
fn hdr_for_a_gpu_composing_shell_is_left_in_ycbcr() {
    let args = [
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x240:rate=24:duration=2",
        "-pix_fmt",
        "yuv420p10le",
        "-c:v",
        "libx265",
        "-x265-params",
        "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
        "-preset",
        "ultrafast",
    ];
    let out = (320, 240, DynamicRange::Sdr, false, true);
    let Some((s, showing)) = play_clip_on("hdr10.mkv", &args, out) else {
        return;
    };
    assert!(wait(|| showing.shown.load(Ordering::Relaxed) >= 10));
    let (shown, yuv) = (
        showing.shown.load(Ordering::Relaxed),
        showing.yuv.load(Ordering::Relaxed),
    );
    assert_eq!(yuv, shown, "every frame for the shell's GPU");
    // The information panel says so (its details are refreshed each 0.9 s).
    let tone = || {
        s.sh.details
            .lock()
            .unwrap()
            .clone()
            .unwrap()
            .details
            .tone_map
    };
    assert!(
        wait(|| tone().ends_with("by the shell's GPU")),
        "{}",
        tone()
    );
    showing.stop(s);
}

const LATE: [&str; 14] = [
    "-f",
    "lavfi",
    "-i",
    "testsrc2=size=320x240:rate=24:duration=5",
    "-itsoffset",
    "1.5",
    "-f",
    "lavfi",
    "-i",
    "sine=duration=3",
    "-map",
    "0",
    "-map",
    "1",
];

/// `secs` of a tone at `rate`, as a file.
fn tone(name: &str, secs: u32, rate: u32) -> Option<String> {
    let dir = std::env::temp_dir().join(format!("matte-player-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("sine=duration={secs}:sample_rate={rate}"))
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI: skipped");
    }
    ok.then(|| path.to_string_lossy().into_owned())
}

/// Music opened on ALSA's null device (which takes sound as fast as it
/// comes: what is to be seen happens while it is paused).
fn open_music(path: &str) -> Session {
    let input = matte_ipc::PlayerInput::container(path, vec![]);
    let mut s = Session::open(&input, Arc::new(|| false), Arc::new(|_| {})).unwrap();
    *s.sh.sink.lock().unwrap() = Some(Sink {
        pcm: "null".into(),
        delay_ms: 0,
    });
    assert!(wait(|| s.sh.pcm_open.load(Ordering::Relaxed)));
    s.title = 1;
    s
}

/// `path` follows, as title 2.
fn then(s: &mut Session, path: &str) {
    s.want_next(2);
    let input = matte_ipc::PlayerInput::container(path, vec![]);
    let n = super::open_next(&input, 2, Arc::new(|| false)).unwrap();
    *s.sh.next.lock().unwrap() = Some(n);
}

fn following(s: &Session) -> bool {
    !s.sh.seeking() && s.sh.handover.lock().unwrap().is_some()
}

#[test]
fn music_follows_without_a_gap() {
    let (Some(a), Some(b)) = (tone("ga.flac", 1, 48_000), tone("gb.flac", 2, 48_000)) else {
        return;
    };
    let mut s = open_music(&a);
    then(&mut s, &b);
    // The second is decoded ahead: still the first's turn.
    assert!(wait(|| following(&s)));
    assert_eq!((s.take_over(), s.title), (false, 1));
    assert!(wait(|| s.sh.audio.lock().unwrap().queued_us > 1_500_000));
    // The sound queued runs on: no hole, no overlap where they meet.
    {
        let f = s.sh.fmt();
        let q = s.sh.audio.lock().unwrap();
        let mut end = q.chunks[0].1;
        for (_, pts, data) in &q.chunks {
            assert!((pts - end).abs() < 100, "{pts} after {end}");
            end = pts + f.us(data.len());
        }
        assert!(end > 1_100_000, "into the second: {end}");
    }
    // Back in the first: what follows waits for its end again.
    s.seek(500);
    assert!(wait(|| following(&s)));
    assert_eq!((s.take_over(), s.title, s.position_ms()), (false, 1, 500));
    s.play();
    assert!(wait(|| s.take_over()), "the second is heard");
    s.pause();
    assert_eq!((s.title, s.info.duration_ms), (2, 2000));
    assert_eq!(s.info.uri, b);
    // Seeking is in the second from now on.
    s.seek(1000);
    assert!(wait(|| !s.sh.seeking()));
    assert_eq!(s.position_ms(), 1000);
    s.play();
    assert!(wait(|| s.check_ended()));
    assert_eq!(s.title, 2);
}

#[test]
fn a_queue_plays_through_the_api_at_its_pace() {
    use matte_ipc::{PlaybackState, PlayerCommand, PlayerEvent, PlayerInput};
    let (Some(a), Some(b)) = (tone("qa.flac", 1, 48_000), tone("qb.mp3", 1, 48_000)) else {
        return;
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let p = super::Playback::new(move |ev| {
        let _ = tx.lock().unwrap().send(ev);
    });
    p.submit(PlayerCommand::Open {
        input: PlayerInput::container(&a, vec![]),
        start_ms: 0,
        title: 7,
        muted: false,
    });
    p.submit(PlayerCommand::Preload {
        input: Some(PlayerInput::container(&b, vec![])),
        title: 8,
    });
    p.submit(PlayerCommand::Probe {
        id: 3,
        uri: format!("file://{b}"),
    });
    let mut seen = Vec::new();
    let mut began = None;
    while let Ok(ev) = rx.recv_timeout(Duration::from_secs(8)) {
        match ev {
            PlayerEvent::DisplayPlan { title: 7, .. } => {
                p.submit(PlayerCommand::Play);
                began = Some(Instant::now());
            }
            PlayerEvent::Next { title, info } => {
                assert_eq!((title, info.uri.as_str()), (8, b.as_str()));
                seen.push("next");
            }
            PlayerEvent::Probed {
                id: 3, duration_ms, ..
            } => assert!(duration_ms > 900),
            PlayerEvent::Error { message, .. } => panic!("{message}"),
            PlayerEvent::State {
                state: PlaybackState::Ended,
            } => {
                seen.push("ended");
                break;
            }
            _ => {}
        }
    }
    assert_eq!(seen, ["next", "ended"]);
    // Two seconds of sound, device or not.
    let took = began.unwrap().elapsed();
    assert!(took > Duration::from_millis(1800), "{took:?}");
}

#[test]
fn another_format_or_another_choice_ends_the_title() {
    let (Some(a), Some(b)) = (tone("gc.flac", 1, 48_000), tone("gd.flac", 1, 48_000)) else {
        return;
    };
    // The output is to get another rate from the second on: the device
    // has to be opened again.
    let mut s = open_music(&a);
    *s.sh.output.lock().unwrap() = Some(super::ActiveOutput {
        sink: Sink {
            pcm: "null".into(),
            delay_ms: 0,
        },
        max_channels: 2,
        rates: vec![],
        bits: vec![],
        fixed_rate: Some(44_100),
        fixed_bits: None,
        passthrough: vec![],
        id: String::new(),
        kind: matte_ipc::OutputKind::Analog,
        software_volume: false,
    });
    then(&mut s, &b);
    s.play();
    assert!(wait(|| s.take_over() || s.check_ended()));
    assert_eq!(s.title, 1, "a gap for another rate");
    // Nothing is to follow after all, when it is already decoded.
    let mut s = open_music(&a);
    then(&mut s, &b);
    assert!(wait(|| following(&s)));
    s.want_next(0);
    assert!(wait(|| !s.sh.seeking()));
    s.play();
    assert!(wait(|| s.take_over() || s.check_ended()));
    assert_eq!(s.title, 1);
}

#[test]
fn sound_that_starts_late_does_not_hold_the_picture() {
    // Later than the ring is long (12 frames at 24 fps): issue #23. And
    // within it: the picture before the sound isn't jumped over.
    for (name, offset, frames) in [("late.mkv", "1.5", 36), ("soon.mkv", "0.3", 7)] {
        let mut args = LATE;
        args[5] = offset;
        let Some((s, showing)) = play_clip(name, &args) else {
            return;
        };
        let start = Instant::now();
        assert!(
            wait(|| s.sh.audio_clock.load(Ordering::Relaxed)),
            "{name}: at {} ms, sound never started",
            s.position_ms()
        );
        let offset_ms = (offset.parse::<f64>().unwrap() * 1000.0) as u128;
        let at = start.elapsed().as_millis();
        assert!(
            (offset_ms - 80..offset_ms + 1000).contains(&at),
            "{name}: sound after {at} ms"
        );
        let shown = showing.shown.load(Ordering::Relaxed);
        assert!(
            shown + 3 >= frames,
            "{name}: {shown} frames shown before the sound"
        );
        showing.stop(s);
    }
}

#[test]
fn a_seek_past_the_sound_plays_the_picture_to_its_end() {
    let mut args = LATE;
    args[5] = "0";
    // Sound ends at 3 s: from 3.2 s the ring fills, from 4.8 s it doesn't.
    for at in [3200, 4800] {
        let Some((mut s, showing)) = play_clip("short.mkv", &args) else {
            return;
        };
        s.seek(at);
        assert!(
            wait(|| s.check_ended()),
            "from {at} ms: stuck at {} ms",
            s.position_ms()
        );
        assert!(s.position_ms() >= 4900, "ended at {} ms", s.position_ms());
        showing.stop(s);
    }
}

#[test]
fn late_sound_survives_a_pause_before_it() {
    let Some((mut s, showing)) = play_clip("paused.mkv", &LATE) else {
        return;
    };
    assert!(wait(|| s.position_ms() > 300));
    s.pause();
    let p = s.position_ms();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.position_ms(), p);
    assert!(!s.sh.audio_clock.load(Ordering::Relaxed));
    s.play();
    let start = Instant::now();
    assert!(wait(|| s.sh.audio_clock.load(Ordering::Relaxed)));
    assert!(start.elapsed().as_millis() as u64 + p >= 1400);
    showing.stop(s);
}

/// Serve `ts` as a live channel does: at its pace, no length, joined
/// mid-stream. The first connection drops after `drop_after` bytes;
/// the next goes on a second of the stream later (what aired meanwhile
/// is missed).
fn serve_live(ts: Vec<u8>, secs: f64, drop_after: usize) -> String {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live.ts", l.local_addr().unwrap());
    let rate = (ts.len() as f64 / secs) as usize;
    std::thread::spawn(move || {
        // Joined a little after a keyframe, on a packet boundary.
        let mut at = 188 * 50;
        for (n, s) in l.incoming().enumerate() {
            let Ok(mut s) = s else { return };
            for line in BufReader::new(s.try_clone().unwrap()).lines() {
                if line.map_or(true, |l| l.is_empty()) {
                    break;
                }
            }
            if n > 0 {
                at += rate / 188 * 188;
            }
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\n\r\n");
            let mut sent = 0;
            // A burst first, as a server's own buffer gives, then
            // tenths of a second at its pace.
            let chunk = rate / 10 / 188 * 188;
            while at < ts.len() {
                let n = if sent == 0 { chunk * 5 } else { chunk };
                let end = (at + n).min(ts.len());
                if s.write_all(&ts[at..end]).is_err() {
                    return;
                }
                sent += end - at;
                at = end;
                if n > 0 && sent >= drop_after && drop_after > 0 && at < ts.len() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if at >= ts.len() {
                return;
            }
        }
    });
    url
}

#[test]
fn a_live_stream_plays_as_it_comes_and_over_a_dropped_connection() {
    let dir = std::env::temp_dir().join(format!("matte-player-live-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.ts");
    // Timestamps far from 0, as a channel's are. Video only: ALSA's
    // null device takes all the sound queued at once and says none is
    // left to play, which runs the clock ahead of a stream that comes
    // at its own pace (a real device says how much it holds).
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=8")
        // Its headers at every keyframe, as a broadcast has them: the
        // stream is joined in the middle.
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "repeat-headers=1"])
        .args(["-output_ts_offset", "3600", "-f", "mpegts"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    let ts = std::fs::read(&path).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    // Dropped about 2.5 s in.
    let url = serve_live(ts.clone(), 8.0, ts.len() * 25 / 80);
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(s.info.duration_ms, 0, "a stream has no length");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let early = showing.shown.load(Ordering::Relaxed);
    assert!(early >= 20, "{early} frames shown in 1.5 s");
    // Past the dropped connection: it goes on.
    std::thread::sleep(Duration::from_millis(3000));
    let later = showing.shown.load(Ordering::Relaxed);
    assert!(
        later >= early + 40,
        "{later} frames shown after {early}: stuck after the connection dropped"
    );
    showing.stop(s);
}

/// An endless-looking MPEG-TS of `secs` (video only, see below), its
/// timestamps far from 0 as a channel's are.
fn live_ts(name: &str, secs: u32) -> Option<Vec<u8>> {
    let dir = std::env::temp_dir().join(format!("matte-player-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("live.ts");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("testsrc2=size=320x240:rate=25:duration={secs}"))
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-x264-params", "repeat-headers=1"])
        .args(["-output_ts_offset", "3600", "-f", "mpegts"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    let ts = std::fs::read(&path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return None;
    }
    ts
}

/// A live channel at `url`, kept as `keep` says; the notices it gives
/// are gathered.
fn open_kept(url: String, keep: timeshift::Config) -> (Session, Arc<Mutex<Vec<String>>>) {
    let notices = Arc::new(Mutex::new(Vec::new()));
    let n = notices.clone();
    let s = Session::open_kept(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(move |ev| {
            if let PlayerEvent::Notice { message } = ev {
                n.lock().unwrap().push(message);
            }
        }),
        false,
        Some(keep),
    )
    .unwrap();
    (s, notices)
}

fn ram(max_bytes: u64, secs: u64) -> timeshift::Config {
    timeshift::Config {
        store: timeshift::Store::Ram,
        max_bytes,
        max_age: Duration::from_secs(secs),
    }
}

/// How far behind live it plays, in seconds.
fn behind(s: &Session) -> f64 {
    s.timeshift_status().unwrap().0 as f64 / 1000.0
}

/// Frames shown over `ms`.
fn shown_over(showing: &Showing, ms: u64) -> u64 {
    let a = showing.shown.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(ms));
    showing.shown.load(Ordering::Relaxed) - a
}

#[test]
fn live_tv_pauses_rewinds_and_goes_back_to_live() {
    // Video only: see the test above about ALSA's null device.
    let Some(ts) = live_ts("pause", 30) else {
        return;
    };
    let url = serve_live(ts, 30.0, 0);
    let (s, _) = open_kept(url, ram(256 << 20, 600));
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(behind(&s), 0.0, "live");
    // Paused 3 s: nothing shown, the channel still kept.
    s.pause();
    assert!(s.sh.timeshift.as_ref().unwrap().armed());
    std::thread::sleep(Duration::from_millis(300));
    assert!(shown_over(&showing, 2700) <= 1, "paused");
    s.play();
    assert!(
        shown_over(&showing, 1500) >= 25,
        "goes on from where it was"
    );
    let b = behind(&s);
    assert!((2.0..4.5).contains(&b), "about 3 s behind live: {b}");
    // 5 s further back, then forward again.
    s.seek_live(8000);
    assert!(shown_over(&showing, 1500) >= 25, "plays after a seek back");
    let b = behind(&s);
    assert!((6.5..9.5).contains(&b), "about 8 s behind live: {b}");
    s.seek_live(4000);
    assert!(
        shown_over(&showing, 1500) >= 25,
        "plays after a seek forward"
    );
    let b = behind(&s);
    assert!((2.5..5.5).contains(&b), "about 4 s behind live: {b}");
    // Back to live.
    s.seek_live(0);
    assert!(shown_over(&showing, 1500) >= 25, "plays at live");
    assert_eq!(behind(&s), 0.0);
    assert!(
        s.timeshift_status().unwrap().1 >= 8000,
        "kept since the pause"
    );
    showing.stop(s);
}

#[test]
fn a_pause_longer_than_what_is_kept_plays_from_the_oldest_part() {
    let Some(ts) = live_ts("pushed", 30) else {
        return;
    };
    let url = serve_live(ts, 30.0, 0);
    // Three seconds kept.
    let (s, notices) = open_kept(url, ram(256 << 20, 3));
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    s.pause();
    std::thread::sleep(Duration::from_millis(6000));
    s.play();
    assert!(
        notices
            .lock()
            .unwrap()
            .iter()
            .any(|n| n.contains("Paused longer")),
        "{:?}",
        notices.lock().unwrap()
    );
    assert!(shown_over(&showing, 1500) >= 25, "plays on");
    let (b, w) = s.timeshift_status().unwrap();
    assert!(b <= w && w <= 4000, "within what is kept: {b} of {w}");
    showing.stop(s);
}

#[test]
fn live_tv_paused_on_disk() {
    let Some(ts) = live_ts("disk", 20) else {
        return;
    };
    let dir = std::env::temp_dir().join(format!("matte-player-ts-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let url = serve_live(ts, 20.0, 0);
    let (s, _) = open_kept(
        url,
        timeshift::Config {
            store: timeshift::Store::Disk(dir.clone()),
            max_bytes: 64 << 20,
            max_age: Duration::from_secs(600),
        },
    );
    let (mut s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let files = || std::fs::read_dir(&dir).map_or(0, |d| d.count());
    assert_eq!(files(), 0, "nothing on disk until paused");
    s.pause();
    std::thread::sleep(Duration::from_millis(2000));
    assert_eq!(files(), 1);
    s.play();
    assert!(shown_over(&showing, 1500) >= 25, "plays from the file");
    let b = behind(&s);
    assert!((1.0..3.5).contains(&b), "about 2 s behind live: {b}");
    showing.stop(s);
    assert_eq!(files(), 0, "removed with the session");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_muted_title_plays_its_picture_without_a_sound_device() {
    let dir = std::env::temp_dir().join(format!("matte-player-muted-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("muted.mkv");
    let ok = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=4")
        .args(["-f", "lavfi", "-i", "sine=duration=4"])
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI: skipped");
        return;
    }
    let s = Session::open_muted(
        &matte_ipc::PlayerInput::container(path.to_string_lossy(), vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
        true,
    )
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(!s.info.audio_tracks.is_empty(), "the file has sound");
    assert_eq!(s.sh.fmt().channels, 0, "none decoded for a device");
    assert!(s.sh.sink.lock().unwrap().is_none(), "no device");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1500));
    let shown = showing.shown.load(Ordering::Relaxed);
    assert!(shown >= 25, "{shown} frames in 1.5 s, on the system clock");
    assert!(!s.sh.pcm_open.load(Ordering::Relaxed));
    showing.stop(s);
}

/// A live HLS channel as IPTV services serve it: ffmpeg's segments
/// (AES-128, a second each) published one a second in a window of
/// five, behind a master playlist at an address that doesn't end in
/// .m3u8 and isn't sent as a playlist.
fn serve_hls(dir: &std::path::Path) -> String {
    use std::io::{BufRead, BufReader, Write};
    let playlist = std::fs::read_to_string(dir.join("all.m3u8")).unwrap();
    let mut key_line = String::new();
    let mut segs: Vec<(String, String)> = Vec::new(); // (EXTINF line, file)
    let mut inf = String::new();
    // What comes before a segment and goes with it: a discontinuity, an
    // initialisation section.
    let mut before = String::new();
    for l in playlist.lines() {
        if l.starts_with("#EXT-X-KEY") || l.starts_with("#EXT-X-TWITCH-") {
            key_line.push_str(&format!("{l}\n"));
        } else if l.starts_with("#EXT-X-DISCONTINUITY") || l.starts_with("#EXT-X-MAP") {
            before.push_str(&format!("{l}\n"));
        } else if l.starts_with("#EXTINF") {
            inf = format!("{}{l}", std::mem::take(&mut before));
        } else if !l.starts_with('#') && !l.is_empty() {
            segs.push((inf.clone(), l.to_string()));
        }
    }
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live/dir", l.local_addr().unwrap());
    let t0 = Instant::now();
    let dir = dir.to_path_buf();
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
            // Four segments out when joined, then one a second.
            let out = (t0.elapsed().as_secs() as usize + 4).min(segs.len());
            let first = out.saturating_sub(5);
            let body: Vec<u8> = match path.as_str() {
                "/live/dir" => b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=300000,RESOLUTION=320x240\nmedia/chunks\n".to_vec(),
                "/live/media/chunks" => {
                    let mut p = format!(
                        "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n{key_line}"
                    );
                    for (inf, f) in &segs[first..out] {
                        p.push_str(&format!("{inf}\n../{f}\n"));
                    }
                    p.into_bytes()
                }
                other => match std::fs::read(dir.join(other.trim_start_matches('/').trim_start_matches("live/"))) {
                    Ok(b) => b,
                    Err(_) => {
                        let _ = s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                        continue;
                    }
                },
            };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(&body);
        }
    });
    url
}

#[test]
fn a_live_hls_channel_plays_from_its_segments() {
    let dir = std::env::temp_dir().join(format!("matte-player-hls-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("key.bin"), [9u8; 16]).unwrap();
    std::fs::write(
        dir.join("keyinfo"),
        format!("/live/key.bin\n{}\n", dir.join("key.bin").display()),
    )
    .unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .current_dir(&dir)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=20")
        // No sound: ALSA's null device would run the clock ahead of
        // a live stream (see the test above).
        .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
        .args(["-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
        .args([
            "-hls_key_info_file",
            "keyinfo",
            "-hls_segment_filename",
            "s%03d.ts",
        ])
        .arg("all.m3u8")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    let url = serve_hls(&dir);
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(s.info.duration_ms, 0, "live: no length");
    assert!(s.sh.live);
    assert_eq!(s.info.width, 320, "decrypted and demuxed");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(2000));
    let early = showing.shown.load(Ordering::Relaxed);
    assert!(early >= 25, "{early} frames shown in 2 s");
    // Past the segments there were when it was joined: the playlist
    // was reloaded, the new ones read.
    std::thread::sleep(Duration::from_millis(4000));
    let later = showing.shown.load(Ordering::Relaxed);
    assert!(
        later >= early + 60,
        "{later} frames shown after {early}: stuck"
    );
    // Paused: the segments still come, and it goes on from there.
    let mut s = s;
    s.pause();
    std::thread::sleep(Duration::from_millis(3000));
    s.play();
    assert!(shown_over(&showing, 1500) >= 25, "goes on after a pause");
    let b = behind(&s);
    assert!((1.5..5.0).contains(&b), "about 3 s behind live: {b}");
    s.seek_live(0);
    assert!(shown_over(&showing, 1500) >= 25, "plays at live");
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_custom_input_plays_and_changes_its_subtitles_without_a_seek() {
    use matte_ipc::{AudioSpec, CustomInput, SourceSpec, SubtitleSpec};
    let dir = std::env::temp_dir().join(format!("matte-player-custom-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let make = |name: &str, args: &[&str]| -> Option<String> {
        let path = dir.join(name);
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
        ok.then(|| path.to_string_lossy().into_owned())
    };
    let Some(v) = make(
        "v.hevc",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=6",
            "-c:v",
            "libx265",
            "-f",
            "hevc",
        ],
    ) else {
        return;
    };
    let Some(a1) = make(
        "1.ac3",
        &["-f", "lavfi", "-i", "sine=duration=6", "-f", "ac3"],
    ) else {
        return;
    };
    let Some(a2) = make(
        "2.ac3",
        &[
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:duration=6",
            "-f",
            "ac3",
        ],
    ) else {
        return;
    };
    let srt = |name: &str| {
        let p = dir.join(name);
        std::fs::write(&p, "1\n00:00:01,000 --> 00:00:02,000\nTEXT\n\n").unwrap();
        p.to_string_lossy().into_owned()
    };
    let sub = |uri: String, lang: &str, audio: Vec<usize>| SubtitleSpec {
        source: SourceSpec {
            format: Some("srt".into()),
            ..SourceSpec::new(uri)
        },
        language: Some(lang.into()),
        title: None,
        default: false,
        forced: false,
        hearing_impaired: false,
        audio,
    };
    let aud = |uri: String, lang: &str| AudioSpec {
        source: SourceSpec {
            format: Some("ac3".into()),
            ..SourceSpec::new(uri)
        },
        language: Some(lang.into()),
        title: None,
        default: false,
    };
    let input = CustomInput {
        title: None,
        duration_ms: Some(6000),
        live: false,
        video: Some(SourceSpec {
            format: Some("hevc".into()),
            frame_rate: Some((25, 1)),
            ..SourceSpec::new(v)
        }),
        audio: vec![aud(a1, "eng"), aud(a2, "fra")],
        subtitles: vec![sub(srt("en.srt"), "eng", vec![0])],
        start: Default::default(),
    };
    let events = Arc::new(std::sync::Mutex::new(Vec::<matte_ipc::PlayerEvent>::new()));
    let log = events.clone();
    let s = Session::open(
        &matte_ipc::PlayerInput::Custom(input),
        Arc::new(|| false),
        Arc::new(move |e| log.lock().unwrap().push(e)),
    )
    .unwrap();
    assert_eq!(s.info.audio_tracks.len(), 2);
    assert_eq!(
        s.info
            .subtitle_tracks
            .iter()
            .map(|t| t.language.clone().unwrap())
            .collect::<Vec<_>>(),
        ["eng"]
    );
    let (mut s, showing) = start(s);
    let sh = s.sh.clone();
    assert!(
        wait(|| sh.audio_clock.load(Ordering::Relaxed)),
        "the sound never started"
    );
    let subtitles = || -> Vec<Vec<String>> {
        events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                matte_ipc::PlayerEvent::Subtitles { tracks } => {
                    Some(tracks.iter().map(|t| t.language.clone().unwrap()).collect())
                }
                _ => None,
            })
            .collect()
    };
    assert!(subtitles().is_empty());
    // The list changes while it plays: told, and the picture didn't seek.
    let generation = sh.generation.load(Ordering::Acquire);
    sh.track_req
        .lock()
        .unwrap()
        .push(super::TrackReq::Subtitles(vec![
            sub(srt("en.srt"), "eng", vec![0]),
            sub(srt("it.srt"), "ita", vec![0]),
        ]));
    assert!(
        wait(|| !subtitles().is_empty()),
        "the new list was never told"
    );
    assert_eq!(subtitles()[0], ["eng", "ita"]);
    assert_eq!(
        sh.generation.load(Ordering::Acquire),
        generation,
        "a subtitle change must not seek"
    );
    assert!(s.position_ms() < 5000 && sh.audio_clock.load(Ordering::Relaxed));
    // Another sound: it has its own list (none), and plays from here.
    s.select(super::TrackReq::Audio(1, None));
    assert!(
        wait(|| subtitles().len() == 2),
        "another sound, another list"
    );
    assert!(subtitles()[1].is_empty());
    assert!(
        wait(|| sh.audio_clock.load(Ordering::Relaxed)),
        "the other sound never started"
    );
    showing.stop(s);
}

/// Files of `dir` over HTTP, by range and HEAD as CDNs serve them.
fn serve_files(dir: &std::path::Path) -> String {
    serve_files_slowly(dir, None)
}

/// The same, the files under `slow.0` sent at `slow.1` b/s, counting
/// the others asked for in `slow.2`.
fn serve_files_slowly(
    dir: &std::path::Path,
    slow: Option<(&'static str, u64, Arc<AtomicU64>)>,
) -> String {
    use std::io::{BufRead, BufReader, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let (dir, slow) = (dir.clone(), slow.clone());
            std::thread::spawn(move || {
                let (mut method, mut path, mut from) = (String::new(), String::new(), None);
                for (i, line) in BufReader::new(s.try_clone().unwrap()).lines().enumerate() {
                    let Ok(line) = line else { return };
                    if line.is_empty() {
                        break;
                    }
                    if i == 0 {
                        let mut w = line.split(' ');
                        method = w.next().unwrap_or("").to_string();
                        path = w.next().unwrap_or("").to_string();
                    }
                    if let Some(r) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        from = r.split('-').next().and_then(|a| a.parse::<usize>().ok());
                    }
                }
                let Ok(body) = std::fs::read(dir.join(path.trim_start_matches('/'))) else {
                    let _ = s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                    return;
                };
                let total = body.len();
                let (status, part, range) = match from {
                    Some(a) if a >= total => {
                        let _ = write!(s, "HTTP/1.1 416 No\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\n\r\n");
                        return;
                    }
                    Some(a) => (
                        "206 Partial",
                        &body[a..],
                        format!("Content-Range: bytes {a}-{}/{total}\r\n", total - 1),
                    ),
                    None => ("200 OK", &body[..], String::new()),
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{range}Connection: close\r\n\r\n",
                    part.len()
                );
                if method != "HEAD" {
                    if let Some((prefix, bps, others)) = &slow {
                        if path.starts_with(prefix) {
                            let ms = part.len() as u64 * 8 * 1000 / bps;
                            std::thread::sleep(Duration::from_millis(ms));
                        } else if path.ends_with(".ts") {
                            others.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    let _ = s.write_all(part);
                }
            });
        }
    });
    base
}

/// `args` for ffmpeg in `dir`: false if there is no ffmpeg CLI with
/// libx264.
fn ffmpeg(dir: &std::path::Path, args: &[impl AsRef<std::ffi::OsStr>]) -> bool {
    std::process::Command::new("ffmpeg")
        .current_dir(dir)
        .args(["-v", "error", "-y"])
        .args(args)
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn a_live_hls_channel_plays_on_through_an_ad() {
    let dir = std::env::temp_dir().join(format!("matte-player-ad-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // As Twitch sends them: the channel in fragmented MP4, and an ad of
    // another size and rate with an initialisation section of its own and
    // times that start over, spliced in between discontinuities.
    let fmp4 = |init: &str, segment: &str| {
        [
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-f",
            "hls",
            "-hls_time",
            "1",
            "-hls_list_size",
            "0",
            "-hls_segment_type",
            "fmp4",
            "-hls_fmp4_init_filename",
            init,
            "-hls_segment_filename",
            segment,
        ]
        .map(String::from)
        .to_vec()
    };
    let args = |source: &str, gop: &str, init: &str, segment: &str, out: &str| {
        let mut a = ["-f", "lavfi", "-i", source, "-g", gop]
            .map(String::from)
            .to_vec();
        a.extend(fmp4(init, segment));
        a.push(out.into());
        a
    };
    let made = ffmpeg(
        &dir,
        &args(
            "testsrc2=size=320x240:rate=25:duration=24",
            "25",
            "main.mp4",
            "m%03d.m4s",
            "main.m3u8",
        ),
    ) && ffmpeg(
        &dir,
        &args(
            "smptebars=size=640x360:rate=30:duration=3",
            "30",
            "ad.mp4",
            "a%03d.m4s",
            "ad.m3u8",
        ),
    );
    if !made {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    // Nor do Twitch's segments index themselves: without a size, FFmpeg
    // would read the live stream on to its end before opening it.
    for e in std::fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_some_and(|x| x == "m4s") {
            let b = std::fs::read(&path).unwrap();
            let (mut at, mut kept) = (0, Vec::new());
            while at + 8 <= b.len() {
                let size = u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as usize;
                if &b[at + 4..at + 8] != b"sidx" {
                    kept.extend_from_slice(&b[at..at + size]);
                }
                at += size;
            }
            std::fs::write(&path, kept).unwrap();
        }
    }
    let segs = |name: &str, title: &str| -> Vec<String> {
        let text = std::fs::read_to_string(dir.join(name)).unwrap();
        let mut out = Vec::new();
        let mut inf = String::new();
        for l in text.lines() {
            if let Some(d) = l.strip_prefix("#EXTINF:") {
                inf = format!("#EXTINF:{},{title}", d.trim_end_matches(','));
            } else if !l.starts_with('#') && !l.is_empty() {
                out.push(format!("{inf}\n{l}"));
            }
        }
        out
    };
    let (main, ad) = (segs("main.m3u8", "live"), segs("ad.m3u8", "Amazon|1"));
    let mut all = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-TWITCH-ELAPSED-SECS:0.000\n#EXT-X-MAP:URI=\"../main.mp4\"\n".to_string();
    for s in &main[..6] {
        all.push_str(&format!("{s}\n"));
    }
    all.push_str("#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"../ad.mp4\"\n");
    for s in &ad {
        all.push_str(&format!("{s}\n"));
    }
    all.push_str("#EXT-X-DISCONTINUITY\n#EXT-X-MAP:URI=\"../main.mp4\"\n");
    for s in &main[6 + ad.len()..] {
        all.push_str(&format!("{s}\n"));
    }
    std::fs::write(dir.join("all.m3u8"), all).unwrap();
    let url = serve_hls(&dir);
    let opening = Instant::now();
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    let opened = opening.elapsed();
    assert!(opened < Duration::from_secs(3), "opened in {opened:?}");
    assert_eq!(s.info.duration_ms, 0, "live: no length");
    let (s, showing) = start(s);
    // The ad is left out: the channel stands still at most for as long as
    // it lasts, then plays on.
    let mut each = Vec::new();
    for _ in 0..16 {
        each.push(shown_over(&showing, 1000));
    }
    // A stop of 3 s spans four seconds of the count when it doesn't start
    // on one.
    let stopped = each.iter().filter(|n| **n == 0).count();
    let short = each.iter().filter(|n| **n < 15).count();
    assert!(
        stopped <= 3 && short <= 4,
        "frames shown each second: {each:?}"
    );
    assert!(
        each[10..].iter().all(|n| *n >= 15),
        "plays on after it: {each:?}"
    );
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_hls_recording_has_its_length_and_seeks() {
    let dir = std::env::temp_dir().join(format!("matte-player-vod-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ok = std::process::Command::new("ffmpeg")
        .current_dir(&dir)
        .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=320x240:rate=25:duration=30")
        // No sound: ALSA's null device takes it as fast as it comes, and
        // the clock would run to the end.
        .args(["-c:v", "libx264", "-g", "50", "-pix_fmt", "yuv420p"])
        .args(["-f", "hls", "-hls_time", "4", "-hls_playlist_type", "vod"])
        .args(["-hls_segment_filename", "s%03d.ts"])
        .arg("index.m3u8")
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI with libx264: skipped");
        return;
    }
    let url = format!("{}/index.m3u8", serve_files(&dir));
    let s = Session::open(
        &matte_ipc::PlayerInput::container(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert!(!s.sh.live, "a recording, not live");
    assert!(
        (29_000..=31_000).contains(&s.info.duration_ms),
        "{} ms",
        s.info.duration_ms
    );
    assert_eq!(s.info.width, 320);
    let (mut s, showing) = start(s);
    assert!(shown_over(&showing, 1500) >= 25, "plays");
    for at in [21_000, 6_000] {
        s.seek(at);
        assert!(
            wait(|| s.position_ms() >= at + 500),
            "from {at} ms: at {} ms",
            s.position_ms()
        );
        let p = s.position_ms();
        assert!(p < at + 3000, "{p} ms after a seek to {at}");
        assert!(shown_over(&showing, 1000) >= 15, "plays from {at} ms");
    }
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_hls_recording_comes_down_to_a_smaller_picture_and_plays_on() {
    let dir = std::env::temp_dir().join(format!("matte-player-vod-abr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (v, size, rate) in [("hi", "640x480", "4M"), ("lo", "160x120", "150k")] {
        std::fs::create_dir_all(dir.join(v)).unwrap();
        let ok = std::process::Command::new("ffmpeg")
            .current_dir(dir.join(v))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size={size}:rate=25:duration=20"))
            .args(["-vf", "noise=alls=60:allf=t"])
            .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
            // Key frames at the same times in both: segments that line up.
            .args([
                "-sc_threshold",
                "0",
                "-force_key_frames",
                "expr:gte(t,n_forced*2)",
            ])
            .args([
                "-b:v", rate, "-minrate", rate, "-maxrate", rate, "-bufsize", rate,
            ])
            .args(["-f", "hls", "-hls_time", "2", "-hls_playlist_type", "vod"])
            .args(["-hls_segment_filename", "s%03d.ts", "index.m3u8"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI with libx264: skipped");
            return;
        }
    }
    std::fs::write(
        dir.join("master.m3u8"),
        "#EXTM3U\n\
         #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=640x480\nhi/index.m3u8\n\
         #EXT-X-STREAM-INF:BANDWIDTH=200000,RESOLUTION=160x120\nlo/index.m3u8\n",
    )
    .unwrap();
    let lo_asked = Arc::new(AtomicU64::new(0));
    // 3 Mb/s: less than 1.2 times the 4 Mb/s variant.
    let base = serve_files_slowly(&dir, Some(("/hi/", 3_000_000, lo_asked.clone())));
    let s = Session::open(
        &matte_ipc::PlayerInput::container(format!("{base}/master.m3u8"), vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert!(!s.sh.live, "a recording");
    assert_eq!(s.info.width, 640, "the best first");
    let (s, showing) = start(s);
    assert!(
        wait(|| lo_asked.load(Ordering::Relaxed) > 0),
        "the smaller variant read"
    );
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        shown_over(&showing, 2000) >= 30,
        "plays on after the change"
    );
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A live channel in two variants, `hi/` and `lo/` of `dir` (ffmpeg's
/// segments, a second each, published one a second in a window of five):
/// `hi`'s segments come at `hi_bps`, as on a network too slow for them.
/// Counts the `lo` segments asked for.
fn serve_two_variants(dir: &std::path::Path, hi_bps: u64, lo_asked: Arc<AtomicU64>) -> String {
    use std::io::{BufRead, BufReader, Write};
    let segs = |v: &str| -> Vec<(String, String)> {
        let text = std::fs::read_to_string(dir.join(v).join("all.m3u8")).unwrap();
        let mut out = Vec::new();
        let mut inf = String::new();
        for l in text.lines() {
            if l.starts_with("#EXTINF") {
                inf = l.to_string();
            } else if !l.starts_with('#') && !l.is_empty() {
                out.push((inf.clone(), l.to_string()));
            }
        }
        out
    };
    let (hi, lo) = (segs("hi"), segs("lo"));
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/live/master.m3u8", l.local_addr().unwrap());
    let t0 = Instant::now();
    let dir = dir.to_path_buf();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { return };
            let (dir, hi, lo, lo_asked) = (dir.clone(), hi.clone(), lo.clone(), lo_asked.clone());
            std::thread::spawn(move || {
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
                let out = (t0.elapsed().as_secs() as usize + 4).min(hi.len());
                let first = out.saturating_sub(5);
                let playlist = |segs: &[(String, String)]| {
                    let mut p = format!(
                        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{first}\n"
                    );
                    for (inf, f) in &segs[first..out] {
                        p.push_str(&format!("{inf}\n{f}\n"));
                    }
                    p.into_bytes()
                };
                let body: Vec<u8> = match path.as_str() {
                    "/live/master.m3u8" => b"#EXTM3U\n\
                        #EXT-X-STREAM-INF:BANDWIDTH=4000000,RESOLUTION=640x480\nhi/index.m3u8\n\
                        #EXT-X-STREAM-INF:BANDWIDTH=200000,RESOLUTION=160x120\nlo/index.m3u8\n"
                        .to_vec(),
                    "/live/hi/index.m3u8" => playlist(&hi),
                    "/live/lo/index.m3u8" => playlist(&lo),
                    other => {
                        let rel = other.trim_start_matches("/live/");
                        if rel.starts_with("lo/") {
                            lo_asked.fetch_add(1, Ordering::Relaxed);
                        }
                        match std::fs::read(dir.join(rel)) {
                            Ok(b) => {
                                if rel.starts_with("hi/") {
                                    let ms = b.len() as u64 * 8 * 1000 / hi_bps;
                                    std::thread::sleep(Duration::from_millis(ms));
                                }
                                b
                            }
                            Err(_) => {
                                let _ =
                                    s.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n");
                                return;
                            }
                        }
                    }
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
fn a_live_hls_channel_comes_down_to_a_smaller_picture_and_plays_on() {
    let dir = std::env::temp_dir().join(format!("matte-player-abr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (v, size, rate) in [("hi", "640x480", "4M"), ("lo", "160x120", "150k")] {
        std::fs::create_dir_all(dir.join(v)).unwrap();
        let ok = std::process::Command::new("ffmpeg")
            .current_dir(dir.join(v))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg(format!("testsrc2=size={size}:rate=25:duration=20"))
            // Noise, so that the picture takes the bit rate asked.
            .args(["-vf", "noise=alls=60:allf=t"])
            .args(["-c:v", "libx264", "-g", "25", "-pix_fmt", "yuv420p"])
            .args([
                "-b:v", rate, "-minrate", rate, "-maxrate", rate, "-bufsize", rate,
            ])
            .args(["-f", "hls", "-hls_time", "1", "-hls_list_size", "0"])
            .args(["-hls_segment_filename", "s%03d.ts", "all.m3u8"])
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI with libx264: skipped");
            return;
        }
    }
    let lo_asked = Arc::new(AtomicU64::new(0));
    // 3 Mb/s: less than 1.2 times the 4 Mb/s variant.
    let url = serve_two_variants(&dir, 3_000_000, lo_asked.clone());
    let s = Session::open(
        &matte_ipc::PlayerInput::live(url, vec![]),
        Arc::new(|| false),
        Arc::new(|_| {}),
    )
    .unwrap();
    assert_eq!(s.info.width, 640, "the best first");
    let (s, showing) = start(s);
    std::thread::sleep(Duration::from_millis(1000));
    assert!(
        lo_asked.load(Ordering::Relaxed) > 0,
        "the smaller variant read"
    );
    // Past the change of size: it plays on.
    std::thread::sleep(Duration::from_millis(3000));
    assert!(
        shown_over(&showing, 2000) >= 30,
        "plays on after the change"
    );
    showing.stop(s);
    let _ = std::fs::remove_dir_all(&dir);
}
