//! The player API against its IDL.

use super::*;

#[test]
fn player_matches_its_idl() {
    use player::*;
    let i = idl::parse(idl::PLAYER);
    let full = Play {
        url: "u".into(),
        title: "t".into(),
        subtitle: Some("s".into()),
        start_ms: Some(1),
        headers: Some(vec![Header {
            name: "a".into(),
            value: "b".into(),
        }]),
        about: Some(About {
            title: Some("x".into()),
            year: Some(1),
            runtime_min: Some(1),
            score: Some(1.0),
            rating: Some("r".into()),
            genres: Some(vec![]),
            overview: Some("o".into()),
            credits: Some(vec![Credit {
                role: "r".into(),
                name: "n".into(),
            }]),
            poster: Some("/data/p.jpg".into()),
        }),
        chapters: Some(vec![Chapter {
            title: None,
            start_ms: 0,
        }]),
        trickplay: Some(vec![Trickplay {
            start_ms: 0,
            picture: "/data/t.jpg".into(),
            crop: Some(vec![0, 0, 1, 1]),
        }]),
        audio: Some(vec![Audio {
            url: "a".into(),
            language: Some("en".into()),
            name: Some("English".into()),
            default: Some(true),
        }]),
        subtitles: Some(vec![Subtitle {
            url: "s".into(),
            language: Some("en".into()),
            name: Some("English".into()),
            default: Some(false),
            forced: Some(false),
        }]),
        skip: Some(vec![Skip {
            start_ms: 0,
            end_ms: 1,
            label: Some("Sponsor".into()),
        }]),
        audio_stream: Some(1),
        subtitle_stream: Some(-1),
        subtitle_external: Some(0),
    };
    check_method(&i, PLAY, &full, &Empty {});
    assert_eq!(
        keys(&full.audio.clone().unwrap()[0]),
        set(i.type_fields("Audio").unwrap())
    );
    assert_eq!(
        keys(&full.subtitles.clone().unwrap()[0]),
        set(i.type_fields("Subtitle").unwrap())
    );
    assert_eq!(
        keys(&full.skip.clone().unwrap()[0]),
        set(i.type_fields("Skip").unwrap())
    );
    // A call without the newer fields doesn't name them: a system
    // older than them still takes it (decision 0052).
    let plain = serde_json::to_value(Play {
        url: "u".into(),
        title: "t".into(),
        ..Default::default()
    })
    .unwrap();
    // Same for the starting tracks (decision 0062).
    for k in [
        "audio",
        "subtitles",
        "skip",
        "audio_stream",
        "subtitle_stream",
        "subtitle_external",
    ] {
        assert!(plain.get(k).is_none(), "{k}");
    }
    let a = full.about.clone().unwrap();
    assert_eq!(keys(&a), set(i.type_fields("About").unwrap()));
    assert_eq!(
        keys(&a.credits.unwrap()[0]),
        set(i.type_fields("Credit").unwrap())
    );
    assert_eq!(
        keys(&full.headers.unwrap()[0]),
        set(i.type_fields("Header").unwrap())
    );
    assert_eq!(
        keys(&full.chapters.unwrap()[0]),
        set(i.type_fields("Chapter").unwrap())
    );
    assert_eq!(
        keys(&full.trickplay.unwrap()[0]),
        set(i.type_fields("Trickplay").unwrap())
    );
    let ev = Event {
        kind: EventKind::Ended,
        url: "u".into(),
        position_ms: 0,
        duration_ms: 0,
        paused: Some(false),
        dropped_frames: Some(3),
        finished: Some(true),
        error: Some("e".into()),
    };
    check_method(&i, EVENTS, &Empty {}, &ev);
    let open = OpenStream {
        video_fd: Some(0),
        audio_fd: Some(1),
        audio_offset_ms: 0,
        frame_rate: Some(FrameRate { num: 25, den: 1 }),
    };
    assert_eq!(
        keys(&open.frame_rate.unwrap()),
        set(i.type_fields("FrameRate").unwrap())
    );
    check_method(&i, OPEN_STREAM, &open, &Empty {});
    check_method(
        &i,
        STREAM_BOUNDS,
        &crate::ui::Rect {
            x: 0,
            y: 0,
            w: 5000,
            h: 5000,
        },
        &Empty {},
    );
    for m in [STREAM_PLAY, STREAM_PAUSE, CLOSE_STREAM] {
        check_method(&i, m, &Empty {}, &Empty {});
    }
    let hw = HardwareDecoder {
        api: "VA-API".into(),
        profiles: Some(vec!["main10".into()]),
        max_width: Some(8192),
        max_height: Some(8192),
    };
    let codec = CodecDecoders {
        codec: "hevc".into(),
        hardware: vec![hw.clone()],
        software: true,
    };
    let decoders = Decoders {
        video: vec![codec.clone()],
        audio: vec![],
    };
    check_method(&i, DECODERS, &Empty {}, &decoders);
    assert_eq!(
        keys(&codec),
        set(i.type_fields("CodecDecoders").unwrap())
    );
    assert_eq!(
        keys(&hw),
        set(i.type_fields("HardwareDecoder").unwrap())
    );
    for e in [
        ERROR_BAD_URL,
        ERROR_BAD_PICTURE,
        ERROR_TOO_MUCH,
        ERROR_ALREADY_LISTENING,
        ERROR_STREAM_REFUSED,
        ERROR_PLAYER_UNAVAILABLE,
    ] {
        check_error(&i, e);
    }
    assert_eq!(i.methods.len(), 8);
}
