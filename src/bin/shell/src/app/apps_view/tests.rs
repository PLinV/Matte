use super::*;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use std::sync::mpsc::Receiver;

struct Offscreen;

impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
    }
}

/// A shell with these apps open (runs 1, 2...), the last one on screen,
/// and what it tells the player. The window goes with the first value.
fn shell(apps: &[&str]) -> (AppWindow, Shell, Receiver<PlayerCommand>) {
    shell_on(apps, Rc::new(NoHost))
}

fn shell_on(apps: &[&str], host: Rc<dyn Host>) -> (AppWindow, Shell, Receiver<PlayerCommand>) {
    let _ = slint::platform::set_platform(Box::new(Offscreen));
    let ui = AppWindow::new().unwrap();
    let (services, player) = Services::recorded();
    let store = Store::open_at(std::env::temp_dir().join("matte-shell-no-settings.toml"));
    let mut s = Shell::new(&ui, services, host, store);
    for (i, id) in apps.iter().enumerate() {
        s.apps
            .running
            .push(Running::without_process(id, i as u64 + 1));
        s.nav.open_app();
    }
    // An earlier stream (a preview) ended: the player said so last.
    s.player.state = Some(PlaybackState::Idle);
    (ui, s, player)
}

fn stopped(player: &Receiver<PlayerCommand>) -> bool {
    player
        .try_iter()
        .any(|c| matches!(c, PlayerCommand::Stop))
}

/// A link for the app on screen, while it feeds the player its video:
/// what it plays is its own business.
#[test]
fn a_link_for_the_app_on_screen_leaves_its_stream() {
    let (_ui, mut s, player) = shell(&["yt"]);
    s.app_stream = Some(app_stream::AppStream::playing(1));
    s.launch("yt", Intent::uri("https://example.com/tv"));
    assert!(s.app_stream.is_some(), "its stream goes on");
    assert!(!stopped(&player), "and the player with it");
    assert_eq!(s.nav.screen, Screen::App);
}

/// Another app coming on screen ends it, and the player stops.
#[test]
fn a_link_for_another_app_ends_the_stream() {
    let (_ui, mut s, player) = shell(&["other", "yt"]);
    s.app_stream = Some(app_stream::AppStream::playing(2));
    s.launch("other", Intent::uri("other:page"));
    assert!(s.app_stream.is_none(), "its app left the screen");
    assert!(stopped(&player), "the sound with it");
    assert_eq!(s.apps.running.len(), 1);
}

/// The system player over an app is one of the overlays an intent closes.
#[test]
fn a_link_closes_the_player_over_the_app() {
    let (_ui, mut s, player) = shell(&["yt"]);
    s.nav.open_player();
    s.player.state = Some(PlaybackState::Playing);
    s.launch("yt", Intent::uri("https://example.com/tv"));
    assert!(stopped(&player));
    assert!(s.player.state.is_none());
    assert_eq!(s.nav.screen, Screen::App);
}

/// A TV that notes the modes it is switched to.
#[derive(Default)]
struct Tv(std::cell::RefCell<Vec<Option<Mode>>>);

impl Host for Tv {
    fn display(&self) -> Option<DisplayState> {
        None
    }
    fn set_blank(&self, _: bool) {}
    fn switch_mode(&self, mode: Option<Mode>) -> Result<(), String> {
        self.0.borrow_mut().push(mode);
        Ok(())
    }
    fn set_ui_mode(&self, _: Mode) -> Result<(), String> {
        Ok(())
    }
    fn set_vrr(&self, _: bool) -> Result<(), String> {
        Ok(())
    }
}

/// The player opened the app's 25 fps video and would show it at 50 Hz.
fn planned(s: &mut Shell, follow_rate: bool) {
    let mut stream = app_stream::AppStream::playing(1);
    stream.follow_rate = follow_rate;
    let title = 1;
    s.player.title = title;
    s.app_stream = Some(stream);
    let info = MediaInfo {
        uri: "stream".into(),
        title: String::new(),
        duration_ms: 0,
        width: 1920,
        height: 1080,
        frame_rate_num: 25,
        frame_rate_den: 1,
        dynamic_range: DynamicRange::Sdr,
        mastering: None,
        audio_tracks: vec![],
        subtitle_tracks: vec![],
        decoder: String::new(),
        tags: Default::default(),
        cover: None,
        sample_rate: 0,
        sample_bits: 0,
    };
    s.player_event(PlayerEvent::Opened { info, title });
    let plan = DisplayPlan {
        mode: Some(matte_ipc::app::WireMode {
            width: 1920,
            height: 1080,
            refresh: 50.0,
        }),
        ..Default::default()
    };
    s.player_event(PlayerEvent::DisplayPlan { plan, title });
}

/// The TV goes to the rate of the video an app feeds, before it plays, and
/// back some time after its end.
#[test]
fn the_tv_follows_the_rate_an_app_gives() {
    let tv = Rc::new(Tv::default());
    let (_ui, mut s, player) = shell_on(&["yt"], tv.clone());
    planned(&mut s, true);
    assert_eq!(*tv.0.borrow(), [Some(Mode::new(1920, 1080, 50.0))]);
    assert!(player.try_iter().any(|c| matches!(c, PlayerCommand::Play)));
    assert!(s.revert_mode_at.is_none(), "while it plays");
    s.stream_stop(None, false);
    assert!(s.mode_switched && s.revert_mode_at.is_some());
}

/// A preview, for which the app gives no rate, must not blank the TV.
#[test]
fn the_tv_stays_as_it_is_without_a_rate() {
    let tv = Rc::new(Tv::default());
    let (_ui, mut s, player) = shell_on(&["yt"], tv.clone());
    planned(&mut s, false);
    assert!(tv.0.borrow().is_empty());
    assert!(player.try_iter().any(|c| matches!(c, PlayerCommand::Play)));
    s.stream_stop(None, false);
    assert!(s.revert_mode_at.is_none());
}

#[test]
fn a_full_storage_is_why_an_app_cannot_start() {
    let full = std::io::Error::from_raw_os_error(libc::ENOSPC);
    assert_eq!(
        start_failure("Files", &full),
        "Files couldn't start: the storage is full"
    );
    let missing = std::io::Error::from_raw_os_error(libc::ENOENT);
    assert_eq!(start_failure("Files", &missing), "Files couldn't start");
}
