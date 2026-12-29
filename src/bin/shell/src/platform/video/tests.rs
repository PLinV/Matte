use super::*;

#[test]
fn app_bounds_preserve_letterboxing() {
    assert_eq!(
        placed(
            Some([5000, 0, 5000, 5000]),
            (0, 120, 3840, 1920),
            (3840, 2160)
        ),
        (1920, 60, 1920, 960)
    );
    assert_eq!(
        placed(None, (10, 20, 800, 400), (1920, 1080)),
        (10, 20, 800, 400)
    );
}

/// In an app's bounds the video keeps the shape the player gave it on the
/// whole screen: as large as fits, centred.
#[test]
fn the_picture_keeps_its_shape_in_the_apps_bounds() {
    const HD: (u32, u32) = (1920, 1080);
    let full = [0, 0, 10000, 10000];
    // A portrait video (9:16, 608x1080 on the screen) in a portrait frame
    // (a YouTube Short): all of the frame, not a third of its width.
    let portrait = (656, 0, 608, 1080);
    let short = [3417, 0, 3167, 10000];
    assert_eq!(placed(Some(short), portrait, HD), (656, 0, 608, 1080));
    // The same in a landscape frame half the screen's size, then in one
    // of the whole screen: where the player had it.
    let half = [2500, 2500, 5000, 5000];
    assert_eq!(placed(Some(half), portrait, HD), (808, 270, 304, 540));
    assert_eq!(placed(Some(full), portrait, HD), portrait);
    // 16:9 in the same frames, and in one of its shape: all of it.
    let wide = (0, 0, 1920, 1080);
    assert_eq!(placed(Some(half), wide, HD), (480, 270, 960, 540));
    assert_eq!(placed(Some(short), wide, HD), (656, 369, 608, 342));
    // A square, and a wide film with bars above and under it.
    let square = (420, 0, 1080, 1080);
    assert_eq!(placed(Some(short), square, HD), (656, 236, 608, 608));
    assert_eq!(placed(Some(half), square, HD), (690, 270, 540, 540));
    let film = (0, 138, 1920, 804);
    assert_eq!(placed(Some(half), film, HD), (480, 339, 960, 402));
    // On a 4K screen the same frame is the same place.
    assert_eq!(
        placed(Some(half), (1312, 0, 1216, 2160), (3840, 2160)),
        (1616, 540, 608, 1080)
    );
    // Nothing strange from a sliver or an empty picture.
    let (_, _, w, h) = placed(Some([9999, 0, 1, 10000]), wide, HD);
    assert!(w >= 1 && h >= 1);
    placed(Some(half), (0, 0, 0, 0), HD);
}

/// The CPU's (and the GPU's) pixels come with the bars the player drew
/// around the picture: in an app's bounds only the picture is shown.
#[test]
fn pixels_in_the_apps_bounds_leave_the_players_bars() {
    // A 2x4 picture in the middle of an 8x4 screen: 1 and 2 across.
    let ring = Ring::create(8, 4, 2).unwrap();
    let path = ring.path().to_path_buf();
    let i = ring.acquire().unwrap();
    for row in ring.frame_mut(i).chunks_mut(32) {
        for (x, p) in row.chunks_mut(4).enumerate() {
            let v = [0u32, 0, 0, 1, 2, 0, 0, 0][x];
            p.copy_from_slice(&v.to_le_bytes());
        }
    }
    ring.publish_picture(i, (3, 0, 2, 4), 0, 0);
    let mut v = VideoLayer::open(&path, (8, 4), None, &mut None).unwrap();
    assert!(v.tick(Duration::ZERO, Duration::ZERO));
    let mut dst = vec![9u32; 8 * 4];
    let row = |dst: &[u32], y: usize| dst[y * 8..(y + 1) * 8].to_vec();
    v.compose(&mut dst, 8);
    assert_eq!(row(&dst, 0), [0, 0, 0, 1, 2, 0, 0, 0], "no bounds");
    // A frame of the picture's shape, at the left: filled.
    v.set_bounds([0, 0, 2500, 10000]);
    v.compose(&mut dst, 8);
    for y in 0..4 {
        assert_eq!(row(&dst, y), [1, 2, 0, 0, 0, 0, 0, 0], "row {y}");
    }
    let (src, at) = v.pixels_placed(i, (8, 4));
    assert_eq!((src, at), ([3, 0, 2, 4], (0, 0, 2, 4)));
    // The right half of the screen: in its middle.
    v.set_bounds([5000, 0, 5000, 10000]);
    v.compose(&mut dst, 8);
    assert_eq!(row(&dst, 3), [0, 0, 0, 0, 0, 1, 2, 0]);
    // The whole screen: the buffer as it is.
    v.set_bounds([0, 0, 10000, 10000]);
    let (src, at) = v.pixels_placed(i, (8, 4));
    assert_eq!((src, at), ([0, 0, 8, 4], (0, 0, 8, 4)));
}

#[test]
fn ui_blends_over_the_picture_only_where_it_paints() {
    let ring = Ring::create(4, 2, 2).unwrap();
    let path = ring.path().to_path_buf();
    let i = ring.acquire().unwrap();
    ring.frame_mut(i)
        .chunks_mut(4)
        .for_each(|p| p.copy_from_slice(&[0x40, 0x80, 0xC0, 0])); // B G R X
    ring.publish(i, 0, 0);
    let mut v = VideoLayer::open(&path, (4, 2), None, &mut None).unwrap();
    assert!(v.tick(Duration::ZERO, Duration::ZERO));
    // Row 1, pixel 0: half-transparent white (premultiplied 128).
    v.overlay[4] = PremultipliedRgbaColor {
        red: 128,
        green: 128,
        blue: 128,
        alpha: 128,
    };
    v.ui_rendered(&[(0, 0, 4, 2)]);
    // A wider scanout buffer (pitch > width), like real ones.
    let mut dst = vec![0xDEAD_BEEFu32; 6 * 2];
    v.compose(&mut dst, 6);
    assert_eq!(dst[0], 0xC08040, "untouched picture");
    assert_eq!(
        dst[6],
        (128 + (0xC0 * 127 + 127) / 255) << 16
            | (128 + (0x80 * 127 + 127) / 255) << 8
            | (128 + (0x40 * 127 + 127) / 255)
    );
    assert_eq!(dst[7], 0xC08040);
    assert_eq!(dst[4], 0xDEAD_BEEF, "padding past the width is left alone");
}

#[test]
fn ui_plane_pixels_are_premultiplied_argb() {
    let half_white = PremultipliedRgbaColor {
        red: 128,
        green: 128,
        blue: 128,
        alpha: 128,
    };
    assert_eq!(argb(&half_white), 0x8080_8080);
    assert_eq!(argb(&CLEAR), 0);
    // In PQ, SDR white is 203 nits: about 58% of the signal, premultiplied.
    let conv = SdrInHdr::new(Eotf::Pq);
    let mut cache = ColourCache::new();
    let white = PremultipliedRgbaColor {
        red: 255,
        green: 255,
        blue: 255,
        alpha: 255,
    };
    let w10 = cache.premultiplied10(&conv, &white);
    assert_eq!(
        w10,
        matte_display::hdr::pack10(
            conv.components(255, 255, 255)[0],
            conv.components(255, 255, 255)[1],
            conv.components(255, 255, 255)[2]
        )
    );
    let w = argb_from10(w10, 255);
    assert_eq!(w >> 24, 255);
    let r = (w >> 16) & 0xff;
    assert!((145..=150).contains(&r), "{r}");
    // Half white: half the signal's white, premultiplied; the cache
    // gives the same as converting again.
    let h10 = cache.premultiplied10(&conv, &half_white);
    assert_eq!(h10, cache.premultiplied10(&conv, &half_white));
    assert_eq!(argb_from10(h10, 128) >> 24, 128);
    assert!(((h10 >> 20) as i32 - (w10 >> 20) as i32 / 2).abs() <= 2);
}

/// `cargo test --release -p matte-shell -- --ignored compose_4k_hdr --nocapture`
#[test]
#[ignore]
fn compose_4k_hdr_with_a_panel() {
    let (w, h) = (3840u32, 2160u32);
    let ring = Ring::create(w, h, 2).unwrap();
    let path = ring.path().to_path_buf();
    let i = ring.acquire().unwrap();
    ring.frame_mut(i).fill(0x40);
    ring.publish(i, 0, 0);
    let mut v = VideoLayer::open(&path, (w, h), Some(Eotf::Pq), &mut None).unwrap();
    v.tick(Duration::ZERO, Duration::ZERO);
    // A panel over the right third: varied colours, partly transparent.
    for y in 0..h as usize {
        for x in (w as usize * 2 / 3)..w as usize {
            let a = if x % 7 == 0 { 200 } else { 255 };
            let c = ((x * 3 + y) % 256) as u8;
            v.overlay[y * w as usize + x] = PremultipliedRgbaColor {
                red: (c as u32 * a / 255) as u8,
                green: (c as u32 * a / 255) as u8,
                blue: 40,
                alpha: a as u8,
            };
        }
    }
    let t = Instant::now();
    v.ui_rendered(&[(0, 0, w, h)]);
    let convert = t.elapsed();
    let mut dst = vec![0u32; (w * h) as usize];
    let t = Instant::now();
    for _ in 0..10 {
        v.compose(&mut dst, w as usize);
    }
    let per_frame = t.elapsed() / 10;
    // The way it was: every UI pixel converted on every frame.
    let conv = SdrInHdr::new(Eotf::Pq);
    let t = Instant::now();
    let mut acc = 0u32;
    for p in &v.overlay {
        acc ^= conv.blend((p.red, p.green, p.blue, p.alpha), 0x1004_0100);
    }
    let old = t.elapsed();
    println!("UI converted once: {convert:?}; compose per frame: {per_frame:?}; old per-frame blend alone: {old:?} ({acc})");
}

#[test]
fn hdr_ui_blends_as_converted_once() {
    // HDR: the UI's colour, converted when it was drawn, over the frame.
    let ring = Ring::create(2, 1, 2).unwrap();
    let path = ring.path().to_path_buf();
    let i = ring.acquire().unwrap();
    ring.frame_mut(i).fill(0);
    ring.publish(i, 0, 0);
    let mut v = VideoLayer::open(&path, (2, 1), Some(Eotf::Pq), &mut None).unwrap();
    assert!(v.tick(Duration::ZERO, Duration::ZERO));
    v.overlay[0] = PremultipliedRgbaColor {
        red: 255,
        green: 255,
        blue: 255,
        alpha: 255,
    };
    v.overlay[1] = PremultipliedRgbaColor {
        red: 128,
        green: 128,
        blue: 128,
        alpha: 128,
    };
    v.ui_rendered(&[(0, 0, 2, 1)]);
    let mut dst = vec![0u32; 2];
    v.compose(&mut dst, 2);
    let conv = SdrInHdr::new(Eotf::Pq);
    assert_eq!(dst[0], conv.blend((255, 255, 255, 255), 0));
    // Over black, a premultiplied half white is the converted colour
    // scaled by its alpha (the old per-frame blend rounds the same way).
    let old = conv.blend((128, 128, 128, 128), 0);
    assert!(
        ((dst[1] >> 20) as i32 - (old >> 20) as i32).abs() <= 1,
        "{:x} vs {:x}",
        dst[1],
        old
    );
}

#[test]
fn the_ui_goes_over_the_subtitles() {
    let opaque_red = 0xFFFF_0000;
    assert_eq!(over(opaque_red, 0xFF00_FF00), opaque_red);
    assert_eq!(
        over(0, 0x8040_4040),
        0x8040_4040,
        "clear UI shows the subtitle"
    );
    // Half-transparent white over opaque black text outline.
    assert_eq!(over(0x8080_8080, 0xFF00_0000), 0xFF80_8080);
}

#[test]
fn a_plane_ring_composes_black_under_the_ui() {
    let ring = Ring::create_planes(4, 2, 2).unwrap();
    let path = ring.path().to_path_buf();
    let i = ring.acquire().unwrap();
    ring.publish_plane(
        i,
        &matte_media::video::PlaneFrame {
            surface: 0,
            src: [0, 0, 4, 2],
            dst: (0, 0, 4, 2),
            encoding: Encoding::Bt709,
            full_range: false,
            subtitles: None,
            hdr: None,
        },
        0,
        0,
    );
    let mut v = VideoLayer::open(&path, (4, 2), None, &mut None).unwrap();
    assert!(v.planes() && !v.on_plane());
    assert!(v.tick(Duration::ZERO, Duration::ZERO));
    let mut dst = vec![0xDEAD_BEEFu32; 4 * 2];
    v.compose(&mut dst, 4);
    assert!(dst.iter().all(|&p| p == 0));
}

#[test]
fn tick_picks_frames_within_half_refresh_past_vblank_without_inflating_lateness() {
    let ring = Ring::create(4, 2, 4).unwrap();
    let path = ring.path().to_path_buf();
    let base = matte_media::video::mono_ns();
    ring.set_clock(matte_media::video::ClockPoint {
        media_ns: 0,
        mono_ns: base,
        rate: 1,
    });
    // Frame due 20 ms from now: with vblank at 16.67 ms and half = 8.33 ms,
    // pick_at is 25 ms so the frame is picked for this refresh (nearest
    // vblank) rather than pushed to the next refresh and dropped, while its
    // lateness against the vblank itself stays 0.
    let i = ring.acquire().unwrap();
    ring.publish(i, 20_000_000, 0);
    let mut v = VideoLayer::open(&path, (4, 2), None, &mut None).unwrap();
    let vblank = Duration::from_micros(16_667);
    let half = Duration::from_micros(8_333);
    assert!(v.has_due(vblank + half));
    assert!(v.tick(vblank, half));
    let t = v.totals;
    assert_eq!((t.shown, t.dropped, t.late_us_sum), (1, 0, 0));
}

/// Subtitles over video on its plane, drawn by the GPU: after a moment
/// without any, the next ones come in the same buffer and often on the same
/// rows, and must not show the ones before. Skipped without a render node
/// with OpenGL ES 3.
#[test]
fn the_gpu_draws_the_next_subtitles_not_the_ones_before() {
    use matte_media::video::PlaneFrame;
    use std::os::fd::AsFd;
    const W: u32 = 64;
    const H: u32 = 32;
    const RED: [u8; 4] = [0, 0, 255, 255]; // B G R A
    const BLUE: [u8; 4] = [255, 0, 0, 255];
    let Ok(node) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/dri/renderD128")
    else {
        return eprintln!("skipped: no render node");
    };
    let mut g = match matte_gl::Gles::new(node.as_fd(), matte_gl::ARGB8888, true) {
        Ok(g) => g,
        Err(e) => return eprintln!("skipped: {e}"),
    };
    g.create_surface((W, H), &[], false).unwrap();
    let mut c = match matte_gl::compose::Compositor::new(&g) {
        Ok(c) => c,
        Err(e) => return eprintln!("skipped: {e}"),
    };

    let ring = Ring::create_planes(W, H, 3).unwrap();
    let mut v = VideoLayer::open(ring.path(), (W, H), None, &mut None).unwrap();
    let rows = (20, 24);
    let drawn = |colour: [u8; 4]| {
        let buffer = ring.free_subtitle_buffer(None).unwrap();
        ring.subtitle_buffer_mut(buffer as usize)
            .chunks_mut(4)
            .skip((rows.0 * W) as usize)
            .take(((rows.1 - rows.0) * W) as usize)
            .for_each(|p| p.copy_from_slice(&colour));
        ring.subtitles_drawn(buffer, rows)
    };
    // A frame with `subtitles` shown, and the colour (R G B) then on their
    // rows if the shell found that they changed.
    let mut ms = 0;
    let mut show = |subtitles: Option<SubtitleLayer>| {
        ms += 40;
        let i = ring.acquire().unwrap();
        let f = PlaneFrame {
            surface: 0,
            src: [0, 0, W, H],
            dst: (0, 0, W, H),
            encoding: Encoding::Bt709,
            full_range: false,
            subtitles,
            hdr: None,
        };
        ring.publish_plane(i, &f, ms * 1_000_000, 0);
        ring.set_clock(matte_media::video::ClockPoint {
            media_ns: ms * 1_000_000,
            mono_ns: 0,
            rate: 0,
        });
        assert!(v.tick(Duration::ZERO, Duration::ZERO));
        v.ring.release_shown_except(v.shown.unwrap());
        if !v.plane_subtitles_changed() {
            return None;
        }
        v.gl_draw_subtitles(&mut c, (W, H)).unwrap();
        let mut px = vec![0u8; (W * H * 4) as usize];
        g.read_pixels((W, H), &mut px).unwrap();
        let at = ((H - 1 - rows.0) * W * 4) as usize;
        Some([px[at], px[at + 1], px[at + 2]])
    };

    let first = drawn(RED);
    assert_eq!(show(Some(first)), Some([255, 0, 0]));
    assert_eq!(show(Some(first)), None, "the same: not drawn again");
    show(None).expect("they go");
    let next = drawn(BLUE);
    assert_eq!((next.buffer, next.rows), (first.buffer, first.rows));
    assert_eq!(show(Some(next)), Some([0, 0, 255]), "the next ones");
}
