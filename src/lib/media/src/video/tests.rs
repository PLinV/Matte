use super::*;

fn ring() -> (Ring, Ring) {
    let w = Ring::create(8, 4, 4).unwrap();
    let r = Ring::open(w.path()).unwrap();
    (w, r)
}

fn put(w: &Ring, pts_ms: i64, gen: u64) -> usize {
    let i = w.acquire().unwrap();
    w.frame_mut(i)[0] = pts_ms as u8;
    w.publish(i, pts_ms * 1_000_000, gen);
    i
}

#[test]
fn shows_the_frame_that_is_due_and_drops_late_ones() {
    let (w, r) = ring();
    assert_eq!(r.size(), (8, 4));
    for ms in [0, 40, 80, 120] {
        put(&w, ms, 0);
    }
    assert!(w.acquire().is_none(), "all four slots taken");
    assert_eq!(r.pick(-1, false), Pick::Keep, "nothing due yet");
    let Pick::Show { slot, dropped: 0 } = r.pick(10_000_000, false) else {
        panic!()
    };
    assert_eq!(r.frame(slot)[0], 0);
    // The shell fell behind: at 100 ms, the 80 ms frame shows and 40 is dropped.
    let Pick::Show { slot, dropped } = r.pick(100_000_000, false) else {
        panic!()
    };
    assert_eq!((r.frame(slot)[0], dropped), (80, 1));
    // Shown and dropped slots are free again for the player.
    assert_eq!(w.queued(), 1);
    assert!(w.acquire().is_some() && w.acquire().is_some());
}

#[test]
fn pixel_frames_may_be_ycbcr_with_subtitles_as_a_layer() {
    let (w, r) = ring();
    // Subtitle buffers come after the frames: neither overwrites the other.
    let b = w.free_subtitle_buffer(None).unwrap();
    w.subtitle_buffer_mut(b as usize).fill(0xab);
    let i = w.acquire().unwrap();
    w.frame_mut(i).fill(0x11);
    let f = YuvPixels {
        dst: (0, 1, 8, 2),
        encoding: Encoding::Bt2020,
        full_range: false,
        subtitles: Some(w.subtitles_drawn(b, (1, 3))),
        hdr: (1, 2, 1000),
    };
    w.publish_yuv(i, &f, 0, 0);
    assert_eq!(w.free_subtitle_buffer(None).map(|n| n != b), Some(true), "named");
    let Pick::Show { slot, .. } = r.pick(0, false) else {
        panic!()
    };
    assert_eq!(r.yuv_pixels(slot), Some(f));
    assert!(r.frame(slot).iter().all(|&v| v == 0x11));
    assert!(r.subtitle_buffer(b as usize).iter().all(|&v| v == 0xab));
    // The slot used again for BGRX: nothing of the Y'CbCr frame stays.
    let j = put(&w, 40, 0);
    let Pick::Show { slot, .. } = r.pick(40_000_000, false) else {
        panic!()
    };
    assert_eq!((slot, r.yuv_pixels(slot)), (j, None));
    let (vw, vh) = r.size();
    assert_eq!(r.picture(slot), (0, 0, vw, vh), "all of it");
    // Or with the bars the player drew around the picture.
    let j = w.acquire().unwrap();
    w.publish_picture(j, (2, 0, 4, 4), 80_000_000, 0);
    let Pick::Show { slot, .. } = r.pick(80_000_000, false) else {
        panic!()
    };
    assert_eq!((slot, r.picture(slot)), (j, (2, 0, 4, 4)));
}

#[test]
fn a_seek_discards_old_frames_and_paused_shows_the_first_new_one() {
    let (w, r) = ring();
    put(&w, 0, 0);
    assert!(matches!(r.pick(0, false), Pick::Show { .. }));
    put(&w, 40, 0);
    let g = w.flush();
    assert_eq!(w.queued(), 0);
    // Seeked to 5 s while paused: the first frame starts at 5.02 s.
    put(&w, 5020, g);
    let Pick::Show { slot, .. } = r.pick(5_000_000_000, true) else {
        panic!()
    };
    assert_eq!(r.frame(slot)[0], (5020 % 256) as u8);
    assert_eq!(r.pick(5_000_000_000, true), Pick::Keep);
}

#[test]
fn plane_frames_stay_shown_until_the_flip_past_them() {
    let w = Ring::create_planes(1920, 1080, 4).unwrap();
    let r = Ring::open(w.path()).unwrap();
    assert_eq!(
        (r.kind(), r.owner_pid()),
        (Kind::Planes, Some(std::process::id() as i32))
    );
    let s = Surface {
        fds: [7, 7, -1, -1],
        width: 3840,
        height: 2176,
        fourcc: 1,
        modifier: 9,
        planes: 2,
        offsets: [0, 9, 0, 0],
        pitches: [7680; 4],
    };
    w.set_surfaces(1, &[s]);
    w.set_surfaces(
        1,
        &[
            s,
            Surface {
                fds: [8, 8, -1, -1],
                ..s
            },
        ],
    );
    assert_eq!(
        r.surfaces(),
        (
            1,
            vec![
                s,
                Surface {
                    fds: [8, 8, -1, -1],
                    ..s
                }
            ]
        )
    );
    let f = PlaneFrame {
        surface: 1,
        src: [0, 0, 3840, 2160],
        dst: (0, 0, 1920, 1080),
        encoding: Encoding::Bt2020,
        full_range: false,
        subtitles: None,
        hdr: None,
    };
    for ms in [0, 40] {
        let i = w.acquire().unwrap();
        w.publish_plane(
            i,
            &PlaneFrame {
                surface: ms as u32 / 40,
                ..f
            },
            ms * 1_000_000,
            0,
        );
    }
    let Pick::Show { slot: a, .. } = r.pick(0, false) else {
        panic!()
    };
    assert_eq!(r.plane_frame(a), PlaneFrame { surface: 0, ..f });
    let Pick::Show { slot: b, .. } = r.pick(40_000_000, false) else {
        panic!()
    };
    assert_eq!(r.plane_frame(b).surface, 1);
    // Both are still the screen's until it has flipped to the new one.
    assert!(w.acquire().is_some() && w.acquire().is_some() && w.acquire().is_none());
    r.release_shown_except(b);
    assert!(w.acquire().is_some(), "the old one is free after the flip");
    // A new decoder: a new table.
    w.set_surfaces(
        2,
        &[Surface {
            fds: [9, 10, -1, -1],
            ..s
        }],
    );
    assert_eq!(
        r.surfaces(),
        (
            2,
            vec![Surface {
                fds: [9, 10, -1, -1],
                ..s
            }]
        )
    );
}

#[test]
fn subtitle_buffers_are_only_drawn_into_while_no_frame_names_them() {
    let w = Ring::create_planes(64, 32, 3).unwrap();
    let r = Ring::open(w.path()).unwrap();
    let f = PlaneFrame {
        surface: 0,
        src: [0; 4],
        dst: (0, 0, 64, 32),
        encoding: Encoding::Bt709,
        full_range: false,
        subtitles: None,
        hdr: None,
    };
    // Four buffers for three frames: one is always free.
    let b = w.free_subtitle_buffer(None).unwrap();
    w.subtitle_buffer_mut(b as usize)[64 * 4 * 20] = 0xAB;
    let layer = w.subtitles_drawn(b, (20, 30));
    let with = PlaneFrame {
        subtitles: Some(layer),
        ..f
    };
    for ms in [0, 40, 80] {
        let i = w.acquire().unwrap();
        w.publish_plane(i, &with, ms * 1_000_000, 0);
    }
    assert_ne!(
        w.free_subtitle_buffer(None),
        Some(b),
        "named by waiting frames"
    );
    assert!(w.free_subtitle_buffer(None).is_some());
    let Pick::Show { slot, .. } = r.pick(0, false) else {
        panic!()
    };
    assert_eq!(r.plane_frame(slot).subtitles, Some(layer));
    assert_eq!(r.subtitle_buffer(b as usize)[64 * 4 * 20], 0xAB);
    assert_eq!(r.subtitle_buffer(b as usize).len() % 4096, 0);
    // Once no frame names it, it is used again: the next subtitles aren't
    // taken for these, though they cover the same rows.
    w.flush();
    r.release_shown_except(usize::MAX);
    assert_eq!(w.free_subtitle_buffer(None), Some(b));
    let next = w.subtitles_drawn(b, (20, 30));
    assert_ne!(next, layer);
    let i = w.acquire().unwrap();
    let with = PlaneFrame {
        subtitles: Some(next),
        ..f
    };
    w.publish_plane(i, &with, 0, w.generation());
    assert_eq!(r.plane_frame(i).subtitles, Some(next));
}

#[test]
fn clock_round_trips() {
    let (w, r) = ring();
    let c = ClockPoint {
        media_ns: 5_000_000_000,
        mono_ns: 100,
        rate: 1,
    };
    w.set_clock(c);
    assert_eq!(r.clock(), c);
    assert_eq!(r.clock().at(1_000_100), 5_001_000_000);
}

#[test]
fn shown_count_tracks_plane_slots_until_flip() {
    let w = Ring::create_planes(1920, 1080, 4).unwrap();
    let r = Ring::open(w.path()).unwrap();
    assert_eq!(w.shown_count(), 0);
    let f = PlaneFrame {
        surface: 0,
        src: [0, 0, 1920, 1080],
        dst: (0, 0, 1920, 1080),
        encoding: Encoding::Bt709,
        full_range: false,
        subtitles: None,
        hdr: None,
    };
    for ms in [16, 33] {
        let i = w.acquire().unwrap();
        w.publish_plane(i, &f, ms * 1_000_000, 0);
    }
    let Pick::Show { slot: a, dropped: 0 } = r.pick(16_000_000, false) else {
        panic!()
    };
    assert_eq!(w.shown_count(), 1);
    let Pick::Show { slot: b, dropped: 0 } = r.pick(33_000_000, false) else {
        panic!()
    };
    assert_eq!(w.shown_count(), 2);
    r.release_shown_except(b);
    assert_eq!(w.shown_count(), 1);
    assert_ne!(a, b);
    r.release_shown();
    assert_eq!(w.shown_count(), 0);
}

#[test]
fn has_due_tracks_ready_frames_and_generations() {
    let w = Ring::create_planes(1920, 1080, 4).unwrap();
    let r = Ring::open(w.path()).unwrap();
    assert!(!r.has_due(0));
    let f = PlaneFrame {
        surface: 0,
        src: [0, 0, 1920, 1080],
        dst: (0, 0, 1920, 1080),
        encoding: Encoding::Bt709,
        full_range: false,
        subtitles: None,
        hdr: None,
    };
    let i = w.acquire().unwrap();
    w.publish_plane(i, &f, 16_000_000, 0);
    assert!(!r.has_due(15_000_000));
    assert!(r.has_due(16_000_000));
    assert!(matches!(r.pick(16_000_000, false), Pick::Show { .. }));
    assert!(!r.has_due(16_000_000));
    // Flushing bumps generation: stale ready frames are no longer due.
    let i = w.acquire().unwrap();
    w.publish_plane(i, &f, 50_000_000, 0);
    assert!(r.has_due(50_000_000));
    w.flush();
    assert!(!r.has_due(50_000_000));
}
