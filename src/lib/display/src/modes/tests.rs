use super::*;
use std::path::Path;

fn policy() -> DisplayPolicy {
    DisplayPolicy::load_from(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/display-modes.toml"),
    )
    .unwrap()
}

fn tv() -> Vec<Mode> {
    let mut v = vec![];
    for (w, h) in [(3840, 2160), (1920, 1080)] {
        for r in [23.976, 24.0, 25.0, 29.97, 30.0, 50.0, 59.94, 60.0] {
            v.push(Mode::new(w, h, r));
        }
    }
    v.push(Mode::new(1024, 768, 60.0));
    v
}

#[test]
fn native_panel_and_manual_override() {
    let p = policy();
    let panel = Mode::new(2560, 1440, 59.9986);
    let uhd = Mode::new(3840, 2160, 60.0);
    let fast = Mode::new(2560, 1440, 120.0);
    let offered = [uhd, panel, fast];
    let auto = choose_auto_ui_mode(&p, &offered, Some(uhd), Some(panel.size())).unwrap();
    assert_eq!(auto, panel);
    assert_eq!(
        apply_preferences(&offered, auto, None, Some(120.0)),
        Some(fast)
    );
    assert_eq!(
        apply_preferences(&offered, auto, Some(uhd.size()), None),
        Some(uhd)
    );
    assert_eq!(choose_auto_ui_mode(&p, &offered, None, None), Some(uhd));
    assert_eq!(native_ui_mode(&p, &offered, Some(uhd.size())), None);
    assert_eq!(native_ui_mode(&p, &[uhd, fast], Some(panel.size())), None);
}

#[test]
fn keeps_acceptable_firmware_mode() {
    let cur = Mode::new(1920, 1080, 60.0);
    assert_eq!(
        choose_ui_mode(&policy(), &tv(), Some(cur), None, None),
        Some(cur)
    );
}

#[test]
fn replaces_unacceptable_firmware_mode() {
    let cur = Mode::new(1024, 768, 60.0);
    assert_eq!(
        choose_ui_mode(&policy(), &tv(), Some(cur), None, None),
        Some(Mode::new(3840, 2160, 60.0))
    );
}

#[test]
fn every_rate_the_tv_offers_is_a_choice() {
    // 75 and 120 Hz aren't in the UI policy; they're still the TV's.
    let offered = vec![
        Mode::new(1920, 1080, 60.0),
        Mode::new(1920, 1080, 50.0),
        Mode::new(1920, 1080, 120.0),
        Mode::new(1920, 1080, 24.0),
        Mode::new(1920, 1080, 75.0),
        Mode::new(1920, 1080, 60.0),
        Mode::new(3840, 2160, 30.0),
    ];
    let rates: Vec<f64> = rates_at(&offered, (1920, 1080))
        .iter()
        .map(|m| m.refresh)
        .collect();
    assert_eq!(rates, vec![24.0, 50.0, 60.0, 75.0, 120.0]);
    assert_eq!(resolutions(&offered), vec![(3840, 2160), (1920, 1080)]);
}

#[test]
fn preferred_resolution_and_rate() {
    let mut offered = tv();
    offered.push(Mode::new(1920, 1080, 120.0));
    // Any offered mode, even one the policy doesn't list.
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, Some((1024, 768)), None),
        Some(Mode::new(1024, 768, 60.0))
    );
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, Some((1920, 1080)), Some(120.0)),
        Some(Mode::new(1920, 1080, 120.0))
    );
    // A resolution the TV lacks falls back to Auto's, keeping the rate if offered.
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, Some((2560, 1440)), Some(50.0)),
        Some(Mode::new(3840, 2160, 50.0))
    );
}

#[test]
fn preferred_refresh_wins_over_auto_and_firmware() {
    let cur = Mode::new(1920, 1080, 60.0);
    assert_eq!(
        choose_ui_mode(&policy(), &tv(), Some(cur), None, Some(50.0)),
        Some(Mode::new(1920, 1080, 50.0))
    );
    // 59.94 is not 60.
    assert_eq!(
        choose_ui_mode(&policy(), &tv(), Some(cur), None, Some(59.94)),
        Some(Mode::new(1920, 1080, 59.94))
    );
}

#[test]
fn preferred_refresh_the_tv_lacks_falls_back_to_auto() {
    let offered = vec![Mode::new(1920, 1080, 60.0)];
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, None, Some(50.0)),
        Some(Mode::new(1920, 1080, 60.0))
    );
}

#[test]
fn generated_timings_match_stored_rate() {
    let offered = vec![Mode::new(1920, 1080, 59.963), Mode::new(1920, 1080, 50.0)];
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, None, Some(60.0)),
        Some(Mode::new(1920, 1080, 59.963))
    );
}

#[test]
fn a_film_larger_than_the_ui_plays_at_its_resolution() {
    let p = policy();
    let ui = Mode::new(1920, 1080, 60.0);
    // 2160p (scope too) at 23.976: the TV's 2160p at the film's rate.
    for size in [(3840, 2160), (3840, 1600)] {
        assert_eq!(
            choose_playback_output(
                &p,
                FrameRateMatching::Always,
                false,
                &tv(),
                ui,
                None,
                24000.0 / 1001.0,
                size
            ),
            PlaybackOutput::Mode(Mode::new(3840, 2160, 23.976))
        );
    }
    // Matching Off or Seamless only: the TV never blanks, no switch.
    for setting in [FrameRateMatching::Off, FrameRateMatching::SeamlessOnly] {
        assert_eq!(
            choose_playback_output(&p, setting, false, &tv(), ui, None, 24.0, (3840, 2160)),
            PlaybackOutput::Stay
        );
    }
    // A TV with 2160p at 24 and 30 Hz only, 50 fps content: no rate
    // match there, so the highest up to the UI's (30 Hz).
    let old = vec![ui, Mode::new(3840, 2160, 30.0), Mode::new(3840, 2160, 24.0)];
    assert_eq!(
        choose_playback_output(
            &p,
            FrameRateMatching::Always,
            false,
            &old,
            ui,
            None,
            50.0,
            (3840, 2160)
        ),
        PlaybackOutput::Mode(Mode::new(3840, 2160, 30.0))
    );
    // Smaller than the UI, or the TV has nothing larger: the UI's size.
    assert_eq!(playback_size(&p, &tv(), ui, (1280, 720)), (1920, 1080));
    assert_eq!(playback_size(&p, &[ui], ui, (3840, 2160)), (1920, 1080));
    let mut off = p.clone();
    off.resolution_matching.enabled = false;
    assert_eq!(playback_size(&off, &tv(), ui, (3840, 2160)), (1920, 1080));
}

#[test]
fn film_matches_exactly_not_24() {
    let cur = Mode::new(3840, 2160, 60.0);
    let m = choose_playback_mode(
        &policy(),
        FrameRateMatching::Always,
        false,
        &tv(),
        cur,
        24000.0 / 1001.0,
    );
    assert_eq!(m, Some(Mode::new(3840, 2160, 23.976)));
}

#[test]
fn every_content_rate_is_matched() {
    let cur = Mode::new(1920, 1080, 60.0);
    for (fps, hz) in [
        (25.0, 25.0),
        (30000.0 / 1001.0, 29.97),
        (50.0, 50.0),
        (24.0, 24.0),
    ] {
        assert_eq!(
            choose_playback_mode(&policy(), FrameRateMatching::Always, false, &tv(), cur, fps),
            Some(Mode::new(1920, 1080, hz)),
            "{fps} fps"
        );
    }
}

#[test]
fn multiples_when_exact_missing() {
    let offered = vec![Mode::new(1920, 1080, 50.0), Mode::new(1920, 1080, 60.0)];
    let cur = Mode::new(1920, 1080, 60.0);
    assert_eq!(
        choose_playback_mode(
            &policy(),
            FrameRateMatching::Always,
            false,
            &offered,
            cur,
            25.0
        ),
        Some(Mode::new(1920, 1080, 50.0))
    );
}

#[test]
fn film_on_high_refresh_displays() {
    let p = policy();
    let always = FrameRateMatching::Always;
    for (w, h) in [(1920, 1080), (2560, 1440), (3840, 2160)] {
        let at = |hz| Mode::new(w, h, hz);
        let current = at(60.0);
        let match_rate =
            |rates: &[Mode], fps| choose_playback_mode(&p, always, false, rates, current, fps);
        let film = 24000.0 / 1001.0;
        let fast = at(119.9976);
        let fractional = at(120000.0 / 1001.0);
        assert_eq!(match_rate(&[current, fast], 24.0), Some(fast));
        assert_eq!(match_rate(&[current, fast], film), None);
        assert_eq!(match_rate(&[current, fractional], 24.0), None);
        assert_eq!(
            match_rate(&[current, fast, fractional], film),
            Some(fractional)
        );
        assert_eq!(match_rate(&[fast, at(24.0)], 24.0), Some(at(24.0)));
        assert_eq!(match_rate(&[current, fast], 30.0), None);
        assert_eq!(
            choose_playback_mode(&p, always, false, &[fast], fast, 24.0),
            None
        );
        for setting in [FrameRateMatching::Off, FrameRateMatching::SeamlessOnly] {
            assert_eq!(
                choose_playback_mode(&p, setting, false, &[fast], current, 24.0),
                None
            );
        }
    }
    let mut no_multiples = p;
    no_multiples.refresh_matching.allow_multiples = false;
    let cur = Mode::new(2560, 1440, 60.0);
    let fast = Mode::new(2560, 1440, 120.0);
    assert_eq!(
        choose_playback_mode(&no_multiples, always, false, &[cur, fast], cur, 24.0),
        None
    );
}

#[test]
fn no_switch_when_already_matching_or_off() {
    let cur = Mode::new(1920, 1080, 59.94);
    assert_eq!(
        choose_playback_mode(
            &policy(),
            FrameRateMatching::Always,
            false,
            &tv(),
            cur,
            60000.0 / 1001.0
        ),
        None
    );
    assert_eq!(
        choose_playback_mode(&policy(), FrameRateMatching::Off, false, &tv(), cur, 24.0),
        None
    );
}

#[test]
fn a_panel_no_ui_mode_fits_runs_at_its_own_mode() {
    // A 1366x768 laptop panel: nothing in the policy's `ui` list.
    let panel = vec![
        Mode::new(1366, 768, 60.02),
        Mode::new(1366, 768, 40.0),
        Mode::new(1024, 768, 60.0),
    ];
    assert_eq!(choose_auto_ui_mode(&policy(), &panel, None, None), None);
    assert_eq!(
        choose_ui_mode(&policy(), &panel, None, None, None),
        Some(Mode::new(1366, 768, 60.02))
    );
    // The user's choice still applies there.
    assert_eq!(
        choose_ui_mode(&policy(), &panel, None, Some((1024, 768)), None),
        Some(Mode::new(1024, 768, 60.0))
    );
    // A TV the policy accepts doesn't fall back.
    assert_eq!(
        auto_or_native(&policy(), &tv(), None),
        Some(Mode::new(3840, 2160, 60.0))
    );
    assert_eq!(native_mode(&[]), None);
}

#[test]
fn generated_timings_count_as_60() {
    let offered = vec![Mode::new(1920, 1080, 59.963), Mode::new(1280, 720, 59.855)];
    assert_eq!(
        choose_ui_mode(&policy(), &offered, None, None, None),
        Some(Mode::new(1920, 1080, 59.963))
    );
}

#[test]
fn seamless_uses_vrr_and_never_switches_modes() {
    let cur = Mode::new(1920, 1080, 60.0);
    let film = 24000.0 / 1001.0;
    // 48-120 Hz TV: 24 fps shown at 48 Hz, each frame twice...
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            false,
            &tv(),
            cur,
            Some((48.0, 120.0)),
            24.0,
            (1920, 1080)
        ),
        PlaybackOutput::Vrr {
            refresh: 48.0,
            repeat: 2
        }
    );
    // ...but 23.976 x 2 = 47.952 Hz is below the TV's minimum: x3.
    match choose_playback_output(
        &policy(),
        FrameRateMatching::SeamlessOnly,
        false,
        &tv(),
        cur,
        Some((48.0, 120.0)),
        film,
        (1920, 1080),
    ) {
        PlaybackOutput::Vrr { refresh, repeat } => {
            assert_eq!(repeat, 3);
            assert!((refresh - 71.928).abs() < 0.001, "{refresh}");
        }
        other => panic!("{other:?}"),
    }
    // A 24-60 Hz range takes it as is.
    assert!(matches!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            false,
            &tv(),
            cur,
            Some((24.0, 60.0)),
            25.0,
            (1920, 1080)
        ),
        PlaybackOutput::Vrr { repeat: 1, .. }
    ));
    // No VRR: stays, even though the TV offers a 23.976 Hz mode.
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            false,
            &tv(),
            cur,
            None,
            film,
            (1920, 1080)
        ),
        PlaybackOutput::Stay
    );
    // Even cadence already (30 fps at 60 Hz): nothing to change.
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            false,
            &tv(),
            cur,
            Some((48.0, 120.0)),
            30.0,
            (1920, 1080)
        ),
        PlaybackOutput::Stay
    );
}

#[test]
fn mode_switch_settings_never_use_vrr() {
    let cur = Mode::new(1920, 1080, 60.0);
    let vrr = Some((48.0, 120.0));
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::Always,
            false,
            &tv(),
            cur,
            vrr,
            24.0,
            (1920, 1080)
        ),
        PlaybackOutput::Mode(Mode::new(1920, 1080, 24.0))
    );
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::Off,
            false,
            &tv(),
            cur,
            vrr,
            24.0,
            (1920, 1080)
        ),
        PlaybackOutput::Stay
    );
}

#[test]
fn multiples_are_preferred_from_smooth_rates_up() {
    let mut offered = tv();
    for r in [47.952, 48.0, 71.928, 72.0, 100.0, 119.88, 120.0] {
        offered.push(Mode::new(1920, 1080, r));
    }
    let cur = Mode::new(1920, 1080, 60.0);
    let pick = |prefer, offered: &[Mode], fps| {
        choose_playback_mode(
            &policy(),
            FrameRateMatching::Always,
            prefer,
            offered,
            cur,
            fps,
        )
        .map(|m| m.refresh)
    };
    // Without the preference: the exact rate.
    assert_eq!(pick(false, &offered, 24.0), Some(24.0));
    // With it: the lowest multiple from 50 Hz up.
    assert_eq!(pick(true, &offered, 24.0), Some(72.0));
    assert_eq!(pick(true, &offered, 24000.0 / 1001.0), Some(71.928));
    assert_eq!(pick(true, &offered, 25.0), Some(50.0));
    assert_eq!(pick(true, &offered, 30.0), None, "60 Hz already");
    // No 72: 120.
    let no72: Vec<Mode> = offered
        .iter()
        .copied()
        .filter(|m| m.refresh != 72.0)
        .collect();
    assert_eq!(pick(true, &no72, 24.0), Some(120.0));
    // None that smooth: the highest multiple there is.
    assert_eq!(pick(true, &tv(), 24.0), Some(24.0));
    // Seamless: the lowest multiple in the VRR range from 50 Hz up.
    assert_eq!(
        choose_playback_output(
            &policy(),
            FrameRateMatching::SeamlessOnly,
            true,
            &tv(),
            cur,
            Some((48.0, 120.0)),
            24.0,
            (1920, 1080)
        ),
        PlaybackOutput::Vrr {
            refresh: 72.0,
            repeat: 3
        }
    );
}

#[test]
fn labels() {
    assert_eq!(Mode::new(3840, 2160, 23.976).label(), "2160p 23.976 Hz");
    assert_eq!(Mode::new(1920, 1080, 60.0).label(), "1080p 60 Hz");
}
