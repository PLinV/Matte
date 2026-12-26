use super::clip;
use crate::*;

/// A frame of a real file with a subtitle track, as an image to look at:
/// `TAV_CLIP=file TAV_SUB=<track id> TAV_AT=<seconds> TAV_OUT=x.ppm
/// cargo test -p matte-av -- --ignored subtitle_frame`.
#[test]
#[ignore]
fn subtitle_frame() {
    let env = |k: &str| std::env::var(k).unwrap();
    let mut m = Media::open(&env("TAV_CLIP"), true).unwrap();
    m.set_subtitle_font(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../assets/fonts/Inter-Variable.ttf"
    ));
    println!("{:#?}", m.tracks());
    m.select_subtitle(Some(env("TAV_SUB").parse().unwrap()))
        .unwrap();
    let at = (env("TAV_AT").parse::<f64>().unwrap() * 1e6) as i64;
    let (w, h) = (1920usize, 1080usize);
    m.set_video_output(w as u32, h as u32);
    // Back a little: the subtitle's packet comes before its frame.
    m.seek(at - 5_000_000).unwrap();
    let mut frame = vec![0u8; w * h * 4];
    loop {
        match m.next_frame().unwrap() {
            Frame::Video(Some(p)) if p >= at => break,
            Frame::End => panic!("ended"),
            _ => {}
        }
    }
    m.video(&mut frame, w * 4).unwrap();
    let mut ppm = format!("P6 {w} {h} 255\n").into_bytes();
    for p in frame.chunks(4) {
        ppm.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    std::fs::write(env("TAV_OUT"), ppm).unwrap();
}

/// Decodes with VA-API on this machine's GPU and prints the details:
/// `TAV_CLIP=file cargo test -p matte-av -- --ignored --nocapture`.
#[test]
#[ignore]
fn gpu_details() {
    let path = std::env::var("TAV_CLIP").unwrap();
    let mut m = Media::open(&path, true).unwrap();
    let (w, h) = (1920, 1080);
    m.set_video_output(w as u32, h as u32);
    let mut frame = vec![0u8; w * h * 4];
    let (mut videos, mut convert) = (0, std::time::Duration::ZERO);
    while videos < 60 {
        if let Frame::Video(_) = m.next_frame().unwrap() {
            let t = std::time::Instant::now();
            m.video(&mut frame, w * 4).unwrap();
            convert += t.elapsed();
            videos += 1;
        }
    }
    println!("{:#?}", m.info());
    println!(
        "to {w}x{h} BGRX: {:.1} ms a frame",
        convert.as_secs_f64() * 1000.0 / videos as f64
    );
}

/// HDR decoded in software for an SDR screen: tone-mapped by the CPU,
/// unless the shell tone-maps it on its GPU (decision 0044); then left
/// in Y'CbCr (XV30) with black bars, and what the shell needs said.
/// SDR, and HDR in the TV's own signal, are converted as before.
#[test]
fn software_hdr_is_left_in_ycbcr_for_the_shell() {
    let Some(path) = clip(
        "sw-hdr10.mkv",
        &["testsrc2=size=1280x536:rate=24:duration=1"],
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
    m.set_video_output(1280, 720);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    let mut px = vec![0u8; 1280 * 720 * 4];
    let at = |px: &[u8], x: usize, y: usize| {
        u32::from_le_bytes(px[(y * 1280 + x) * 4..][..4].try_into().unwrap())
    };
    // Not for the shell: BGRX, tone-mapped (the bars black: 0).
    assert_eq!(
        m.video_for_shell(&mut px, 1280 * 4).unwrap(),
        ((0, 92, 1280, 536), None)
    );
    assert_eq!(at(&px, 0, 0), 0);
    assert!(!m.info().details.tone_map.contains("shell"));
    m.set_shell_tone_map(true);
    m.set_tone_mapping(ToneMapping::Filmic);
    let p = m
        .video_for_shell(&mut px, 1280 * 4)
        .unwrap()
        .1
        .expect("left for the shell");
    assert_eq!(p.dst, (0, 92, 1280, 536));
    assert_eq!((p.encoding, p.full_range), (YcbcrEncoding::Bt2020, false));
    assert_eq!((p.hdr.0, p.hdr.1), (Transfer::Pq, ToneMapping::Filmic));
    assert!(p.hdr.2 >= 203);
    let ycbcr = |v: u32| (v >> 10 & 1023, v & 1023, v >> 20 & 1023);
    assert_eq!(ycbcr(at(&px, 0, 0)), (64, 512, 512), "black bars");
    assert_eq!(ycbcr(at(&px, 640, 719)), (64, 512, 512), "black bars");
    let (y, _, _) = ycbcr(at(&px, 640, 92 + 268));
    assert!((64..=940).contains(&y), "a picture in limited range: {y}");
    assert!(m.info().details.tone_map.ends_with("by the shell's GPU"));
    assert_eq!(
        m.plane_blocker().as_deref(),
        Some("decoded in software"),
        "not a GPU surface: pixels"
    );
    // The TV in HDR10: as it is, 10-bit RGB, nobody tone-maps.
    m.set_hdr_output(Transfer::Pq);
    assert_eq!(
        m.video_for_shell(&mut px, 1280 * 4).unwrap(),
        ((0, 92, 1280, 536), None)
    );
    assert_eq!(m.info().details.tone_map, "");
}

/// Opening a render node alone does not make a software decoder use it.
#[test]
#[ignore = "requires a render node and changes the process-wide device"]
fn software_only_decoders_are_reported_before_the_first_frame() {
    let Some(path) = clip(
        "software.mkv",
        &["testsrc2=size=128x72:duration=0.2"],
        &["-c:v", "ffv1"],
    ) else {
        return;
    };
    let previous = hw_device();
    set_hw_device(Some("/dev/dri/renderD128"));
    let opened = Media::open(path.to_str().unwrap(), true);
    set_hw_device(previous.as_deref());
    let mut m = opened.unwrap();
    assert!(!m.info().hw);
    assert!(matches!(m.next_frame().unwrap(), Frame::Video(_)));
    assert!(!m.info().hw);
}

/// A GPU-decoded frame goes to a display plane as the decoder's own
/// surface: exported once (same surface, same entry), letterboxed, its
/// matrix and range from the stream. Needs a VA-API GPU: skipped
/// without one (the frame is then decoded in software).
#[test]
fn gpu_frames_are_exported_for_display_planes() {
    // 4K HEVC Main 10, BT.2020 PQ, like a UHD disc; 2.39:1 inside 16:9.
    let Some(path) = clip(
        "uhd.mkv",
        &["testsrc2=size=3840x1608:rate=24:duration=1"],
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
    let mut m = Media::open(path.to_str().unwrap(), true).unwrap();
    m.set_video_output(1920, 1080);
    // The first frames are converted while the TV is still in SDR:
    // tone-mapped, and the information panel says so.
    let mut frame = vec![0u8; 1920 * 1080 * 4];
    loop {
        if let Frame::Video(_) = m.next_frame().unwrap() {
            m.video(&mut frame, 1920 * 4).unwrap();
            break;
        }
    }
    assert!(!m.info().details.tone_map.is_empty(), "tone-mapped for SDR");
    m.set_hdr_output(Transfer::Pq);
    let mut first = None;
    for _ in 0..200 {
        if let Frame::Video(_) = m.next_frame().unwrap() {
            let pf = match m.video_plane(0).unwrap() {
                Ok(pf) => pf,
                Err(why) => {
                    eprintln!("not on a plane ({why}): skipped");
                    return;
                }
            };
            first = Some(pf);
            break;
        }
    }
    let pf = first.expect("a video frame");
    assert_eq!(
        m.info().details.tone_map,
        "",
        "on the plane as it is: not tone-mapped any more"
    );
    assert_eq!(pf.src, [0, 0, 3840, 1608]);
    assert_eq!(pf.dst, (0, 138, 1920, 804), "2.39:1 letterboxed in 1080p");
    assert_eq!((pf.encoding, pf.full_range), (YcbcrEncoding::Bt2020, false));
    let (surfaces, gen) = m.plane_surfaces();
    let s = surfaces[pf.surface];
    assert_eq!(
        s.fourcc,
        u32::from_le_bytes(*b"P010"),
        "10-bit stays 10-bit"
    );
    assert!(
        s.size.0 >= 3840 && s.size.1 >= 1608 && s.planes == 2,
        "{s:?}"
    );
    assert!(
        unsafe { libc::fcntl(s.fds[0], libc::F_GETFD) } >= 0,
        "the DMA-BUF fd is open"
    );
    println!("surface {s:?}, modifier {:#x}", s.modifier);
    // An SDR screen: HDR is tone-mapped by the GPU into a surface of its
    // own (NV12, BT.709), where the driver can (Intel's iHD); else the
    // CPU does it.
    m.set_hdr_output(Transfer::Sdr);
    m.set_tone_mapping(ToneMapping::Filmic);
    assert!(
        m.plane_blocker().is_some_and(|why| why.contains("Filmic")),
        "only Natural on the GPU"
    );
    m.set_tone_mapping(ToneMapping::Natural);
    match m.video_plane(1).unwrap() {
        Ok(pf) => {
            assert_eq!(pf.src, [0, 0, 3840, 1608]);
            assert_eq!(pf.dst, (0, 138, 1920, 804));
            assert_eq!((pf.encoding, pf.full_range), (YcbcrEncoding::Bt709, false));
            let (surfaces, gen_sdr) = m.plane_surfaces();
            assert_ne!(gen, gen_sdr, "a pool of its own");
            assert_eq!(surfaces[pf.surface].fourcc, u32::from_le_bytes(*b"NV12"));
            let tm = m.info().details.tone_map;
            assert!(
                tm.starts_with("Natural") && tm.ends_with("on the GPU"),
                "{tm}"
            );
        }
        Err(why) => eprintln!("HDR for SDR not on a plane ({why})"),
    }
    // A shell that tone-maps on its own GPU (decision 0044): the curve
    // the GPU's video processing doesn't have, HDR handed over as it
    // is, with what the shell needs to tone-map it.
    m.set_shell_tone_map(true);
    m.set_tone_mapping(ToneMapping::Filmic);
    assert_eq!(m.plane_blocker(), None, "the shell tone-maps Filmic");
    let pf = m.video_plane(2).unwrap().expect("HDR for the shell");
    assert_eq!(pf.encoding, YcbcrEncoding::Bt2020);
    let (t, curve, peak) = pf.hdr.expect("HDR to tone-map");
    assert_eq!((t, curve), (Transfer::Pq, ToneMapping::Filmic));
    assert!(peak >= 203, "{peak}");
    assert_eq!(
        m.plane_surfaces().0[pf.surface].fourcc,
        u32::from_le_bytes(*b"P010")
    );
    assert!(m.info().details.tone_map.ends_with("by the shell's GPU"));
    m.set_shell_tone_map(false);
    m.set_tone_mapping(ToneMapping::Natural);
    m.set_hdr_output(Transfer::Pq);
    // More frames: surfaces come from a fixed pool, each exported once.
    let mut seen = std::collections::BTreeSet::new();
    let mut gen = None;
    for i in 0..20 {
        if let Frame::Video(_) = m.next_frame().unwrap() {
            let pf = m.video_plane(i % 4).unwrap().unwrap();
            seen.insert(pf.surface);
            gen.get_or_insert(m.plane_surfaces().1);
        }
    }
    let (surfaces, gen2) = m.plane_surfaces();
    assert_eq!(gen, Some(gen2));
    assert!(seen.iter().all(|&i| i < surfaces.len()) && surfaces.len() <= 64);
    m.plane_release();
}

/// AV1 goes to the GPU first, and to dav1d if the GPU turns it down
/// (4:4:4, which none here takes, or any AV1 on an older one): every
/// frame comes out either way, also after a seek.
#[test]
fn av1_plays_on_the_gpu_or_the_cpu() {
    for (name, format, profile) in [
        ("av1-420.mkv", "yuv420p10le", "main"),
        ("av1-444.mkv", "yuv444p", "high"),
    ] {
        let Some(path) = clip(
            name,
            &["testsrc2=size=640x360:rate=30:duration=2"],
            &[
                "-c:v",
                "libaom-av1",
                "-usage",
                "realtime",
                "-cpu-used",
                "8",
                "-g",
                "30",
                "-pix_fmt",
                format,
            ],
        ) else {
            return;
        };
        let mut m = Media::open(path.to_str().unwrap(), true).unwrap();
        m.set_video_output(640, 360);
        let mut px = vec![0u8; 640 * 360 * 4];
        let mut frames = |m: &mut Media| {
            let mut n = 0;
            while let Frame::Video(_) = m.next_frame().unwrap() {
                m.video(&mut px, 640 * 4).unwrap();
                n += 1;
            }
            n
        };
        assert_eq!(frames(&mut m), 60, "{name}");
        m.seek(0).unwrap();
        assert_eq!(frames(&mut m), 60, "{name} again");
        let i = m.info();
        assert_eq!(i.details.decode_errors, 0, "{name}");
        // What decoded it is what the machine's GPU says it takes.
        let takes = matches!(decoders::gpu(hw_device().as_deref()),
            decoders::Gpu::VaApi(p) if p.iter().any(|p| p.codec == "av1" && p.profile == profile));
        assert_eq!(i.hw, takes, "{name}: {:?}", i.details);
        if takes {
            // Its surfaces go to a display plane, as the other codecs'.
            m.seek(0).unwrap();
            assert!(matches!(m.next_frame().unwrap(), Frame::Video(_)));
            if let Err(why) = m.video_plane(0).unwrap() {
                eprintln!("{name}: not on a plane ({why})");
            }
            m.plane_release();
        }
    }
}

/// Software-decoded YUV frames can use a display plane when the shell reports
/// its KMS card and a matching YUV fourcc (`YU12`/`NV12` for 8-bit,
/// `S010`/`P010` for 10-bit). Missing formats or card open failures fall back
/// cleanly to CPU pixels.
#[test]
fn software_planes_check_formats_and_fall_back_on_error() {
    let Some(sdr) = clip(
        "sw-plane-sdr.mkv",
        &["testsrc2=size=640x360:rate=30:duration=0.2"],
        &["-pix_fmt", "yuv420p", "-c:v", "libvpx-vp9", "-deadline", "realtime"],
    ) else {
        return;
    };
    let sdr = sdr.to_str().unwrap();
    let yu12 = u32::from_le_bytes(*b"YU12");
    let s010 = u32::from_le_bytes(*b"S010");
    let xr24 = u32::from_le_bytes(*b"XR24");

    // No plane device configured -> blocked as decoded in software.
    let mut m = Media::open_with(
        sdr,
        &OpenOptions {
            plane_device: Some((String::new(), vec![])),
            ..Default::default()
        },
    )
    .unwrap();
    m.set_video_output(640, 360);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    assert_eq!(m.plane_blocker().as_deref(), Some("decoded in software"));
    assert!(!m.plane_needs_drain());

    // Plane only accepts RGB -> blocked.
    let mut m = Media::open_with(
        sdr,
        &OpenOptions {
            plane_device: Some(("/dev/dri/nonexistent-card".into(), vec![xr24])),
            ..Default::default()
        },
    )
    .unwrap();
    m.set_video_output(640, 360);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    assert_eq!(m.plane_blocker().as_deref(), Some("decoded in software"));

    // Plane accepts YU12 -> unblocked until exporting fails to open the card,
    // after which the failure reason is remembered for fallback to pixels.
    let mut m = Media::open_with(
        sdr,
        &OpenOptions {
            plane_device: Some(("/dev/dri/nonexistent-card".into(), vec![yu12])),
            ..Default::default()
        },
    )
    .unwrap();
    m.set_video_output(640, 360);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    assert_eq!(m.plane_blocker(), None);
    let err = m.video_plane(0).unwrap().unwrap_err();
    assert!(err.contains("can't open"), "{err}");
    assert_eq!(m.plane_blocker().as_deref(), Some(err.as_str()));

    // 10-bit PQ clip: needs S010 or P010 on the plane (YU12 alone isn't enough).
    let Some(hdr) = clip(
        "sw-plane-hdr.mkv",
        &["testsrc2=size=640x360:rate=24:duration=0.2"],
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
    let hdr = hdr.to_str().unwrap();
    let mut m = Media::open_with(
        hdr,
        &OpenOptions {
            plane_device: Some(("/dev/dri/nonexistent-card".into(), vec![yu12])),
            ..Default::default()
        },
    )
    .unwrap();
    m.set_video_output(640, 360);
    m.set_hdr_output(Transfer::Pq);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    assert_eq!(m.plane_blocker().as_deref(), Some("decoded in software"));

    let mut m = Media::open_with(
        hdr,
        &OpenOptions {
            plane_device: Some(("/dev/dri/nonexistent-card".into(), vec![yu12, s010])),
            ..Default::default()
        },
    )
    .unwrap();
    m.set_video_output(640, 360);
    m.set_hdr_output(Transfer::Pq);
    while !matches!(m.next_frame().unwrap(), Frame::Video(_)) {}
    assert_eq!(m.plane_blocker(), None);
}
