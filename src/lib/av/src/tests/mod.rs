use std::ffi::{c_char, c_int, CStr, CString};

use crate::*;

/// A clip made by the ffmpeg CLI from FFmpeg's test sources (`inputs`
/// are lavfi graphs), or None without the CLI.
pub(super) fn clip(name: &str, inputs: &[&str], codecs: &[&str]) -> Option<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!("matte-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args(["-v", "error", "-y"]);
    for i in inputs {
        cmd.args(["-f", "lavfi", "-i", i]);
    }
    let ok = cmd
        .args(codecs)
        .arg(&path)
        .status()
        .is_ok_and(|s| s.success());
    if !ok {
        eprintln!("no ffmpeg CLI: skipped");
    }
    ok.then_some(path)
}

#[test]
fn a_stream_without_a_decoder_is_named() {
    // C64 pictures: FFmpeg codes them, but can't decode them.
    let Some(path) = clip(
        "c64.nut",
        &["testsrc=size=320x200:rate=25:duration=1"],
        &["-c:v", "a64multi"],
    ) else {
        return;
    };
    let e = Media::open(path.to_str().unwrap(), false).err().unwrap();
    assert_eq!(e, "no video decoder for an unknown codec");
}

#[test]
fn decodes_video_and_audio_in_order() {
    // 2 s of 1280x720 at 24000/1001 with a stereo tone, losslessly coded
    // so every frame and sample comes back.
    let Some(path) = clip(
        "av.mkv",
        &[
            "testsrc2=size=1280x720:rate=24000/1001:duration=2",
            "sine=frequency=440:sample_rate=48000:duration=2",
        ],
        &["-c:v", "ffv1", "-c:a", "pcm_s16le", "-ac", "2"],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    let i = m.info();
    assert_eq!(i.video, Some((1280, 720)));
    assert_eq!(i.fps, (24000, 1001));
    assert_eq!(i.audio.as_ref().map(|a| a.1), Some(2));
    m.set_video_output(1920, 1080);
    assert_eq!(m.set_audio_output(48000, 2, 16).unwrap(), 2);
    let mut frame = vec![0u8; 1920 * 1080 * 4];
    let (mut videos, mut samples, mut last) = (0, 0, -1);
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(pts) => {
                let pts = pts.unwrap();
                assert!(pts > last, "video in order");
                last = pts;
                m.video(&mut frame, 1920 * 4).unwrap();
                videos += 1;
            }
            Frame::Audio(_) => samples += m.audio().unwrap().len() / 4, // S16 stereo
            Frame::End => break,
        }
    }
    assert_eq!(videos, 48, "2 s at 23.976");
    assert!((95_000..=96_100).contains(&samples), "{samples} samples");
    // 16:9 into 16:9: no bars, picture everywhere.
    let px = |x: usize, y: usize| &frame[(y * 1920 + x) * 4..][..3];
    assert_ne!(px(960, 540), [0, 0, 0]);
}

/// The V4L2 M2M decoder (the Pi 3's, decision 0053) takes the codecs
/// the policy gives it, within its size, in 8-bit 4:2:0 only.
#[test]
fn m2m_takes_listed_codecs_within_limits() {
    let h264 = [M2mCodec {
        codec: "h264".into(),
        max_width: 1920,
        max_height: 1088,
    }];
    assert!(m2m_takes(&h264, "h264", 1920, 1080, "yuv420p"));
    assert!(m2m_takes(&h264, "h264", 1920, 1088, "yuvj420p"));
    assert!(
        m2m_takes(&h264, "h264", 1280, 720, ""),
        "format unknown: tried"
    );
    assert!(!m2m_takes(&h264, "h264", 3840, 2160, "yuv420p"), "too big");
    assert!(
        !m2m_takes(&h264, "h264", 1920, 1080, "yuv420p10le"),
        "10-bit"
    );
    assert!(!m2m_takes(&h264, "h264", 1920, 1080, "yuv422p"), "4:2:2");
    assert!(
        !m2m_takes(&h264, "hevc", 1920, 1080, "yuv420p"),
        "not listed"
    );
    assert!(!m2m_takes(&[], "h264", 1920, 1080, "yuv420p"));
}

/// With H.264 given to a V4L2 M2M decoder and no such device (a PC, a
/// Pi whose decoder doesn't start), the GPU or the CPU decodes it, as
/// before.
#[test]
fn without_an_m2m_device_h264_is_decoded_by_another_decoder() {
    let Some(path) = clip(
        "m2m.mkv",
        &["testsrc2=size=640x360:rate=25:duration=1"],
        &[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-pix_fmt",
            "yuv420p",
        ],
    ) else {
        return;
    };
    let o = OpenOptions {
        hwaccel: true,
        ..OpenOptions::default()
    };
    // Only this test sets the list (no other opens H.264 with hwaccel).
    set_m2m_codecs(vec![M2mCodec {
        codec: "h264".into(),
        max_width: 1920,
        max_height: 1088,
    }]);
    let opened = Media::open_with(path.to_str().unwrap(), &o);
    set_m2m_codecs(Vec::new());
    let mut m = opened.unwrap();
    m.set_video_output(640, 360);
    let mut frame = vec![0u8; 640 * 360 * 4];
    let mut videos = 0;
    while videos < 25 {
        match m.next_frame().unwrap() {
            Frame::Video(_) => {
                m.video(&mut frame, 640 * 4).unwrap();
                videos += 1;
            }
            Frame::Audio(_) => {}
            Frame::End => break,
        }
    }
    assert_eq!(videos, 25);
    let d = m.info().details;
    if !d.hw_driver.starts_with("V4L2 M2M") {
        let format = if m.info().hw { "vaapi" } else { "yuv420p" };
        assert_eq!(d.frame_format, format, "{d:?}");
    }
}

/// When the CPU must not decode a video, the decoder that uses the GPU
/// opens it, even where FFmpeg's default one is software only (AV1's
/// dav1d); never a V4L2 M2M one, which only the board's list chooses.
#[test]
fn video_the_cpu_must_not_decode_opens_with_a_hardware_decoder() {
    extern "C" {
        fn tav_decoder_on(codec: *const c_char, device: *const c_char) -> *const c_char;
    }
    let on = |codec: &str, device: &str| {
        let (codec, device) = (CString::new(codec).unwrap(), CString::new(device).unwrap());
        let name = unsafe { tav_decoder_on(codec.as_ptr(), device.as_ptr()) };
        (!name.is_null()).then(|| unsafe { CStr::from_ptr(name) }.to_str().unwrap())
    };
    assert_eq!(on("ffv1", "vaapi"), None, "no GPU decodes it");
    assert_eq!(on("nonsense", "vaapi"), None);
    for codec in ["h264", "hevc", "mpeg2video", "mpeg4", "vc1", "vp8", "vp9"] {
        let name = on(codec, "drm");
        assert!(!name.is_some_and(|n| n.contains("v4l2m2m")), "{name:?}");
    }
    if on("hevc", "vaapi").is_none() {
        eprintln!("FFmpeg without VA-API: skipped");
        return;
    }
    assert_eq!(on("hevc", "vaapi"), Some("hevc"));
    assert_eq!(on("av1", "vaapi"), Some("av1"), "not libdav1d");
}

/// Video the CPU must not decode (issue #126) isn't opened when no
/// hardware decoder takes it; other codecs, and titles opened without
/// hardware decoding, still decode in software.
#[test]
fn video_the_cpu_must_not_decode_is_refused() {
    assert_eq!(
        software_refused("software video decoding is off for hevc"),
        Some("hevc")
    );
    assert_eq!(
        software_refused("software video decoding is off for "),
        None
    );
    assert_eq!(
        software_refused("Can't play this: software video decoding is off for mpeg2video"),
        Some("mpeg2video")
    );
    assert_eq!(
        software_refused("video: software video decoding is off for h264 (x)"),
        Some("h264")
    );
    assert_eq!(software_refused("no video decoder for hevc"), None);
    // FFV1: no GPU decodes it through VA-API or DRM, so whatever this
    // machine has, only the CPU could.
    let Some(path) = clip(
        "nosw.mkv",
        &["testsrc2=size=320x240:rate=25:duration=1"],
        &["-c:v", "ffv1"],
    ) else {
        return;
    };
    let path = path.to_str().unwrap();
    let open = |hwaccel, software_video| {
        Media::open_with(
            path,
            &OpenOptions {
                hwaccel,
                software_video,
                ..OpenOptions::default()
            },
        )
    };
    for refused in [
        SoftwareVideo::Refused,
        SoftwareVideo::RefusedFor(vec!["h264".into(), "ffv1".into()]),
    ] {
        let e = open(true, refused.clone()).err().expect("refused");
        assert_eq!(e, "software video decoding is off for ffv1", "{refused:?}");
        assert_eq!(software_refused(&e), Some("ffv1"));
    }
    for allowed in [
        (true, SoftwareVideo::Allowed),
        (true, SoftwareVideo::RefusedFor(vec!["hevc".into()])),
        (false, SoftwareVideo::Refused),
    ] {
        let mut m = open(allowed.0, allowed.1.clone()).unwrap();
        m.set_video_output(320, 240);
        let mut frame = vec![0u8; 320 * 240 * 4];
        let mut videos = 0;
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(_) => {
                    m.video(&mut frame, 320 * 4).unwrap();
                    videos += 1;
                }
                Frame::Audio(_) => {}
                Frame::End => break,
            }
        }
        assert_eq!(videos, 25, "{allowed:?}");
    }
}

#[test]
fn decodes_24_bit_sound_to_s32() {
    // 24-bit 5.1: comes out as S32 with the bits under 16 kept, in
    // ALSA's channel order.
    let Some(path) = clip(
        "s24.mkv",
        &["aevalsrc=0.5*sin(2*PI*440*t):s=96000:d=1"],
        &[
            "-af",
            "pan=5.1|FL=c0|FR=0*c0|FC=0*c0|LFE=0*c0|BL=0*c0|BR=0*c0",
            "-c:a",
            "pcm_s24le",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    assert_eq!(m.set_audio_output(96000, 6, 24).unwrap(), 6);
    let (mut frames, mut fine) = (0, false);
    while let Ok(f) = m.next_frame() {
        match f {
            Frame::Audio(_) => {
                let a = m.audio().unwrap();
                assert_eq!(a.len() % (6 * 4), 0);
                for frame in a.chunks(24) {
                    let s = |c: usize| {
                        i32::from_le_bytes(frame[c * 4..c * 4 + 4].try_into().unwrap())
                    };
                    // Only front left carries the tone.
                    assert!((1..6).all(|c| s(c) == 0), "silent channels");
                    fine |= s(0) & 0xff00 != 0;
                }
                frames += a.len() / 24;
            }
            Frame::End => break,
            Frame::Video(_) => {}
        }
    }
    assert!((95_000..=96_100).contains(&frames), "{frames} frames");
    assert!(fine, "24-bit precision kept");
}

#[test]
fn plays_16_and_24_bit_samples() {
    // ALSA's null device takes any format; frames are counted in the
    // right size (a wrong stride would read past the buffer).
    for (bits, bytes) in [(16, 2), (24, 4)] {
        let Ok(mut p) = Pcm::open("null", 48000, 6, bits) else {
            eprintln!("no ALSA null device: skipped");
            return;
        };
        p.write(&vec![0u8; 480 * 6 * bytes]).unwrap();
    }
}

extern "C" {
    fn tone_curve(profile: c_int, nits: f64, peak: f64) -> f64;
}

#[test]
fn tone_curves() {
    let c =
        |p: ToneMapping, nits: f64, peak: f64| unsafe { tone_curve(p as c_int, nits, peak) };
    for p in [
        ToneMapping::Natural,
        ToneMapping::Bright,
        ToneMapping::Filmic,
        ToneMapping::Reference,
    ] {
        // Black stays black, the content's peak reaches the screen's
        // white, and brighter is never darker.
        assert_eq!(c(p, 0.0, 1000.0), 0.0);
        assert!((c(p, 1000.0, 1000.0) - 1.0).abs() < 1e-6, "{p:?} peak");
        let v: Vec<f64> = (0..=100).map(|i| c(p, i as f64 * 10.0, 1000.0)).collect();
        assert!(v.windows(2).all(|w| w[1] >= w[0]), "{p:?} monotonic");
    }
    // Natural is exact in the shadows and mid-tones (below the knee)...
    assert!((c(ToneMapping::Natural, 50.0, 1000.0) - 50.0 / 203.0).abs() < 1e-3);
    // ...and rolls diffuse white off to keep room for highlights.
    let white = c(ToneMapping::Natural, 203.0, 1000.0);
    assert!((0.5..0.8).contains(&white), "{white}");
    // Bright lifts it; Reference keeps it at the screen's white and
    // clips above; Filmic is darker.
    assert!(c(ToneMapping::Bright, 203.0, 1000.0) > white);
    assert_eq!(c(ToneMapping::Reference, 203.0, 1000.0), 1.0);
    assert_eq!(c(ToneMapping::Reference, 600.0, 1000.0), 1.0);
    assert!(c(ToneMapping::Filmic, 50.0, 1000.0) < c(ToneMapping::Natural, 50.0, 1000.0));
    // Content no brighter than SDR is not compressed.
    assert!((c(ToneMapping::Natural, 100.0, 203.0) - 100.0 / 203.0).abs() < 1e-9);
}

/// Where the picture is in the pixels: as large as fits the screen, in its
/// own shape, which the shell keeps where an app places its video.
#[test]
fn says_where_the_picture_is() {
    for (name, size, sar, picture) in [
        ("portrait.mkv", "360x640", "1", (656, 0, 608, 1080)),
        ("square.mkv", "320x320", "1", (420, 0, 1080, 1080)),
        ("wide.mkv", "640x360", "1", (0, 0, 1920, 1080)),
        // Anamorphic: 720x576 shown at 16:9, 360x360 at 1:2.
        ("pal.mkv", "720x576", "64/45", (0, 0, 1920, 1080)),
        ("tall.mkv", "360x360", "1/2", (690, 0, 540, 1080)),
    ] {
        let input = format!("testsrc2=size={size}:rate=25:duration=0.2,setsar={sar}");
        let Some(path) = clip(name, &[&input], &["-c:v", "ffv1"]) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        m.set_video_output(1920, 1080);
        while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
        let mut px = vec![0u8; 1920 * 1080 * 4];
        let (at, yuv) = m.video_for_shell(&mut px, 1920 * 4).unwrap();
        assert_eq!((at, yuv), (picture, None), "{name}");
    }
}

#[test]
fn tone_maps_hdr_frames() {
    // Grey at PQ 0.58 (diffuse white, 203 nits) in BT.2020, 10-bit.
    let Some(pq) = clip(
        "pq.mkv",
        &["color=c=0x949494:size=320x180:rate=25:duration=0.2"],
        &[
            "-vf",
            "format=yuv420p10le,setparams=color_trc=smpte2084:color_primaries=bt2020:colorspace=bt2020nc",
            "-c:v",
            "ffv1",
        ],
    ) else {
        return;
    };
    let grey = |m: &mut Media| {
        m.set_video_output(320, 180);
        let mut frame = vec![0u8; 320 * 180 * 4];
        while m.next_frame().unwrap() != Frame::Video(Some(0)) {}
        m.video(&mut frame, 320 * 4).unwrap();
        frame[(90 * 320 + 160) * 4]
    };
    let mut m = Media::open(pq.to_str().unwrap(), false).unwrap();
    let mut level = |p| {
        m.set_tone_mapping(p);
        m.seek(0).unwrap();
        grey(&mut m)
    };
    let (natural, reference, filmic) = (
        level(ToneMapping::Natural),
        level(ToneMapping::Reference),
        level(ToneMapping::Filmic),
    );
    // Reference: diffuse white is the screen's white. Natural rolls it
    // off a little, Filmic more.
    assert!(reference >= 250, "{reference}");
    assert!((190..250).contains(&natural), "{natural}");
    assert!(filmic < natural, "{filmic} < {natural}");
    assert!(
        m.info().details.tone_map.starts_with("Filmic · PQ"),
        "{}",
        m.info().details.tone_map
    );

    // A screen in the TV's own PQ signal: the frame as it is, 10-bit.
    // Grey at PQ 0.58: code 593 of 1023 in each channel.
    m.set_hdr_output(Transfer::Pq);
    m.seek(0).unwrap();
    m.set_video_output(320, 180);
    let mut frame = vec![0u8; 320 * 180 * 4];
    while m.next_frame().unwrap() != Frame::Video(Some(0)) {}
    m.video(&mut frame, 320 * 4).unwrap();
    let px = u32::from_le_bytes(frame[(90 * 320 + 160) * 4..][..4].try_into().unwrap());
    let (r, g, b) = ((px >> 20) & 1023, (px >> 10) & 1023, px & 1023);
    assert!(
        (588..=598).contains(&r) && r.abs_diff(g) <= 2 && g.abs_diff(b) <= 2,
        "{r} {g} {b}"
    );
    assert_eq!(m.info().details.tone_map, "", "not tone-mapped");

    // The same picture tagged SDR is shown as coded, not tone-mapped.
    let Some(sdr) = clip(
        "sdr.mkv",
        &["color=c=0x949494:size=320x180:rate=25:duration=0.2"],
        &["-c:v", "ffv1"],
    ) else {
        return;
    };
    let mut m = Media::open(sdr.to_str().unwrap(), false).unwrap();
    assert!((146..=150).contains(&grey(&mut m)));
    assert_eq!(m.info().details.tone_map, "");
}

#[test]
fn passes_compressed_sound_through_as_iec61937() {
    // (encoder, passthrough mode, IEC 61937 data type, rate, channels)
    let cases = [
        ("ac3", "ac3", 0x01, 48000, 2),
        ("eac3", "eac3", 0x15, 192000, 2),
        ("dca", "dts", 0x0b, 48000, 2), // DTS type I (512 samples a frame)
        ("truehd", "truehd", 0x16, 192000, 8), // MAT, high bit rate
    ];
    for (enc, mode, kind, rate, ch) in cases {
        let Some(path) = clip(
            &format!("pt-{mode}.mkv"),
            &["sine=frequency=440:sample_rate=48000:duration=2"],
            &["-ac", "2", "-c:a", enc, "-strict", "-2"],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
        assert_eq!(
            m.set_passthrough(Some(mode)).unwrap(),
            Some((rate, ch)),
            "{mode}"
        );
        let (mut frames, mut bursts) = (0usize, 0);
        let mut times = Vec::new();
        loop {
            match m.next_frame().unwrap() {
                Frame::Audio(pts) => {
                    let a = m.audio().unwrap();
                    times.push((pts.unwrap(), a.len() / (ch as usize * 2)));
                    // Whole bursts each time (the muxer's output is
                    // flushed per packet).
                    let w0 = u16::from_le_bytes([a[0], a[1]]);
                    let w1 = u16::from_le_bytes([a[2], a[3]]);
                    assert_eq!((w0, w1), (0xF872, 0x4E1F), "{mode}: starts on a burst");
                    assert_eq!(a.len() % (ch as usize * 2), 0);
                    // Each burst starts with Pa Pb (F872 4E1F) and its type.
                    let w = |i: usize| u16::from_le_bytes([a[i], a[i + 1]]);
                    for i in (0..a.len().saturating_sub(6)).step_by(2) {
                        if w(i) == 0xF872 && w(i + 2) == 0x4E1F {
                            assert_eq!(w(i + 4) & 0x7f, kind, "{mode} data type");
                            bursts += 1;
                        }
                    }
                    frames += a.len() / (ch as usize * 2);
                }
                Frame::End => break,
                Frame::Video(_) => {}
            }
        }
        assert!(bursts > 10, "{mode}: {bursts} bursts");
        // Each burst is stamped with its first packet's time: they
        // follow on from each other (TrueHD's muxer holds 24 packets
        // per burst; stamping the last one's was 19 ms late).
        eprintln!("{mode}: first bursts at {:?}", &times[..3]);
        for w in times.windows(2) {
            let expect = w[0].0 + (w[0].1 as i64 * 1_000_000 / rate as i64);
            assert!(
                (w[1].0 - expect).abs() <= 1_000,
                "{mode}: {:?} then {:?}, expected {expect}",
                w[0],
                w[1]
            );
        }
        // The bursts take the clip's time at the IEC rate.
        let secs = frames as f64 / rate as f64;
        assert!((1.8..2.2).contains(&secs), "{mode}: {secs} s");
        // And back to decoding.
        assert_eq!(m.set_passthrough(None).unwrap(), None);
    }
    // A mode that doesn't suit the track is refused.
    let Some(path) = clip("pt-aac.mkv", &["sine=duration=1"], &["-c:a", "aac"]) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    assert!(m.set_passthrough(Some("ac3")).is_err());
}

#[test]
fn letterboxes_a_4_3_picture() {
    let Some(path) = clip(
        "4x3.mkv",
        &["testsrc2=size=640x480:rate=25:duration=1"],
        &["-c:v", "ffv1"],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_video_output(1920, 1080);
    let mut frame = vec![0u8; 1920 * 1080 * 4];
    while m.next_frame().unwrap() != Frame::End {
        if m.video(&mut frame, 1920 * 4).is_ok() {
            break;
        }
    }
    let px = |x: usize, y: usize| &frame[(y * 1920 + x) * 4..][..3];
    // 4:3 in 1080 tall is 1440 wide: 240 px bars each side.
    assert_eq!(px(100, 540), [0, 0, 0]);
    assert_eq!(px(1820, 540), [0, 0, 0]);
    assert_ne!(px(960, 300), [0, 0, 0]);
}

const FONT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../assets/fonts/Inter-Variable.ttf"
);

/// An SRT file: "HELLO THERE" from 0.5 s to 2.5 s.
fn srt(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("matte-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    std::fs::write(&path, "1\n00:00:00,500 --> 00:00:02,500\nHELLO THERE\n\n").unwrap();
    path
}

/// Bright pixels in the bottom third of a black picture: subtitle text.
fn text_pixels(m: &mut Media, at_us: i64) -> usize {
    let (w, h) = (640usize, 360usize);
    m.set_video_output(w as u32, h as u32);
    m.seek(0).unwrap();
    let mut frame = vec![0u8; w * h * 4];
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(Some(p)) if p >= at_us => break,
            Frame::End => panic!("no frame at {at_us}"),
            _ => {}
        }
    }
    m.video(&mut frame, w * 4).unwrap();
    frame[w * 4 * (h * 2 / 3)..]
        .chunks(4)
        .filter(|p| p[0] > 200 && p[1] > 200 && p[2] > 200)
        .count()
}

/// Subtitles as a layer of their own (frames on a display plane): laid
/// out once while they don't change, drawn premultiplied on clear
/// pixels, only on their rows, gone after their end.
#[test]
fn subtitles_as_a_layer() {
    let Some(path) = clip(
        "layer.mkv",
        &["color=black:size=320x240:rate=25:duration=3"],
        &["-c:v", "ffv1"],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_subtitle_font(FONT);
    let sub = srt("layer.srt");
    let id = m
        .add_subtitle_file(sub.to_str().unwrap(), None, None)
        .unwrap();
    m.select_subtitle(Some(id)).unwrap();
    let (w, h) = (640usize, 360usize);
    m.set_video_output(w as u32, h as u32);
    m.seek(0).unwrap();
    let mut sigs = Vec::new();
    let mut layer = vec![0u8; w * h * 4];
    let mut rows = None;
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(Some(p)) => {
                let sig = m.subtitle_sig();
                sigs.push((p, sig));
                if p >= 1_000_000 && rows.is_none() {
                    assert_ne!(sig, 0, "showing at {p}");
                    rows = m.draw_subtitles(&mut layer, w * 4);
                }
            }
            Frame::End => break,
            _ => {}
        }
    }
    assert!(
        sigs.iter()
            .filter(|(p, _)| *p < 500_000 || *p >= 2_500_000)
            .all(|(_, s)| *s == 0),
        "none outside 0.5-2.5 s"
    );
    let shown: std::collections::BTreeSet<i64> = sigs
        .iter()
        .filter(|(p, _)| (600_000..2_400_000).contains(p))
        .map(|(_, s)| *s)
        .collect();
    assert_eq!(
        shown.len(),
        1,
        "the same while the text doesn't change: {shown:?}"
    );
    let (y0, y1) = rows.expect("drawn");
    assert!(
        y0 > h as u32 / 2 && y1 <= h as u32,
        "near the bottom: {y0}..{y1}"
    );
    let px: Vec<&[u8]> = layer.chunks(4).collect();
    assert!(
        px[..y0 as usize * w].iter().all(|p| p == &[0, 0, 0, 0]),
        "clear above"
    );
    let opaque = px.iter().filter(|p| p[3] == 255).count();
    assert!(opaque > 50, "text drawn ({opaque} px)");
    // Premultiplied: no colour brighter than its alpha.
    assert!(px
        .iter()
        .all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]));
}

/// A PGS stream (a Blu-ray's subtitles) for a 320x240 picture: 160x20 boxes
/// at (80, 200), each with its start and end in ms and its colour (Y Cr Cb).
/// A box ends with an empty presentation, unless the next starts there.
fn pgs(boxes: &[(u32, u32, [u8; 3])]) -> Vec<u8> {
    fn segment(out: &mut Vec<u8>, ms: u32, kind: u8, body: &[u8]) {
        out.extend(b"PG");
        out.extend((ms * 90).to_be_bytes());
        out.extend([0; 4]);
        out.push(kind);
        out.extend((body.len() as u16).to_be_bytes());
        out.extend(body);
    }
    let composition = |ms: u32, objects: &[u8]| {
        let mut b = vec![1, 64, 0, 240, 0x10];
        b.extend((ms as u16).to_be_bytes());
        b.extend([0x80, 0, 0, (objects.len() / 8) as u8]);
        b.extend(objects);
        b
    };
    const WINDOW: [u8; 10] = [1, 0, 0, 80, 0, 200, 0, 160, 0, 20];
    let mut out = Vec::new();
    // The stream starts with the clip.
    segment(&mut out, 0, 0x16, &composition(0, &[]));
    segment(&mut out, 0, 0x80, &[]);
    for (i, &(start, end, [y, cr, cb])) in boxes.iter().enumerate() {
        let object = [0, 0, 0, 0, 0, 80, 0, 200];
        segment(&mut out, start, 0x16, &composition(start, &object));
        segment(&mut out, start, 0x17, &WINDOW);
        segment(&mut out, start, 0x14, &[0, 0, 1, y, cr, cb, 255]);
        // 20 lines, each a run of 160 pixels of colour 1.
        let lines = [0, 0xC0, 160, 1, 0, 0].repeat(20);
        let mut data = vec![0, 0, 0, 0xC0, 0, 0, lines.len() as u8 + 4, 0, 160, 0, 20];
        data.extend(lines);
        segment(&mut out, start, 0x15, &data);
        segment(&mut out, start, 0x80, &[]);
        if boxes.get(i + 1).is_none_or(|n| n.0 != end) {
            segment(&mut out, end, 0x16, &composition(end, &[]));
            segment(&mut out, end, 0x17, &WINDOW);
            segment(&mut out, end, 0x80, &[]);
        }
    }
    out
}

/// Picture subtitles show from their start to their end, each with its own
/// picture, though they are in the same place: after a moment without any,
/// one right after the other, and after a seek.
#[test]
fn picture_subtitles_show_at_their_time() {
    let dir = std::env::temp_dir().join(format!("matte-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sup = dir.join("layer.sup");
    let boxes = [
        (500, 1000, [81, 240, 90]),
        (2000, 2500, [41, 110, 240]),
        (2500, 3000, [145, 34, 54]),
    ];
    std::fs::write(&sup, pgs(&boxes)).unwrap();
    let Some(path) = clip(
        "pgs.mkv",
        &["color=black:size=320x240:rate=25:duration=4"],
        &["-i", sup.to_str().unwrap(), "-c:v", "ffv1", "-c:s", "copy"],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    let id = m.tracks().iter().find(|t| t.bitmap).unwrap().id;
    m.select_subtitle(Some(id)).unwrap();
    let (w, h) = (640usize, 480usize);
    m.set_video_output(w as u32, h as u32);
    let shown = |m: &mut Media, from: i64| {
        m.seek(from).unwrap();
        let mut shown: Vec<(i64, i64, char)> = Vec::new();
        loop {
            match m.next_frame().unwrap() {
                Frame::Video(Some(p)) if p >= from => {
                    let sig = m.subtitle_sig();
                    if sig == 0 {
                        continue;
                    }
                    let mut layer = vec![0u8; w * h * 4];
                    assert_eq!(m.draw_subtitles(&mut layer, w * 4), Some((400, 440)));
                    let colour = match &layer[(420 * w + 320) * 4..][..3] {
                        [b, g, r] if r > b && r > g => 'r',
                        [b, g, _] if b > g => 'b',
                        _ => 'g',
                    };
                    match shown.last_mut() {
                        Some((_, end, c)) if *c == colour => *end = p,
                        _ => shown.push((p, p, colour)),
                    }
                }
                Frame::End => return shown,
                _ => {}
            }
        }
    };
    let all = [
        (520_000, 960_000, 'r'),
        (2_000_000, 2_480_000, 'b'),
        (2_520_000, 2_960_000, 'g'),
    ];
    assert_eq!(shown(&mut m, 0), all);
    assert_eq!(shown(&mut m, 1_500_000), all[1..]);
}

/// The subtitle layer at 1 s (its BGRA bytes, premultiplied) and the
/// rows drawn, for the file `sub` in `style`.
fn styled_layer(sub: &std::path::Path, style: SubtitleStyle) -> Option<(Vec<u8>, u32, u32)> {
    let path = clip(
        "layer.mkv",
        &["color=black:size=320x240:rate=25:duration=3"],
        &["-c:v", "ffv1"],
    )?;
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_subtitle_font(FONT);
    m.set_subtitle_style(&style);
    let id = m
        .add_subtitle_file(sub.to_str().unwrap(), None, None)
        .unwrap();
    m.select_subtitle(Some(id)).unwrap();
    let (w, h) = (640usize, 360usize);
    m.set_video_output(w as u32, h as u32);
    m.seek(0).unwrap();
    let mut layer = vec![0u8; w * h * 4];
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(Some(p)) if p >= 1_000_000 => {
                // libass renders for the signature, then it's drawn.
                assert_ne!(m.subtitle_sig(), 0, "showing at {p}");
                let (y0, y1) = m.draw_subtitles(&mut layer, w * 4).expect("drawn");
                return Some((layer, y0, y1));
            }
            Frame::End => panic!("no subtitle at 1 s"),
            _ => {}
        }
    }
}

/// Opaque pixels of the layer for which `f(r, g, b)` holds.
fn count(layer: &[u8], f: impl Fn(u8, u8, u8) -> bool) -> usize {
    layer
        .chunks(4)
        .filter(|p| p[3] == 255 && f(p[2], p[1], p[0]))
        .count()
}

/// The viewer's look (decision 0050) on plain text: colour, box, size.
#[test]
fn plain_text_subtitles_take_the_viewers_style() {
    let sub = srt("style.srt");
    let Some((plain, y0, y1)) = styled_layer(&sub, SubtitleStyle::default()) else {
        return;
    };
    let yellow = |r: u8, g: u8, b: u8| r > 200 && g > 180 && b < 100;
    assert_eq!(count(&plain, yellow), 0, "white by default");
    let black = |r: u8, g: u8, b: u8| r < 30 && g < 30 && b < 30;
    let outline = count(&plain, black);

    let (layer, ..) = styled_layer(
        &sub,
        SubtitleStyle {
            rgb: [0xFF, 0xE0, 0x30],
            ..SubtitleStyle::default()
        },
    )
    .unwrap();
    assert!(count(&layer, yellow) > 50, "yellow text");

    let (layer, ..) = styled_layer(
        &sub,
        SubtitleStyle {
            background: SubtitleBackground::Box,
            ..SubtitleStyle::default()
        },
    )
    .unwrap();
    let boxed = count(&layer, black);
    assert!(boxed > outline * 3, "a black box: {boxed} vs {outline}");

    let (_, b0, b1) = styled_layer(
        &sub,
        SubtitleStyle {
            scale: 1.6,
            ..SubtitleStyle::default()
        },
    )
    .unwrap();
    assert!(
        (b1 - b0) as f32 > (y1 - y0) as f32 * 1.4,
        "taller: {}..{} vs {y0}..{y1}",
        b0,
        b1
    );
}

/// A subtitle on two lines has one box behind it: no darker band where
/// boxes of each line would overlap.
#[test]
fn a_box_behind_two_lines_is_even() {
    let dir = std::env::temp_dir().join(format!("matte-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sub = dir.join("two-lines.srt");
    std::fs::write(
        &sub,
        "1\n00:00:00,500 --> 00:00:02,500\nHELLO THERE, A LONGER LINE\nAND A SECOND ONE\n\n",
    )
    .unwrap();
    let Some((layer, ..)) = styled_layer(
        &sub,
        SubtitleStyle {
            background: SubtitleBackground::SemiTransparentBox,
            ..SubtitleStyle::default()
        },
    ) else {
        return;
    };
    // The box: black, premultiplied, so (0, 0, 0, alpha).
    let mut alphas = std::collections::BTreeMap::<u8, usize>::new();
    for p in layer.chunks(4) {
        if p[3] > 0 && p[..3] == [0, 0, 0] {
            *alphas.entry(p[3]).or_default() += 1;
        }
    }
    let (&box_alpha, &n) = alphas.iter().max_by_key(|(_, n)| **n).expect("a box");
    let darker: usize = alphas.range(box_alpha + 20..).map(|(_, n)| n).sum();
    assert!(
        darker * 100 < n,
        "one even box ({n} px at alpha {box_alpha}), not {darker} px darker"
    );
}

/// Authored ASS keeps its own colours; only the size is the viewer's.
#[test]
fn authored_ass_keeps_its_style_but_not_its_size() {
    let dir = std::env::temp_dir().join(format!("matte-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let sub = dir.join("authored.ass");
    // Red text (&HBBGGRR), no outline.
    std::fs::write(
        &sub,
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 384\nPlayResY: 288\n\n\
         [V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, \
         OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, \
         Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
         Style: Default,Inter,16,&H000000FF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,0,0,2,10,10,10,1\n\n\
         [Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
         Dialogue: 0,0:00:00.50,0:00:02.50,Default,,0,0,0,,HELLO THERE\n",
    )
    .unwrap();
    let red = |r: u8, g: u8, b: u8| r > 200 && g < 80 && b < 80;
    let Some((own, y0, y1)) = styled_layer(&sub, SubtitleStyle::default()) else {
        return;
    };
    assert!(count(&own, red) > 50, "its red");
    let (layer, b0, b1) = styled_layer(
        &sub,
        SubtitleStyle {
            scale: 1.6,
            rgb: [0xFF, 0xE0, 0x30],
            background: SubtitleBackground::Box,
            ..SubtitleStyle::default()
        },
    )
    .unwrap();
    assert!(count(&layer, red) > 50, "still red");
    assert!((b1 - b0) as f32 > (y1 - y0) as f32 * 1.4, "but larger");
}

/// Over HDR tone-mapped for an SDR screen (by the GPU), the subtitle
/// layer is SDR as the picture is; with the TV in HDR, in its signal.
#[test]
fn subtitle_layer_over_hdr_is_in_the_screens_signal() {
    let Some(path) = clip(
        "layer-hdr.mkv",
        &["color=black:size=320x240:rate=25:duration=2"],
        &[
            "-pix_fmt",
            "yuv420p10le",
            "-c:v",
            "libx265",
            "-x265-params",
            "log-level=error:colorprim=bt2020:transfer=smpte2084:colormatrix=bt2020nc",
            "-preset",
            "ultrafast",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_subtitle_font(FONT);
    let id = m
        .add_subtitle_file(srt("layer-hdr.srt").to_str().unwrap(), None, None)
        .unwrap();
    m.select_subtitle(Some(id)).unwrap();
    let (w, h) = (640usize, 360usize);
    m.set_video_output(w as u32, h as u32);
    m.seek(0).unwrap();
    loop {
        if let Frame::Video(Some(p)) = m.next_frame().unwrap() {
            if p >= 1_000_000 {
                break;
            }
        }
    }
    assert_ne!(m.subtitle_sig(), 0);
    // The brightest opaque pixel: the text's white.
    let white = |m: &mut Media| {
        let mut layer = vec![0u8; w * h * 4];
        m.draw_subtitles(&mut layer, w * 4).expect("drawn");
        layer
            .chunks(4)
            .filter(|p| p[3] == 255)
            .map(|p| p[0].max(p[1]).max(p[2]))
            .max()
            .unwrap()
    };
    assert!(white(&mut m) >= 250, "SDR white over tone-mapped HDR");
    m.set_hdr_output(Transfer::Pq);
    let pq = white(&mut m);
    // 203 nits in PQ: 58% of the signal.
    assert!((140..=156).contains(&pq), "white in the PQ signal: {pq}");
    // The viewer's brightness: 100 nits is 51% of the signal, 300 is 62%.
    let mut at = |nits| {
        m.set_subtitle_style(&SubtitleStyle {
            hdr_white_nits: nits,
            ..SubtitleStyle::default()
        });
        white(&mut m)
    };
    let (dim, bright) = (at(100.0), at(300.0));
    assert!((122..=138).contains(&dim), "100 nits: {dim}");
    assert!((150..=166).contains(&bright), "300 nits: {bright}");
}

#[test]
fn audio_and_subtitle_tracks() {
    let sub = srt("in.srt");
    let Some(path) = clip(
        "tracks.mkv",
        &[
            "color=black:size=320x240:rate=25:duration=3",
            "sine=frequency=440:duration=3",
            "sine=frequency=880:duration=3",
        ],
        &[
            "-i",
            sub.to_str().unwrap(),
            "-map",
            "0",
            "-map",
            "1",
            "-map",
            "2",
            "-map",
            "3",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
            "-c:s",
            "srt",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=fra",
            "-metadata:s:s:0",
            "language=eng",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_subtitle_font(FONT);
    let tracks = m.tracks();
    let langs: Vec<(bool, Option<&str>)> = tracks
        .iter()
        .map(|t| (t.audio, t.language.as_deref()))
        .collect();
    assert_eq!(
        langs,
        vec![
            (true, Some("eng")),
            (true, Some("fra")),
            (false, Some("eng"))
        ]
    );
    assert!(!tracks[2].bitmap && !tracks[2].external);
    let (a, s) = m.selected();
    assert_eq!((a, s), (Some(tracks[0].id), None));

    // Another audio track, same output.
    assert_eq!(m.set_audio_output(48000, 2, 16).unwrap(), 2);
    m.select_audio(tracks[1].id).unwrap();
    assert_eq!(m.selected().0, Some(tracks[1].id));
    m.seek(0).unwrap();
    let audio = loop {
        if let Frame::Audio(_) = m.next_frame().unwrap() {
            break m.audio().unwrap().len();
        }
    };
    assert!(audio > 0);

    // No subtitles: black. The embedded track: text at 1 s, none at 2.8 s.
    assert_eq!(text_pixels(&mut m, 1_000_000), 0);
    m.select_subtitle(Some(tracks[2].id)).unwrap();
    assert!(text_pixels(&mut m, 1_000_000) > 50, "subtitle drawn");
    assert_eq!(text_pixels(&mut m, 2_800_000), 0, "and gone after its end");
    m.select_subtitle(None).unwrap();
    assert_eq!(text_pixels(&mut m, 1_000_000), 0);

    // A file next to the video.
    let id = m
        .add_subtitle_file(srt("Movie.fr.srt").to_str().unwrap(), Some("fra"), None)
        .unwrap();
    let file = m.tracks().into_iter().find(|t| t.id == id).unwrap();
    assert!(file.external && file.language.as_deref() == Some("fra"));
    m.select_subtitle(Some(id)).unwrap();
    assert!(text_pixels(&mut m, 1_000_000) > 50, "subtitle file drawn");
}

#[test]
fn subtitle_sources_come_and_go_with_an_offset() {
    let Some(path) = clip(
        "subsrc.mkv",
        &["testsrc2=size=640x360:rate=25:duration=4"],
        &[],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    let file = srt("moved.srt");
    let url = file.to_str().unwrap();
    // The cue is at 0.5 s; moved 1 s later it shows at 1.8 s, not 1 s.
    let opts = SubtitleOptions {
        url,
        offset_us: 1_000_000,
        language: Some("fra"),
        forced: true,
        ..Default::default()
    };
    let id = m.add_subtitle(opts, None).unwrap();
    let t = m.tracks().into_iter().find(|t| t.id == id).unwrap();
    assert!(t.external && t.forced && t.language.as_deref() == Some("fra"));
    m.select_subtitle(Some(id)).unwrap();
    assert_eq!(text_pixels(&mut m, 700_000), 0, "not yet");
    assert!(text_pixels(&mut m, 1_800_000) > 50, "drawn once moved");
    // Moved 1 s earlier, the cue (0.5-2.5 s) starts before the title:
    // what is left of it shows from the start, until 1.5 s.
    let early = SubtitleOptions {
        url,
        offset_us: -1_000_000,
        ..Default::default()
    };
    let early = m.add_subtitle(early, None).unwrap();
    m.select_subtitle(Some(early)).unwrap();
    assert!(text_pixels(&mut m, 200_000) > 50, "the rest of it shown");
    assert_eq!(text_pixels(&mut m, 1_800_000), 0, "over at 1.5 s");
    m.remove_subtitle(early).unwrap();
    m.select_subtitle(Some(id)).unwrap();
    // Another one through a source (the bytes aren't read from the path).
    struct Bytes(std::io::Cursor<Vec<u8>>);
    impl Source for Bytes {
        fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
            std::io::Read::read(&mut self.0, buf).map_err(|e| e.to_string())
        }
        fn position(&self) -> u64 {
            self.0.position()
        }
        fn seek(&mut self, pos: u64) {
            self.0.set_position(pos)
        }
        fn size(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
        fn error(&self) -> Option<String> {
            None
        }
    }
    let bytes = Bytes(std::io::Cursor::new(
        b"1\n00:00:01,000 --> 00:00:02,000\nFROM A SERVER\n\n".to_vec(),
    ));
    let b = SubtitleOptions {
        url: "https://x/sub.srt",
        format: Some("srt"),
        title: Some("Remote"),
        ..Default::default()
    };
    let id2 = m.add_subtitle(b, Some(Box::new(bytes))).unwrap();
    assert_ne!(id, id2);
    // Taking the one shown away: it goes off, the other stays listed, and
    // ids aren't reused.
    m.remove_subtitle(id).unwrap();
    assert_eq!(m.selected().1, None);
    assert!(m.tracks().iter().all(|t| t.id != id));
    assert!(m
        .tracks()
        .iter()
        .any(|t| t.id == id2 && t.title.as_deref() == Some("Remote")));
    assert!(m.remove_subtitle(id).is_err() && m.select_subtitle(Some(id)).is_err());
    assert_eq!(
        m.add_subtitle(
            SubtitleOptions {
                url,
                ..Default::default()
            },
            None
        )
        .unwrap(),
        id2 + 1
    );
}

/// IVF has a time base and no frame rate: the one the caller gives is the
/// video's (an app's, `OpenStream`), and its times stay the file's.
#[test]
fn the_frame_rate_given_is_the_videos() {
    let Some(v) = clip(
        "rate.ivf",
        &["testsrc2=size=320x240:rate=25:duration=1"],
        &["-c:v", "libvpx-vp9", "-deadline", "realtime", "-f", "ivf"],
    ) else {
        return;
    };
    let o = OpenOptions {
        format: Some("ivf".into()),
        frame_rate: Some((24000, 1001)),
        audio: false,
        ..Default::default()
    };
    let mut m = Media::open_with(v.to_str().unwrap(), &o).unwrap();
    assert_eq!(m.info().fps, (24000, 1001));
    m.set_video_output(320, 240);
    let mut last = None;
    while let Ok(Frame::Video(p)) = m.next_frame() {
        last = p;
    }
    assert_eq!(last, Some(960_000));
}

#[test]
fn raw_streams_open_with_a_format_and_a_frame_rate() {
    // Video and sound as separate raw streams, no container.
    let Some(v) = clip(
        "raw.hevc",
        &["testsrc2=size=320x240:rate=25:duration=2"],
        &["-c:v", "libx265", "-f", "hevc"],
    ) else {
        return;
    };
    let Some(a) = clip("raw.ac3", &["sine=duration=2"], &["-f", "ac3"]) else {
        return;
    };
    let video = OpenOptions {
        format: Some("hevc".into()),
        frame_rate: Some((25, 1)),
        audio: false,
        ..Default::default()
    };
    let mut m = Media::open_with(v.to_str().unwrap(), &video).unwrap();
    let i = m.info();
    assert_eq!(
        (i.video, i.fps, i.audio.is_none()),
        (Some((320, 240)), (25, 1), true)
    );
    m.set_video_output(320, 240);
    let mut last = None;
    let mut n = 0;
    while let Ok(Frame::Video(p)) = m.next_frame() {
        last = p;
        n += 1;
    }
    assert_eq!(n, 50);
    assert!(
        last.is_some_and(|p| (1_900_000..=2_000_000).contains(&p)),
        "{last:?}"
    );
    // No timestamps to seek by: it starts over, and the caller drops the
    // frames before its target.
    m.seek(1_000_000).unwrap();
    assert_eq!(m.next_frame(), Ok(Frame::Video(Some(0))));
    let audio = OpenOptions {
        format: Some("ac3".into()),
        video: false,
        ..Default::default()
    };
    let m = Media::open_with(a.to_str().unwrap(), &audio).unwrap();
    let i = m.info();
    assert_eq!(
        (i.video, i.audio.map(|a| a.0)),
        (None, Some("ac3".to_string()))
    );
    assert!(Media::open_with(
        a.to_str().unwrap(),
        &OpenOptions {
            format: Some("nope".into()),
            ..Default::default()
        }
    )
    .is_err());
}

#[test]
fn seeks_in_a_file() {
    let Some(path) = clip(
        "seek.mkv",
        &["testsrc2=size=320x240:rate=25:duration=6"],
        &["-g", "25"],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    let i = m.info();
    assert!(i
        .duration_us
        .is_some_and(|d| (5_900_000..=6_100_000).contains(&d)));
    assert!(i.details.container.contains("Matroska"), "{:?}", i.details);
    assert_eq!(
        (i.details.bit_depth, i.details.pixel_format.as_str()),
        (8, "yuv420p")
    );
    assert!(i.details.decode_threads >= 1);
    m.seek(4_000_000).unwrap();
    let first = loop {
        if let Frame::Video(p) = m.next_frame().unwrap() {
            break p.unwrap();
        }
    };
    // Lands on the keyframe at or before 4 s.
    assert!((3_000_000..=4_000_000).contains(&first), "{first}");
}

/// The first video frame at or after `at` (µs), converted, and its time.
fn frame_at(m: &mut Media, at: i64, half: i64) -> (i64, Vec<u8>) {
    let (w, h) = (160usize, 120usize);
    m.set_video_output(w as u32, h as u32);
    let mut frame = vec![0u8; w * h * 4];
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(Some(p)) if p + half >= at => {
                m.video(&mut frame, w * 4).unwrap();
                return (p, frame);
            }
            Frame::End => panic!("no frame at {at}"),
            _ => {}
        }
    }
}

#[test]
fn times_start_at_the_files_start() {
    // MPEG-TS starts at 1.4 s, here 10 s later still: times handed out
    // are from the start, seeks go back to the file's own.
    let Some(path) = clip(
        "start.ts",
        &[
            "testsrc2=size=320x240:rate=25:duration=6",
            "sine=frequency=440:sample_rate=48000:duration=6",
        ],
        &[
            "-c:v",
            "mpeg2video",
            "-g",
            "25",
            "-c:a",
            "mp2",
            "-output_ts_offset",
            "10",
            "-f",
            "mpegts",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    let d = m.info().duration_us.unwrap();
    assert!((5_900_000..=6_200_000).contains(&d), "{d}");
    m.set_audio_output(48000, 2, 16).unwrap();
    let (mut video, mut audio) = (None, None);
    while video.is_none() || audio.is_none() {
        match m.next_frame().unwrap() {
            Frame::Video(p) => {
                video.get_or_insert(p.unwrap());
            }
            Frame::Audio(p) => {
                m.audio().unwrap();
                audio.get_or_insert(p.unwrap());
            }
            Frame::End => panic!("ended"),
        }
    }
    let (v, a) = (video.unwrap(), audio.unwrap());
    assert!(
        (0..=100_000).contains(&v) && (0..=100_000).contains(&a),
        "first video at {v}, audio at {a}"
    );
    // Near the end: lands on the keyframe before (one a second).
    let to = d - 500_000;
    m.seek(to).unwrap();
    let first = loop {
        match m.next_frame().unwrap() {
            Frame::Video(p) => break p.unwrap(),
            Frame::End => panic!("nothing after a seek to {to}"),
            Frame::Audio(_) => {
                m.audio().unwrap();
            }
        }
    };
    assert!(
        (to - 1_100_000..=to).contains(&first),
        "seek to {to}: {first}"
    );
    let (p, _) = frame_at(&mut m, to, 20_000);
    assert!((p - to).abs() <= 20_000, "{p}");
}

#[test]
fn skips_corrupt_packets() {
    // Ten JPEG frames and ten MP2 frames full of noise, in a file that
    // is otherwise fine: they are skipped and counted, the rest plays.
    let Some(path) = clip(
        "corrupt.mkv",
        &[
            "testsrc2=size=320x240:rate=25:duration=4",
            "sine=frequency=440:sample_rate=48000:duration=4",
        ],
        &[
            "-c:v",
            "mjpeg",
            "-c:a",
            "mp2",
            "-bsf:v",
            "noise=amount=if(between(n\\,30\\,39)\\,1\\,0)",
            "-bsf:a",
            "noise=amount=if(between(n\\,40\\,49)\\,1\\,0)",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    m.set_audio_output(48000, 2, 16).unwrap();
    let (mut videos, mut last) = (0, 0);
    loop {
        match m.next_frame() {
            Ok(Frame::Video(p)) => {
                videos += 1;
                last = p.unwrap();
            }
            Ok(Frame::Audio(_)) => {
                m.audio().unwrap();
            }
            Ok(Frame::End) => break,
            Err(e) => panic!("gave up after {videos} frames: {e}"),
        }
    }
    let errors = m.info().details.decode_errors;
    assert!(errors >= 10, "{errors} errors counted");
    assert!((80..100).contains(&videos), "{videos} frames");
    assert!(last >= 3_900_000, "to the end: {last}");
}

#[test]
fn seeks_to_a_frame_decoded_whole() {
    // H.264 with B-frames (some of them references): frames before the
    // target are decoded only partly (skip_frame), the one at it whole,
    // the same as when played through.
    let Some(path) = clip(
        "bframes.mkv",
        &["testsrc2=size=320x240:rate=25:duration=4"],
        &[
            "-c:v", "libx264", "-g", "50", "-bf", "3", "-preset", "veryfast",
        ],
    ) else {
        return;
    };
    let mut m = Media::open(path.to_str().unwrap(), false).unwrap();
    for at in [1_520_000, 1_560_000, 3_000_000] {
        m.seek(0).unwrap();
        let (p, played) = frame_at(&mut m, at, 20_000);
        m.seek(at).unwrap();
        let (q, sought) = frame_at(&mut m, at, 20_000);
        assert_eq!(p, q);
        assert!(played == sought, "frame at {at} differs after a seek");
    }
    // And every frame after it.
    m.seek(1_520_000).unwrap();
    let mut n = 0;
    while let Frame::Video(_) | Frame::Audio(_) = m.next_frame().unwrap() {
        n += 1;
    }
    assert!(n >= 60, "{n} frames after");
}

mod gpu;

/// A clip read as from a pipe: forwards only, its size unknown.
struct Pipe(std::io::Cursor<Vec<u8>>);
impl Source for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, String> {
        std::io::Read::read(&mut self.0, buf).map_err(|e| e.to_string())
    }
    fn position(&self) -> u64 {
        self.0.position()
    }
    fn seekable(&self) -> bool {
        false
    }
    fn seek(&mut self, _: u64) {
        unreachable!()
    }
    fn size(&self) -> Option<u64> {
        None
    }
    fn error(&self) -> Option<String> {
        None
    }
}

#[test]
fn hdr_on_a_pipe_keeps_the_first_keyframe() {
    let Some(path) = clip(
        "pipe.ivf",
        &["testsrc2=size=640x360:rate=60:duration=2"],
        &[
            "-c:v",
            "libaom-av1",
            "-cpu-used",
            "8",
            "-threads",
            "4",
            "-crf",
            "22",
            "-usage",
            "realtime",
            "-pix_fmt",
            "yuv420p10le",
            "-bsf:v",
            "av1_metadata=color_primaries=9:transfer_characteristics=16:matrix_coefficients=9",
            "-g",
            "120",
        ],
    ) else {
        return;
    };
    let pipe = Pipe(std::io::Cursor::new(std::fs::read(path).unwrap()));
    let mut m = Media::open_source(Box::new(pipe), false).unwrap();
    assert_eq!(m.info().transfer, Transfer::Pq);
    assert_eq!(m.next_frame().unwrap(), Frame::Video(Some(0)));
    for _ in 1..120 {
        assert!(matches!(m.next_frame().unwrap(), Frame::Video(_)));
    }
    assert!(matches!(m.next_frame().unwrap(), Frame::End));
}

#[test]
fn a_time_base_is_not_a_frame_rate() {
    // An app's stream (Cobalt's): IVF timed in microseconds, whose header
    // gives no frame rate. Taken for one, 1000000 fps made every frame late
    // one microsecond after its time.
    let Some(path) = clip(
        "microseconds.ivf",
        &["testsrc2=size=320x240:rate=60:duration=1"],
        &[
            "-c:v",
            "libvpx-vp9",
            "-cpu-used",
            "8",
            "-deadline",
            "realtime",
        ],
    ) else {
        return;
    };
    let mut b = std::fs::read(&path).unwrap();
    let u32_at = |b: &[u8], i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap());
    let (den, num) = (u32_at(&b, 16) as u64, u32_at(&b, 20) as u64);
    b[16..20].copy_from_slice(&1_000_000u32.to_le_bytes());
    b[20..32].fill(0);
    b[20] = 1;
    let mut i = 32;
    while i + 12 <= b.len() {
        let size = u32_at(&b, i) as usize;
        let pts = u64::from_le_bytes(b[i + 4..i + 12].try_into().unwrap());
        b[i + 4..i + 12].copy_from_slice(&(pts * num * 1_000_000 / den).to_le_bytes());
        i += 12 + size;
    }
    // The player opens it when only its first frame is there.
    b.truncate(32 + 12 + u32_at(&b, 32) as usize);
    let pipe = Pipe(std::io::Cursor::new(b));
    let m = Media::open_source(Box::new(pipe), false).unwrap();
    let (n, d) = m.info().fps;
    assert_eq!((n, d), (0, 1), "one frame says no rate");
}
