use super::{
    audio_ahead_us, hw_device, output_bits, output_rate, passthrough_mode, scale, summary,
    take_back, timeshift, vc4_bitstream, volume_now, AudioFormat, Merger, OutSize, SentVolume,
    Session, Sink, AUDIO_AHEAD_US, LIVE_AUDIO_AHEAD_US,
};
use matte_ipc::PlayerEvent;
use matte_ipc::{CustomInput, DynamicRange, PlaybackStats, PlayerInput, VideoStats};
use matte_media::video::{mono_ns, Pick};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod live;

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
    let PlayerEvent::Error {
        message,
        plain,
        title,
    } = super::cant_play("software video decoding is off for hevc", 7)
    else {
        panic!("an error");
    };
    assert_eq!(title, 7);
    assert_eq!(
        message,
        "Can't play this: software video decoding is off for hevc"
    );
    assert_eq!(
        plain.as_deref(),
        Some(
            "HEVC video can't be decoded in hardware here, and software decoding is off for it \
             (Settings > Picture > Advanced)."
        )
    );
    let PlayerEvent::Error { plain, .. } = super::cant_play("no video decoder for prores", 7)
    else {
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

fn two_tracks(name: &str, first: &str, second: &str) -> Option<(Session, Showing)> {
    let args = [
        "-f",
        "lavfi",
        "-i",
        "color=size=320x240:rate=24:duration=12",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=12",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=880:sample_rate=48000:duration=12",
        "-map",
        "0",
        "-map",
        "1",
        "-map",
        "2",
        "-c:v",
        "mpeg4",
        "-c:a:0",
        first,
        "-c:a:1",
        second,
        "-metadata:s:a:0",
        "language=jpn",
        "-metadata:s:a:1",
        "language=eng",
    ];
    play_clip(name, &args)
}

#[test]
fn bluetooth_reopens_between_tracks_with_the_same_pcm_format() {
    let Some((mut s, showing)) = two_tracks("bluetooth.mkv", "flac", "aac") else {
        return;
    };
    // ALSA's file plugin writes to null and a file. Unlink the file
    // between tracks: only a fresh open can write to the path again.
    let path = std::env::temp_dir()
        .join(format!("matte-player-{}", std::process::id()))
        .join("link.raw");
    let _ = std::fs::remove_file(&path);
    let sink = Sink {
        pcm: format!("file:{}", path.display()),
        delay_ms: 0,
    };
    *s.sh.output.lock().unwrap() = Some(super::ActiveOutput {
        sink: sink.clone(),
        max_channels: 2,
        rates: vec![48_000],
        bits: vec![16],
        fixed_rate: None,
        fixed_bits: None,
        passthrough: vec![],
        id: String::new(),
        kind: matte_ipc::OutputKind::Bluetooth,
        software_volume: true,
    });
    *s.sh.sink.lock().unwrap() = Some(sink);
    let audible = || {
        std::fs::read(&path).is_ok_and(|data| {
            data.chunks_exact(2)
                .any(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() > 100)
        })
    };
    assert!(wait(audible));
    let fmt = s.sh.fmt();
    for index in [2, 1] {
        std::fs::remove_file(&path).unwrap();
        s.select(super::TrackReq::Audio(index, None));
        assert!(
            wait(audible),
            "no samples on a fresh stream for track {index}"
        );
        assert_eq!(s.sh.fmt(), fmt);
    }
    showing.stop(s);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_track_whose_bitstream_cannot_be_opened_plays_as_pcm() {
    let Some((mut s, showing)) = two_tracks("switch.mkv", "pcm_s16le", "ac3") else {
        return;
    };
    // null accepts PCM but cannot be opened for IEC 61937, even if
    // the output advertised Dolby Digital.
    let sink = s.sh.sink.lock().unwrap().clone().unwrap();
    *s.sh.output.lock().unwrap() = Some(super::ActiveOutput {
        sink,
        max_channels: 2,
        rates: vec![],
        bits: vec![],
        fixed_rate: None,
        fixed_bits: None,
        passthrough: vec!["ac3".into()],
        id: String::new(),
        kind: matte_ipc::OutputKind::Hdmi,
        software_volume: false,
    });
    assert!(wait(|| s.sh.audio_clock.load(Ordering::Relaxed)));
    s.select(super::TrackReq::Audio(2, None));
    assert!(wait(|| s.sh.fmt().passthrough == Some("ac3")));
    let sh = s.sh.clone();
    let playing = |codec: &str| {
        sh.fmt().passthrough.is_none()
            && sh.audio_clock.load(Ordering::Relaxed)
            && sh
                .details
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|i| i.audio.as_ref())
                .is_some_and(|a| a.0 == codec)
    };
    assert!(wait(|| playing("ac3")));
    // A seek still decodes the second track, with audible samples.
    s.pause();
    s.seek(2000);
    assert!(wait(|| {
        if sh.seeking() {
            return false;
        }
        let q = sh.audio.lock().unwrap();
        q.chunks.iter().any(|(_, _, data)| {
            data.chunks_exact(2)
                .any(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs() > 100)
        })
    }));
    s.select(super::TrackReq::Audio(1, None));
    s.play();
    assert!(wait(|| playing("pcm_s16le")));
    showing.stop(s);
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

/// An app's streams that end before it wrote anything (a skip, then
/// another), or while it writes nothing: the next one opens all the same.
#[test]
fn a_stream_nobody_writes_doesnt_hold_the_next() {
    use matte_ipc::PlayerCommand;
    use matte_ipc::{AudioSpec, SourceSpec};
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!("matte-streams-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let fifo = |name: &str| {
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        path
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let tx = Mutex::new(tx);
    let p = super::Playback::new(move |ev| {
        let _ = tx.lock().unwrap().send(ev);
    });
    let open = |path: &std::path::Path, title| {
        p.submit(PlayerCommand::Open {
            input: PlayerInput::Custom(CustomInput {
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
            }),
            start_ms: 0,
            title,
            muted: true,
        })
    };
    let opened = |wanted: u64| {
        let until = Instant::now() + Duration::from_secs(5);
        while let Ok(ev) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            match ev {
                PlayerEvent::DisplayPlan { title, .. } if title == wanted => return true,
                PlayerEvent::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
        false
    };
    // Enough to open on, more than the pipe holds; then the app keeps it
    // open and writes nothing more.
    let write = |path: &std::path::Path| {
        let path = path.to_path_buf();
        std::thread::spawn(move || {
            let mut f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
            let mut wav = live_wav_header();
            wav.resize(100 << 10, 0);
            f.write_all(&wav).unwrap();
            f
        })
    };

    let never = fifo("never.wav");
    open(&never, 1);
    std::thread::sleep(Duration::from_millis(100));
    p.submit(PlayerCommand::Stop);
    std::fs::remove_file(&never).unwrap();

    let silent = fifo("silent.wav");
    open(&silent, 2);
    let writer = write(&silent);
    assert!(opened(2), "after a stream nobody wrote");
    let _silent_app = writer.join().unwrap();
    p.submit(PlayerCommand::Play);

    let next = fifo("next.wav");
    open(&next, 3);
    let writer = write(&next);
    assert!(opened(3), "after a stream whose app went silent");
    let _next_app = writer.join().unwrap();
    p.submit(PlayerCommand::Stop);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn vc4_marks_hbr_and_stereo_bursts_as_non_audio() {
    assert_eq!(
        vc4_bitstream(1, 0, "vc4hdmi0\n", 192000, 8).as_deref(),
        Some("hdmi:CARD=1,DEV=0,AES0=6,AES1=130,AES2=0,AES3=9")
    );
    assert!(vc4_bitstream(0, 0, "vc4hdmi1", 48000, 2)
        .unwrap()
        .ends_with("AES3=2"));
    assert!(vc4_bitstream(0, 0, "PCH", 192000, 8).is_none());
    assert!(vc4_bitstream(0, 1, "vc4hdmi0", 192000, 8).is_none());
    assert!(vc4_bitstream(0, 0, "vc4hdmi0", 48000, 8).is_none());
}

/// The header an app writes: 44.1 kHz stereo S16LE, no length.
fn live_wav_header() -> Vec<u8> {
    let mut h = Vec::new();
    h.extend_from_slice(b"RIFF\xff\xff\xff\xffWAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&44_100u32.to_le_bytes());
    h.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
    h.extend_from_slice(&4u16.to_le_bytes());
    h.extend_from_slice(&16u16.to_le_bytes());
    h.extend_from_slice(b"data\xff\xff\xff\xff");
    h
}

#[test]
fn software_plane_rings_buffer_100ms_ahead_bounded_by_hold_bank() {
    use super::decode::plane_slots;
    use super::{HOLD_BANK, PLANE_SLOTS};
    // Hardware planes stay at PLANE_SLOTS (bounded by extra_hw_frames).
    assert_eq!(plane_slots(true, 16_667), PLANE_SLOTS);
    assert_eq!(plane_slots(true, 41_667), PLANE_SLOTS);
    // Software planes keep ~100 ms buffered ahead, clamped to [PLANE_SLOTS, HOLD_BANK].
    assert_eq!(plane_slots(false, 16_666), 7);
    assert_eq!(plane_slots(false, 16_683), 6);
    assert_eq!(plane_slots(false, 33_333), 4);
    assert_eq!(plane_slots(false, 41_667), PLANE_SLOTS);
    assert_eq!(plane_slots(false, 4_000), HOLD_BANK);
}
