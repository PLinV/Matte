use super::*;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("matte-settings-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d.join("settings.toml")
}

#[test]
fn setup_shows_on_a_new_box_only() {
    // No file: a new box, setup comes first.
    let path = tmp("setup-new");
    let mut store = Store::open_at(path.clone());
    assert!(!store.get().setup_done());
    // Something else saved before setup ended: still not done.
    store.update(|s| s.reduce_motion = true).unwrap();
    assert!(!Store::open_at(path.clone()).get().setup_done());
    store.update(|s| s.setup_version = SETUP_VERSION).unwrap();
    assert!(Store::open_at(path).get().setup_done());
    // A file from before setup existed: a box in use.
    let old: Settings = toml::from_str("reduce_motion = true\n").unwrap();
    assert!(old.setup_done());
}

#[test]
fn software_decoding_defaults_and_round_trips() {
    // Files from before the setting: Partially allowed, the board's list.
    let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
    assert_eq!(old.software_decoding, SoftwareDecoding::Partial);
    assert_eq!(old.no_software_codecs, None);
    let text = toml::to_string(&Settings::default()).unwrap();
    assert!(text.contains("software_decoding = \"partial\""), "{text}");
    assert!(!text.contains("no_software_codecs"), "{text}");
    for (mode, codecs) in [
        (SoftwareDecoding::Allowed, None),
        (SoftwareDecoding::Disallowed, None),
        (SoftwareDecoding::Partial, Some(vec![])),
        (
            SoftwareDecoding::Partial,
            Some(vec!["hevc".into(), "av1".into()]),
        ),
    ] {
        let s = Settings {
            software_decoding: mode,
            no_software_codecs: codecs.clone(),
            ..Settings::default()
        };
        let back: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(
            (back.software_decoding, back.no_software_codecs),
            (mode, codecs)
        );
    }
    let s: Settings = toml::from_str("software_decoding = \"disallowed\"").unwrap();
    assert_eq!(s.software_decoding, SoftwareDecoding::Disallowed);
}

#[test]
fn subtitle_style_defaults_and_round_trips() {
    let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
    assert_eq!(
        (
            old.subtitle_size,
            old.subtitle_colour,
            old.subtitle_background
        ),
        (
            SubtitleSize::Default,
            SubtitleColour::White,
            SubtitleBackground::Outline
        ),
        "files from before the settings: the look subtitles had"
    );
    assert_eq!(old.subtitle_hdr_brightness.nits(), 203.0);
    let s = Settings {
        subtitle_size: SubtitleSize::ExtraLarge,
        subtitle_colour: SubtitleColour::Yellow,
        subtitle_background: SubtitleBackground::SemiTransparent,
        subtitle_hdr_brightness: SubtitleHdrBrightness::SlightlyDim,
        ..Settings::default()
    };
    let text = toml::to_string(&s).unwrap();
    assert!(text.contains("subtitle_size = \"extra-large\""), "{text}");
    assert!(text.contains("subtitle_background = \"semi-transparent\""));
    assert!(text.contains("subtitle_hdr_brightness = \"slightly-dim\""));
    let back: Settings = toml::from_str(&text).unwrap();
    assert_eq!(
        back.subtitle_hdr_brightness,
        SubtitleHdrBrightness::SlightlyDim
    );
    let back: Settings = toml::from_str(&text).unwrap();
    assert_eq!(
        (
            back.subtitle_size,
            back.subtitle_colour,
            back.subtitle_background
        ),
        (
            SubtitleSize::ExtraLarge,
            SubtitleColour::Yellow,
            SubtitleBackground::SemiTransparent
        )
    );
}

#[test]
fn power_button_defaults_to_sleep_and_round_trips() {
    assert_eq!(Settings::default().power_button, PowerButton::Sleep);
    let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
    assert_eq!(
        old.power_button,
        PowerButton::Sleep,
        "files from before the setting"
    );
    for b in PowerButton::ALL {
        let s = Settings {
            power_button: b,
            ..Settings::default()
        };
        let text = toml::to_string(&s).unwrap();
        assert_eq!(toml::from_str::<Settings>(&text).unwrap().power_button, b);
    }
    assert!(toml::to_string(&Settings {
        power_button: PowerButton::PowerOff,
        ..Settings::default()
    })
    .unwrap()
    .contains("power_button = \"power-off\""));
}

#[test]
fn reader_follows_the_file_and_never_touches_it() {
    let path = tmp("reader");
    let mut r = Reader::at(path.clone());
    assert_eq!(r.get(), &Settings::default());
    Store::open_at(path.clone())
        .update(|s| s.screen_saver_minutes = 30)
        .unwrap();
    assert_eq!(r.get().screen_saver_minutes, 30);
    std::fs::write(&path, "not = [toml").unwrap();
    assert_eq!(r.get(), &Settings::default());
    assert!(path.exists(), "a reader leaves a bad file to its owner");
}

#[test]
fn a_watched_reader_hears_the_shell_write() {
    let path = tmp("watched");
    let (tx, rx) = std::sync::mpsc::channel();
    let mut r = Reader::watched_at(path.clone(), move || {
        let _ = tx.send(());
    });
    assert_eq!(r.get(), &Settings::default());
    Store::open_at(path.clone())
        .update(|s| s.screen_saver_minutes = 30)
        .unwrap();
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("told about the write");
    assert_eq!(r.get().screen_saver_minutes, 30);
}

#[test]
fn unknown_keys_are_kept_not_fatal() {
    let path = tmp("unknown");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "reduce_motion = true\nfuture_flag = 3\n\n[future_table]\nx = 1\n\n[audio_devices.\"usb:1\"]\nname = \"H\"\nfuture_eq = \"on\"\n",
    )
    .unwrap();
    let mut s = Store::open_at(path.clone());
    assert!(s.get().reduce_motion, "known keys still read");
    assert!(
        !path.with_extension("toml.bad").exists(),
        "the file isn't thrown away"
    );
    s.update(|s| s.screen_saver_minutes = 5).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("future_flag = 3")
            && text.contains("[future_table]")
            && text.contains("future_eq"),
        "{text}"
    );
    assert_eq!(Reader::at(path).get().screen_saver_minutes, 5);
}

#[test]
fn deferred_writes_wait_then_land() {
    let path = tmp("later");
    let mut s = Store::open_at(path.clone());
    s.update_later(|s| s.screen_saver_minutes = 20);
    assert_eq!(s.get().screen_saver_minutes, 20, "in memory at once");
    assert!(!path.exists(), "not written yet");
    s.flush_due().unwrap();
    assert!(!path.exists(), "not due yet");
    s.flush().unwrap();
    assert_eq!(Reader::at(path.clone()).get().screen_saver_minutes, 20);
    assert!(!s.pending());
    // A plain update also writes what was pending.
    s.update_later(|s| s.reduce_motion = true);
    s.update(|s| s.screen_saver_minutes = 30).unwrap();
    let r = Reader::at(path).get().clone();
    assert!(r.reduce_motion && r.screen_saver_minutes == 30);
}

#[test]
fn two_writers_keep_each_others_changes() {
    let path = tmp("two");
    let mut shell = Store::open_at(path.clone());
    let mut app = Store::open_at(path.clone());
    shell.update_later(|s| s.screen_saver_minutes = 5);
    app.update(|s| s.reduce_motion = true).unwrap();
    assert!(!shell.get().reduce_motion, "not seen before a refresh");
    assert!(shell.refresh());
    assert!(
        shell.get().reduce_motion && shell.get().screen_saver_minutes == 5,
        "theirs read, ours kept on top"
    );
    shell.flush().unwrap();
    let on_disk = Store::open_at(path.clone()).get().clone();
    assert!(on_disk.reduce_motion && on_disk.screen_saver_minutes == 5);
    // A write from an old copy doesn't undo the other's change.
    app.update(|s| s.hdr = HdrMode::Off).unwrap();
    let on_disk = Store::open_at(path).get().clone();
    assert_eq!(
        (on_disk.hdr, on_disk.screen_saver_minutes),
        (HdrMode::Off, 5)
    );
    assert!(!app.refresh(), "its own write is not news");
}

#[test]
fn audio_device_names() {
    let mut s = Settings::default();
    assert_eq!(
        s.audio_name("usb:1", "Headset"),
        "Headset",
        "unknown: what it reports"
    );
    s.audio_devices.insert(
        "usb:1".into(),
        AudioDevice {
            name: "Headset".into(),
            ..Default::default()
        },
    );
    assert_eq!(
        s.audio_name("usb:1", ""),
        "Headset",
        "unplugged: what it last reported"
    );
    s.audio_devices.get_mut("usb:1").unwrap().display_name = Some("Kitchen".into());
    assert_eq!(
        s.audio_name("usb:1", "Headset"),
        "Kitchen",
        "the user's name wins"
    );
    let text = toml::to_string(&s).unwrap();
    assert!(text.contains("display_name = \"Kitchen\""));
    assert_eq!(toml::from_str::<Settings>(&text).unwrap(), s);
}

#[test]
fn defaults_when_missing_then_persist() {
    let path = tmp("persist");
    let mut s = Store::open_at(path.clone());
    assert_eq!(s.get(), &Settings::default());
    s.update(|s| s.reduce_motion = true).unwrap();
    let s2 = Store::open_at(path);
    assert!(s2.get().reduce_motion);
}

#[test]
fn corrupt_file_falls_back_to_defaults() {
    let path = tmp("corrupt");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "match_frame_rate = 42").unwrap();
    let s = Store::open_at(path.clone());
    assert_eq!(s.get(), &Settings::default());
    assert!(path.with_extension("toml.bad").exists());
}

#[test]
fn refresh_rate_round_trips_and_auto_is_omitted() {
    let path = tmp("refresh");
    let mut s = Store::open_at(path.clone());
    s.update(|s| s.reduce_motion = true).unwrap();
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains("ui_refresh_hz"));
    s.update(|s| s.ui_refresh_hz = Some(50.0)).unwrap();
    assert_eq!(Store::open_at(path.clone()).get().ui_refresh_hz, Some(50.0));
    s.update(|s| s.ui_resolution = Some((1920, 1080))).unwrap();
    s.update(|s| s.menu_sharpness = MenuSharpness::P1440).unwrap();
    let saved = Store::open_at(path.clone());
    assert_eq!(saved.get().ui_resolution, Some((1920, 1080)));
    assert_eq!(saved.get().menu_sharpness, MenuSharpness::P1440);
    assert!(std::fs::read_to_string(&path)
        .unwrap()
        .contains("menu_sharpness = \"1440p\""));
}

#[test]
fn audio_settings_are_per_device_and_old_global_ones_still_load() {
    let path = tmp("audio");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // A file from before per-device audio settings.
    std::fs::write(
        &path,
        "surround = \"stereo\"\n[audio_delay_ms]\n\"hdmi:0:0\" = 40\n",
    )
    .unwrap();
    let mut s = Store::open_at(path.clone());
    assert_eq!(
        s.get().audio_device("usb:1234:abcd:Headset").surround,
        SurroundMode::Stereo
    );
    s.update(|s| {
        let mut tv = s.new_audio_device("Living room TV");
        tv.surround = SurroundMode::Auto;
        tv.passthrough_off = vec!["dts".into()];
        s.audio_devices
            .insert("hdmi:4c2d0f71:Living room TV".into(), tv);
        let mut hp = s.new_audio_device("Headset");
        hp.delay_ms = 60;
        s.audio_devices.insert("usb:1234:abcd:Headset".into(), hp);
    })
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        !text.contains("audio_delay_ms") && !text.starts_with("surround"),
        "{text}"
    );
    let s = Store::open_at(path).get().clone();
    assert_eq!(
        s.audio_device("hdmi:4c2d0f71:Living room TV")
            .passthrough_off,
        vec!["dts".to_string()]
    );
    assert_eq!(s.audio_device("usb:1234:abcd:Headset").delay_ms, 60);
    assert_eq!(
        s.audio_device("usb:1234:abcd:Headset").surround,
        SurroundMode::Stereo
    );
}

#[test]
fn each_keyboard_has_its_own_layout() {
    let s: Settings = toml::from_str(
        "keyboard_layout = \"german\"\n[keyboard_layouts]\n\"usb:046d:c31c:Logitech USB Keyboard\" = \"french\"\n",
    )
    .unwrap();
    assert_eq!(
        s.keyboard_layout_of(Some("usb:046d:c31c:Logitech USB Keyboard")),
        KeyboardLayout::French
    );
    assert_eq!(
        s.keyboard_layout_of(Some("bluetooth:0001:0002:K380")),
        KeyboardLayout::German
    );
    assert_eq!(s.keyboard_layout_of(None), KeyboardLayout::German);
    let restored: Settings = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
    assert_eq!(restored, s);
}

#[test]
fn keyboard_layout_defaults_to_us_and_round_trips() {
    let old: Settings = toml::from_str("reduce_motion = true").unwrap();
    assert_eq!(old.keyboard_layout, KeyboardLayout::Us);
    for layout in KeyboardLayout::ALL {
        let settings = Settings {
            keyboard_layout: layout,
            ..old.clone()
        };
        let restored: Settings = toml::from_str(&toml::to_string(&settings).unwrap()).unwrap();
        assert_eq!(restored, settings);
    }
}

#[test]
fn former_film_only_value_reads_as_always_and_keeps_other_settings() {
    let path = tmp("film-only");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        "match_frame_rate = \"film-only\"\nreduce_motion = true\n",
    )
    .unwrap();
    let s = Store::open_at(path.clone());
    assert_eq!(s.get().match_frame_rate, FrameRateMatching::Always);
    assert!(s.get().reduce_motion, "the rest of the file is not reset");
    assert!(!path.with_extension("toml.bad").exists());
}

#[test]
fn partial_file_keeps_other_defaults() {
    let path = tmp("partial");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "hdr = \"off\"\n").unwrap();
    let s = Store::open_at(path);
    assert_eq!(s.get().hdr, HdrMode::Off);
    assert_eq!(s.get().match_frame_rate, FrameRateMatching::Always);
}

#[test]
fn dns_servers() {
    let ok = |s: &str| {
        parse_dns_servers(s).map(|v| v.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    };
    assert_eq!(ok(""), Ok(vec![]), "Automatic");
    assert_eq!(ok("1.1.1.1"), Ok(vec!["1.1.1.1".to_string()]));
    assert_eq!(
        ok(" 9.9.9.9, 2606:4700:4700::1111 "),
        Ok(vec!["9.9.9.9".to_string(), "2606:4700:4700::1111".into()])
    );
    assert_eq!(ok("fe80::1 fe80::1").map(|v| v.len()), Ok(1), "once");
    for bad in [
        "dns.google",
        "1.2.3",
        "0.0.0.0",
        "127.0.0.1",
        "::1",
        "ff02::2",
        "1.1.1.1,8.8.8.8,9.9.9.9",
    ] {
        assert!(ok(bad).is_err(), "{bad}");
    }
}

#[test]
fn hostnames() {
    assert_eq!(hostname_of("Television"), "television");
    assert_eq!(hostname_of("Living room TV"), "living-room-tv");
    assert_eq!(hostname_of("Kids' room TV"), "kids-room-tv");
    assert_eq!(hostname_of("  Télé du salon !"), "tele-du-salon");
    assert_eq!(hostname_of("Straße"), "strasse");
    assert_eq!(hostname_of("テレビ"), "matte");
    assert_eq!(hostname_of(&"a".repeat(80)).len(), 63);
    assert_eq!(Settings::default().hostname(), "television");
    assert_eq!(super::device_names(), DEVICE_NAMES);
    for n in DEVICE_NAMES {
        assert_eq!(clean_device_name(n).as_deref(), Some(n));
    }
}

#[test]
fn device_names() {
    assert_eq!(clean_device_name("  Den   TV ").as_deref(), Some("Den TV"));
    assert_eq!(clean_device_name("   "), None);
    assert_eq!(clean_device_name(&"x".repeat(41)), None);
    assert_eq!(clean_device_name("a\u{7}b"), None);
}

#[test]
fn time_servers() {
    let ok = |s: &str| parse_time_server(s).map(|(h, p)| format!("{h} {p}"));
    assert_eq!(
        ok("time.cloudflare.com").as_deref(),
        Some("time.cloudflare.com 123")
    );
    assert_eq!(ok("192.168.1.1:1123").as_deref(), Some("192.168.1.1 1123"));
    assert_eq!(ok("nas").as_deref(), Some("nas 123"));
    for bad in [
        "",
        ":123",
        "a b",
        "a..b",
        "-a",
        "a:",
        "a:0",
        "a:99999",
        "1.2.3",
        "1.2.3.400",
        "https://a",
        "a/b",
        "::1",
    ] {
        assert_eq!(ok(bad), None, "{bad}");
    }
}

#[test]
fn files_from_before_sleep_after_the_screen_saver_get_its_default() {
    let old: Settings = toml::from_str("screen_saver_minutes = 5").unwrap();
    assert_eq!((old.screen_saver_minutes, old.sleep_after_minutes), (5, 20));
}
