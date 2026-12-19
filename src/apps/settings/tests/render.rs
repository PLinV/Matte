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
    let decoder = png::Decoder::new(std::fs::File::open(png_path).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((info.width, info.height), (1920, 1080));
    let i = ((y * info.width + x) * 3) as usize;
    [buf[i], buf[i + 1], buf[i + 2]]
}

#[test]
fn settings_focused_row_is_white() {
    let p = render("display", "down down");
    // Third row (HDR, under the VIDEO header), focused: white fill. Rows
    // show their descriptions whether focused or not, so the rows above it
    // are taller.
    // (Right of its description, which ends before x = 1300.)
    assert_eq!(pixel(&p, 1450, 580), [0xFF, 0xFF, 0xFF]);
    // Idle rows keep surface-2.
    assert_eq!(pixel(&p, 1200, 288), [0x21, 0x1F, 0x1D]);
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
    // On Keyboard layout (the last row of Remotes & devices), a remote
    // shows up in the list above it: OK still opens the layouts.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    std::fs::create_dir_all(&dir).unwrap();
    let event = dir.join("devices.json");
    std::fs::write(
        &event,
        r#"{"type":"system","news":"input-devices","devices":[{"name":"Remote","kind":"remote","bus":"bluetooth"},{"name":"Keyboard","kind":"keyboard","bus":"usb"}]}"#,
    )
    .unwrap();
    let downs = vec!["down"; 30].join(" ");
    render(
        "devices",
        &format!(
            "tv left down down right {downs} event:{} ok down ok",
            event.display()
        ),
    );
    let saved = std::fs::read_to_string(dir.join("data-devices/settings.toml")).unwrap();
    assert!(saved.contains("keyboard_layout = \"french\""), "{saved}");
}

#[test]
fn the_time_server_is_in_systems_advanced_page() {
    // System's last row opens Advanced, with one row: focused, white.
    let keys = format!(
        "net-demo left down down down down down down right{}",
        " down".repeat(12)
    );
    let p = render("advanced", &format!("{keys} ok"));
    assert_eq!(pixel(&p, 1200, 250), [0xFF, 0xFF, 0xFF], "Time server");
    let closed = render("advanced-closed", &format!("{keys} ok back"));
    let before = render("advanced-before", &keys);
    assert_eq!(
        std::fs::read(closed).unwrap(),
        std::fs::read(before).unwrap(),
        "Back: its row again"
    );
}

#[test]
fn a_time_zone_is_chosen_by_region_and_city() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    std::fs::create_dir_all(dir.join("zoneinfo")).unwrap();
    std::fs::write(
        dir.join("zoneinfo/zone.tab"),
        "JP\t+0\tAsia/Tokyo\nDE\t+0\tEurope/Berlin\nFR\t+0\tEurope/Paris\nGB\t+0\tEurope/London\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("zoneinfo/iso3166.tab"),
        "JP\tJapan\nDE\tGermany\nFR\tFrance\nGB\tBritain (UK)\n",
    )
    .unwrap();
    // System > Time zone (after Name, Version, Kernel, Uptime) > Europe
    // (after UTC, Asia) > Paris (after Berlin, London): System again.
    let system = "net-demo left down down down down down down right down down down down";
    render("zone", &format!("{system} ok down down ok down down ok"));
    let saved = std::fs::read_to_string(dir.join("data-zone/settings.toml")).unwrap();
    assert!(saved.contains("time_zone = \"Europe/Paris\""), "{saved}");
    // Opened again, the pages start on it; UTC is the first of them.
    render(
        "zone-utc",
        &format!("{system} ok down down ok down down ok ok ok ok ok up up ok"),
    );
    let saved = std::fs::read_to_string(dir.join("data-zone-utc/settings.toml")).unwrap();
    assert!(!saved.contains("time_zone"), "{saved}");
}

#[test]
fn the_box_is_named_from_system() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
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
    // Setup asks it after Welcome and Keyboard: Continue, then the names.
    // One chosen, setup goes on to Network as Continue does.
    let chosen = render("name-setup", "open:settings:setup ok ok down down ok");
    let saved = std::fs::read_to_string(dir.join("data-name-setup/settings.toml")).unwrap();
    assert!(saved.contains("device_name = \"Living room TV\""), "{saved}");
    let next = render("name-setup-continue", "open:settings:setup ok ok ok");
    assert_eq!(
        std::fs::read(chosen).unwrap(),
        std::fs::read(next).unwrap(),
        "a name chosen: the Network step"
    );
}

#[test]
fn refresh_rate_multiples_need_frame_rate_matching() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("settings-render");
    // Display > Advanced (the last row), after Tone mapping.
    let advanced = "down down down down down down down down down down ok down";
    render("multiples", &format!("open:settings:display {advanced} ok"));
    let saved = std::fs::read_to_string(dir.join("data-multiples/settings.toml")).unwrap();
    assert!(saved.contains("prefer_refresh_multiples = true"), "{saved}");
    // Match content frame rate (after Resolution, Refresh rate and HDR)
    // Off (Always, Seamless only, Off): OK on it does nothing.
    render(
        "multiples-off",
        &format!("open:settings:display down down down ok down down ok {advanced} ok"),
    );
    let saved = std::fs::read_to_string(dir.join("data-multiples-off/settings.toml")).unwrap();
    assert!(saved.contains("match_frame_rate = \"off\""), "{saved}");
    assert!(
        saved.contains("prefer_refresh_multiples = false"),
        "{saved}"
    );
}

#[test]
fn the_debug_bridge_switch() {
    // System > Diagnostics, where bridged runs (`settings:diagnostics`
    // opens it): the bridge's page, where OK on the switch turns it off.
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
    // Remotes & devices without btd: the batteries still show.
    let with = render("batteries", "battery-demo left down down right");
    let without = render("no-batteries", "left down down right");
    assert_ne!(
        std::fs::read(with).unwrap(),
        std::fs::read(without).unwrap()
    );
}

/// The Accessibility page's subtitle sample takes what is chosen (decision
/// 0050): Extra large, Yellow, Black box.
#[test]
fn the_subtitle_sample_shows_the_chosen_style() {
    let p = render(
        "subtitles",
        "open:settings:accessibility ok down down ok down ok down ok down ok down down down ok wait:300",
    );
    let decoder = png::Decoder::new(std::fs::File::open(&p).unwrap());
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size()];
    reader.next_frame(&mut buf).unwrap();
    // The sample's band, under the SUBTITLES header.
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
    // The third result for "refresh" is on Display > Advanced: OK opens
    // that page, focus on it (a focused row is white).
    let p = render("search", "tv search:refresh down down ok");
    assert_eq!(pixel(&p, 1450, 395), [0xFF, 0xFF, 0xFF], "on its row");
}
