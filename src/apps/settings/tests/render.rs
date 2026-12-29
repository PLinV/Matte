//! Settings, run headless (no shell), with a simulated TV.

use std::path::{Path, PathBuf};
use std::process::Command;

fn render(name: &str, script: &str) -> PathBuf {
    render_with(name, script, &[])
}

fn render_with(name: &str, script: &str, env: &[(&str, &Path)]) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join(format!("{name}.png"));
    // Factory settings every run.
    let _ = std::fs::remove_dir_all(dir.join(format!("data-{name}")));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let status = Command::new(env!("CARGO_BIN_EXE_matte-settings"))
        .args([
            "--headless",
            "--data",
            &dir.join("app-data").to_string_lossy(),
        ])
        .args(["--script", &format!("{script} shot:{}", out.display())])
        .env("MATTE_POLICY_DIR", repo.join("policy"))
        .env("MATTE_DATA_DIR", dir.join(format!("data-{name}")))
        .env("MATTE_ZONEINFO", dir.join("zoneinfo"))
        .envs(env.iter().copied())
        .status()
        .expect("run matte-settings");
    assert!(status.success());
    out
}

fn pixel(png_path: &Path, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * 1920 + x) * 3) as usize;
    let buf = pixels(png_path);
    [buf[i], buf[i + 1], buf[i + 2]]
}

/// The picture's pixels, row by row.
fn pixels(png_path: &Path) -> Vec<u8> {
    let decoder = png::Decoder::new(std::fs::File::open(png_path).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    buf
}

#[test]
fn settings_focused_row_is_white() {
    let p = render("display", "down down");
    // Third row (Match content frame rate), focused: white fill. Rows
    // show their descriptions whether focused or not, so the rows above it
    // are taller.
    // (Right of its description, which ends before x = 1300.)
    assert_eq!(pixel(&p, 1450, 437), [0xFF, 0xFF, 0xFF]);
    // Idle rows keep surface-2.
    assert_eq!(pixel(&p, 1200, 288), [0x21, 0x1F, 0x1D]);
}

#[test]
fn an_uninstalled_apps_page_goes_back_to_the_list() {
    // System > Apps > Movies, the first one.
    let page = "tv apps-demo left down down down down down down right \
                down down down down ok ok";
    let same = |a: &Path, b: &Path| std::fs::read(a).unwrap() == std::fs::read(b).unwrap();
    let open = render("app-page", page);
    let list = render("app-back", &format!("{page} back"));
    let gone = render(
        "app-uninstalled",
        &format!("{page} uninstalled-demo:org.example.movies wait:400"),
    );
    assert!(!same(&open, &list), "the app's page was open");
    assert!(same(&gone, &list), "back on the list, as Back would");
    // Another app's page stays open. Down to its Storage rows: the sizes are
    // measured on a thread, and may come after the picture.
    let above_storage = |p: &Path| pixels(p)[..780 * 1920 * 3].to_vec();
    let other = render("app-other", &format!("{page} uninstalled-demo:other wait:400"));
    assert!(above_storage(&other) == above_storage(&open));
}

#[test]
fn storage_shows_what_is_used_on_the_summary_bar() {
    // One internal disk (vda), its partition mounted at / (any machine's
    // root answers statvfs), standing in for the system's sysfs.
    use std::os::unix::fs::symlink;
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render/storage-root");
    let _ = std::fs::remove_dir_all(&root);
    let disk = root.join("devices/vda");
    let part = disk.join("vda1");
    let class = root.join("sys/class/block");
    let devnos = root.join("sys/dev/block");
    for d in [&part, &class, &devnos] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(disk.join("size"), "2000\n").unwrap();
    std::fs::write(disk.join("removable"), "0\n").unwrap();
    std::fs::write(part.join("size"), "1000\n").unwrap();
    std::fs::write(part.join("partition"), "1\n").unwrap();
    symlink(&disk, class.join("vda")).unwrap();
    symlink(&part, class.join("vda1")).unwrap();
    symlink(&part, devnos.join("254:1")).unwrap();
    std::fs::write(
        root.join("mountinfo"),
        "20 1 254:1 / / ro,relatime - erofs /dev/vda1 ro\n",
    )
    .unwrap();

    // The drives are read off the UI thread: the summary comes with a
    // frame after the page's first.
    let first = root.join("first.png");
    let p = render_with(
        "storage",
        &format!("open:settings:storage shot:{} wait:500", first.display()),
        &[("MATTE_STORAGE_ROOT", &root)],
    );
    // The summary card, and the start of its bar in Used's grey
    // (Theme.text-2): only the read-only system is mounted, nothing free.
    assert_eq!(pixel(&p, 1200, 220), [0x21, 0x1F, 0x1D]);
    assert_eq!(pixel(&p, 762, 308), [0xB4, 0xAD, 0xA3]);
}

#[test]
fn focus_stays_on_its_row_when_devices_appear() {
    // On General > Keyboard, on a keyboard's row, another keyboard shows
    // up above it: OK still opens that keyboard's layouts.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    std::fs::create_dir_all(&dir).unwrap();
    let keyboard = |key: &str, name: &str| {
        format!(r#"{{"key":"{key}","name":"{name}","kind":"keyboard","bus":"usb"}}"#)
    };
    let event = |name: &str, devices: &[String]| {
        let path = dir.join(name);
        std::fs::write(
            &path,
            format!(
                r#"{{"type":"system","news":"input-devices","devices":[{}]}}"#,
                devices.join(",")
            ),
        )
        .unwrap();
        path
    };
    let one = event("keyboards-1.json", &[keyboard("kb-b", "Keyboard B")]);
    let two = event(
        "keyboards-2.json",
        &[keyboard("kb-a", "Keyboard A"), keyboard("kb-b", "Keyboard B")],
    );
    // General (after Picture ... Bluetooth) > Keyboard (after Language &
    // region): the layout, then Keyboard B.
    render(
        "devices",
        &format!(
            "left down down down down down right down ok event:{} down event:{} ok down ok",
            one.display(),
            two.display()
        ),
    );
    let saved = std::fs::read_to_string(dir.join("data-devices/settings.toml")).unwrap();
    assert!(saved.contains("kb-b = \"french\""), "{saved}");
}

#[test]
fn the_time_server_is_in_date_and_times_advanced_page() {
    // General > Date & time's last row opens Advanced, with one row:
    // focused, white.
    let keys = "net-demo left down down down down down right down down ok down down";
    let p = render("advanced", &format!("{keys} ok"));
    assert_eq!(pixel(&p, 1200, 250), [0xFF, 0xFF, 0xFF], "Time server");
    let closed = render("advanced-closed", &format!("{keys} ok back"));
    let before = render("advanced-before", keys);
    assert_eq!(
        std::fs::read(closed).unwrap(),
        std::fs::read(before).unwrap(),
        "Back: its row again"
    );
}

/// The time zone data the renders read: a few zones, the United States
/// with two of them. Written by every test that needs it, the same each
/// time.
fn zoneinfo() -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    std::fs::create_dir_all(dir.join("zoneinfo")).unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.join("zoneinfo").join(name);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            let tmp = path.with_extension(format!("{}", std::process::id()));
            std::fs::write(&tmp, text).unwrap();
            std::fs::rename(tmp, path).unwrap();
        }
    };
    write(
        "zone.tab",
        "JP\t+0\tAsia/Tokyo\nDE\t+0\tEurope/Berlin\nFR\t+0\tEurope/Paris\nGB\t+0\tEurope/London\nUS\t+0\tAmerica/New_York\tEastern (most areas)\nUS\t+0\tAmerica/Chicago\tCentral (most areas)\n",
    );
    write(
        "iso3166.tab",
        "JP\tJapan\nDE\tGermany\nFR\tFrance\nGB\tBritain (UK)\nUS\tUnited States\n",
    );
    dir
}

#[test]
fn a_time_zone_is_chosen_by_region_and_city() {
    let dir = zoneinfo();
    // General > Date & time (after Language & region, Keyboard) > Time
    // zone > Europe (after UTC, America, Asia) > Paris (after Berlin,
    // London): General again.
    let general = "net-demo left down down down down down right down down ok";
    render("zone", &format!("{general} ok down down down ok down down ok"));
    let saved = std::fs::read_to_string(dir.join("data-zone/settings.toml")).unwrap();
    assert!(saved.contains("time_zone = \"Europe/Paris\""), "{saved}");
    // Opened again, the pages start on it (Europe); UTC is the first of
    // them.
    render(
        "zone-utc",
        &format!("{general} ok down down down ok down down ok ok ok up up up ok"),
    );
    let saved = std::fs::read_to_string(dir.join("data-zone-utc/settings.toml")).unwrap();
    assert!(!saved.contains("time_zone"), "{saved}");
}

#[test]
fn the_box_is_named_from_system() {
    let dir = zoneinfo();
    // System > Name (its first row) > Kitchen TV (after Television, Living
    // room TV, Bedroom TV).
    let system = "net-demo left down down down down down down right";
    render("name", &format!("{system} ok down down down ok"));
    let saved = std::fs::read_to_string(dir.join("data-name/settings.toml")).unwrap();
    assert!(saved.contains("device_name = \"Kitchen TV\""), "{saved}");
    // Television again: the default, nothing saved.
    render("name-default", &format!("{system} ok down down down ok ok up up up ok"));
    let saved = std::fs::read_to_string(dir.join("data-name-default/settings.toml")).unwrap();
    assert!(!saved.contains("device_name"), "{saved}");
    // Setup asks it after Language and Location (Britain, after the
    // United States): the names, no Continue. One chosen, setup goes on
    // to Network.
    let chosen = render("name-setup", "open:settings:setup ok down ok down ok");
    let saved = std::fs::read_to_string(dir.join("data-name-setup/settings.toml")).unwrap();
    assert!(saved.contains("device_name = \"Living room TV\""), "{saved}");
    let next = render("name-setup-continue", "open:settings:setup ok down ok ok");
    assert_eq!(
        std::fs::read(chosen).unwrap(),
        std::fs::read(next).unwrap(),
        "a name chosen: the Network step"
    );
}

#[test]
fn setup_lists_the_languages_on_its_first_step() {
    let dir = zoneinfo();
    // English, Deutsch, Français: on English, in use; Deutsch chosen is
    // saved with its keyboard layout, and setup goes on to Location.
    render("language-de", "open:settings:setup down ok");
    let s = std::fs::read_to_string(dir.join("data-language-de/settings.toml")).unwrap();
    assert!(s.contains("language = \"de\""), "{s}");
    assert!(s.contains("keyboard_layout = \"german\""), "{s}");
}

#[test]
fn setup_infers_the_time_zone_and_keyboard_from_the_country() {
    let dir = zoneinfo();
    let saved = |name: &str| {
        std::fs::read_to_string(dir.join(format!("data-{name}/settings.toml"))).unwrap()
    };
    // Location (after Language) starts on the countries where
    // English is spoken most, no Continue: United States, then Britain.
    // Britain has one time zone: it is used, and setup goes on to Name.
    let gb = render("location-gb", "open:settings:setup ok down ok");
    let s = saved("location-gb");
    assert!(s.contains("country = \"GB\""), "{s}");
    assert!(s.contains("time_zone = \"Europe/London\""), "{s}");
    // The United States have two: their cities (Chicago, New York), then
    // Name.
    let us = render("location-us", "open:settings:setup ok ok down ok");
    assert_eq!(
        std::fs::read(gb).unwrap(),
        std::fs::read(us).unwrap(),
        "a country chosen, or its city: the Name step"
    );
    let s = saved("location-us");
    assert!(s.contains("country = \"US\""), "{s}");
    assert!(s.contains("time_zone = \"America/New_York\""), "{s}");
    assert!(s.contains("keyboard_layout = \"us\""), "{s}");
    // France, among all countries (Britain (UK), France...): the French
    // keyboard layout, as keyboards sold there have.
    render("location-fr", "open:settings:setup ok down down down ok");
    let s = saved("location-fr");
    assert!(s.contains("time_zone = \"Europe/Paris\""), "{s}");
    assert!(s.contains("keyboard_layout = \"french\""), "{s}");
}

#[test]
fn refresh_rate_multiples_need_frame_rate_matching() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    // Picture > Advanced (the last row) > Prefer refresh rate multiples
    // (after Resolution and Refresh rate), on by default: OK turns it off.
    let advanced = "down down down down down ok down down";
    render("multiples", &format!("open:settings:display {advanced} ok"));
    let saved = std::fs::read_to_string(dir.join("data-multiples/settings.toml")).unwrap();
    assert!(saved.contains("prefer_refresh_multiples = false"), "{saved}");
    // Match content frame rate (after HDR and Tone mapping) Off (Always,
    // Seamless only, Off): OK on it does nothing, it stays on.
    render(
        "multiples-off",
        &format!("open:settings:display down down ok down down ok {advanced} ok"),
    );
    let saved = std::fs::read_to_string(dir.join("data-multiples-off/settings.toml")).unwrap();
    assert!(saved.contains("match_frame_rate = \"off\""), "{saved}");
    assert!(
        saved.contains("prefer_refresh_multiples = true"),
        "{saved}"
    );
}

#[test]
fn the_debug_bridge_switch() {
    // System > Developer, where bridged runs (`settings:diagnostics`
    // still opens it): the bridge's page, where OK on the switch turns it
    // off.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    render(
        "bridge",
        "net-demo bridge-demo open:settings:diagnostics down down down ok ok",
    );
    let saved = std::fs::read_to_string(dir.join("data-bridge/settings.toml")).unwrap();
    assert!(saved.contains("debug_bridge = false"), "{saved}");
}

#[test]
fn batteries_are_listed_without_bluetooth() {
    // Bluetooth > Remotes & controllers without btd: the batteries still
    // show.
    let keys = "left down down down down right down ok";
    let with = render("batteries", &format!("battery-demo {keys}"));
    let without = render("no-batteries", keys);
    assert_ne!(
        std::fs::read(with).unwrap(),
        std::fs::read(without).unwrap()
    );
}

/// The Subtitles page's sample takes what is chosen (decision 0050): Extra
/// large, Yellow, Black box.
#[test]
fn the_subtitle_sample_shows_the_chosen_style() {
    let p = render(
        "subtitles",
        "open:settings:subtitles ok down down ok down ok down ok down ok down down down ok wait:300",
    );
    let decoder = png::Decoder::new(std::fs::File::open(&p).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    reader.next_frame(&mut buf).unwrap();
    // The sample's band, above Size.
    let (mut yellow, mut black) = (0, 0);
    for y in 250..480u32 {
        for x in 720..1800u32 {
            let i = ((y * 1920 + x) * 3) as usize;
            let (r, g, b) = (buf[i], buf[i + 1], buf[i + 2]);
            yellow += (r > 220 && g > 190 && b < 100) as u32;
            black += (r < 10 && g < 10 && b < 10) as u32;
        }
    }
    assert!(yellow > 2000, "yellow text: {yellow} px");
    assert!(black > 20000, "a black box: {black} px");
}

#[test]
fn a_search_result_opens_its_page_on_its_row() {
    // The third result for "refresh" is on Picture > Advanced (Prefer
    // refresh rate multiples, its third row): OK opens that page, focus on
    // it (a focused row is white).
    let p = render("search", "tv search:refresh down down ok");
    assert_eq!(pixel(&p, 1450, 557), [0xFF, 0xFF, 0xFF], "on its row");
}
