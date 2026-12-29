//! App Store, run headless (no shell, no network): the repository's
//! policy/store.toml, the official matte-repo.toml read from disk, and what
//! it does on OK. Headless, it says what it would do and never downloads.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// Run `script` after reading the official repository file, and shoot
/// the screen: the picture and what the app logged.
fn render(name: &str, script: &str) -> (PathBuf, String) {
    render_index(name, &repo_root().join("matte-repo.toml"), script)
}

fn render_index(name: &str, index: &Path, script: &str) -> (PathBuf, String) {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("store-render")
        .join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("shot.png");
    let repo = repo_root();
    let run = Command::new(env!("CARGO_BIN_EXE_matte-store"))
        .args(["--headless", "--data", &dir.join("data").to_string_lossy()])
        .args([
            "--script",
            &format!("index:{} {script} shot:{}", index.display(), out.display()),
        ])
        .env("MATTE_POLICY_DIR", repo.join("policy"))
        .env("MATTE_APPS_DIR", repo.join("src/apps"))
        .output()
        .expect("run matte-store");
    let log = String::from_utf8_lossy(&run.stderr).into_owned();
    assert!(run.status.success(), "{log}");
    (out, log)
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

/// The middle of the first card's tile, and of the page's first button.
const CARD_1: (u32, u32) = (96 + 201, 54 + 190 + 113);
const BUTTON_1: (u32, u32) = (96 + 560 + 64 + 12, 54 + 80 + 315 - 36);
const WHITE: [u8; 3] = [0xFF, 0xFF, 0xFF];

#[test]
fn lists_the_official_repositorys_apps() {
    let (p, log) = render("grid", "");
    assert_eq!(pixel(&p, 10, 10), [0x0E, 0x0D, 0x0C], "ground");
    assert_eq!(
        pixel(&p, CARD_1.0, CARD_1.1),
        [0x6B, 0x4F, 0xC8],
        "Jellyfin's tile, in its colour"
    );
    assert!(!log.contains("skipped"), "{log}");
}

#[test]
fn installs_the_latest_release() {
    // No release known yet: the page looks for it, and offers Install
    // all the same; pressed, it waits for the release, then asks for it.
    let (p, log) = render("looking", "ok");
    assert!(
        log.contains("store: looking up dev.dimmarr.jellyfin"),
        "{log}"
    );
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Install focused");
    let asked = |log: &str| log.lines().any(|l| l.ends_with("store: Install dev.dimmarr.jellyfin"));
    let (_, log) = render("waiting", "ok ok");
    assert!(
        log.contains("store: Install dev.dimmarr.jellyfin once its latest release is known"),
        "{log}"
    );
    assert!(!asked(&log), "{log}");
    let (_, log) = render("found", "ok ok release:dev.dimmarr.jellyfin@0.1.0");
    assert!(asked(&log), "asked for once found: {log}");

    let (p, _) = render("page", "release:dev.dimmarr.jellyfin@0.1.0 ok");
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Install focused");
    let (_, log) = render("install", "release:dev.dimmarr.jellyfin@0.1.0 ok ok");
    assert!(log.contains("store: Install dev.dimmarr.jellyfin"), "{log}");
}

/// An entry that is wrong (no OCI repository): listed all the same, its
/// page says why instead of offering Install, and nothing is looked up.
#[test]
fn shows_an_app_that_cant_be_installed() {
    let official = std::fs::read_to_string(repo_root().join("matte-repo.toml")).unwrap();
    let wrong = official.replace("oci = \"ghcr.io/ghadisaab/encore\"\n", "");
    assert_ne!(wrong, official, "Encore's oci line");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-render-wrong");
    std::fs::create_dir_all(&dir).unwrap();
    let index = dir.join("matte-repo.toml");
    std::fs::write(&index, wrong).unwrap();
    let (p, log) = render_index("unavailable", &index, "right ok ok");
    assert!(!log.contains("looking up dev.ghadisaab.encore"), "{log}");
    assert!(!log.contains("store: Install"), "{log}");
    assert_ne!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "no Install");
}

/// Published for other architectures only: its page says so instead of
/// offering Install, and an Install pressed before that was known ends.
#[test]
fn an_app_for_other_boxes_isnt_offered() {
    let id = "dev.dimmarr.jellyfin";
    let (p, log) = render("other-box", &format!("other-box:{id} ok ok"));
    assert!(!log.contains("store: Install"), "{log}");
    assert_ne!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "no Install");
    let (p, log) = render("other-box-waiting", &format!("ok ok other-box:{id}"));
    assert!(
        log.contains(&format!(
            "store: Install {id} once its latest release is known"
        )),
        "{log}"
    );
    let asked = format!("store: Install {id}");
    assert!(!log.lines().any(|l| l.ends_with(&asked)), "{log}");
    assert_ne!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "gone");
}

#[test]
fn opens_updates_or_removes_an_installed_app() {
    // Installed: Open first, focused, so OK opens it.
    let current = "installed:dev.dimmarr.jellyfin@0.1.0 release:dev.dimmarr.jellyfin@0.1.0 ok";
    let (p, log) = render("open", &format!("{current} ok"));
    assert!(log.contains("store: Open dev.dimmarr.jellyfin"), "{log}");
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Open focused");

    // A newer release: Open, Update, then the ⋯.
    let (_, log) = render(
        "update",
        "installed:dev.dimmarr.jellyfin@0.0.1 release:dev.dimmarr.jellyfin@0.1.0 ok right ok",
    );
    assert!(log.contains("store: Update dev.dimmarr.jellyfin"), "{log}");

    // Removing is in the ⋯: a dialog with Cancel focused first.
    let (p, log) = render("remove-asked", &format!("{current} right ok"));
    assert!(!log.contains("store: Remove"), "{log}");
    assert_eq!(
        pixel(&p, 960 - 380 + 56 + 12, 540 + 170 - 56 - 36),
        WHITE,
        "Cancel focused"
    );
    let (_, log) = render("remove-cancelled", &format!("{current} right ok ok"));
    assert!(!log.contains("store: Remove"), "{log}");
    let (_, log) = render("remove", &format!("{current} right ok right ok"));
    assert!(log.contains("store: Remove dev.dimmarr.jellyfin"), "{log}");
}

#[test]
fn adds_a_repository() {
    // The gear, right of the search bar, opens the store's settings.
    let (p, _) = render("gear", "up right");
    assert_eq!(pixel(&p, GEAR.0, GEAR.1), WHITE, "gear focused");
    let (p, _) = render("repositories", "up right ok");
    assert_eq!(
        pixel(&p, 96 + 650, 54 + 230 + 48),
        WHITE,
        "the first row focused"
    );
    let (_, log) = render("add", "up right ok typed:DimMarr/tvos-jellyfin");
    assert!(
        log.contains("store: adding repository DimMarr/tvos-jellyfin"),
        "{log}"
    );
    let (_, log) = render("add-bad", "up right ok typed:not-a-repository");
    assert!(!log.contains("store: adding repository"), "{log}");
    let (_, log) = render("add-twice", "up right ok typed:RichardDorian/tvos");
    assert!(
        !log.contains("store: adding repository"),
        "already there: {log}"
    );
}

/// Inside the search bar, top right, clear of its text.
const SEARCH_BAR: (u32, u32) = (1920 - 96 - 72 - 24 - 40, 54 + 38 + 36);
/// The middle of the gear, right of the search bar.
const GEAR: (u32, u32) = (1920 - 96 - 36 + 20, 54 + 38 + 36);

#[test]
fn searches_every_repository() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-render");
    std::fs::create_dir_all(&dir).unwrap();
    let index = dir.join("search.toml");
    let key = r#"keys = [{ id = "k", pem = """
-----BEGIN PUBLIC KEY-----
x
-----END PUBLIC KEY-----
""" }]"#;
    std::fs::write(
        &index,
        format!(
            r##"format = 2
name = "Two"
[[apps]]
id = "org.example.player"
oci = "ghcr.io/example/player"
name = "Player"
summary = "Plays things"
color = "#C0392B"
categories = ["video"]
{key}
[[apps]]
id = "org.example.radio"
oci = "ghcr.io/example/radio"
name = "Radio"
summary = "Music from the air"
color = "#1DB954"
categories = ["music"]
{key}
"##
        ),
    )
    .unwrap();
    let render = |name, script| render_index(name, &index, script);

    // Up from the first row: the search bar.
    let (p, _) = render("search-bar", "up");
    assert_eq!(pixel(&p, SEARCH_BAR.0, SEARCH_BAR.1), WHITE, "bar focused");

    // Found by its category: Radio alone, first, focused.
    let (p, log) = render("search-grid", "search:music");
    assert!(log.contains("store: search \"music\""), "{log}");
    assert_eq!(
        pixel(&p, CARD_1.0 - 120, CARD_1.1),
        [0x1D, 0xB9, 0x54],
        "Radio's tile first"
    );
    let (_, log) = render("search", "search:music ok");
    assert!(
        log.contains("store: looking up org.example.radio"),
        "its page opens: {log}"
    );

    // Nothing matches: the bar keeps the focus; Back shows every app.
    let (p, _) = render("search-none", "search:no+such+app");
    assert_eq!(pixel(&p, SEARCH_BAR.0, SEARCH_BAR.1), WHITE, "bar focused");
    let (p, _) = render("search-back", "search:music back");
    assert_eq!(
        pixel(&p, CARD_1.0 - 120, CARD_1.1),
        [0xC0, 0x39, 0x2B],
        "Player first again"
    );
}

/// A format 2 repository: a sandboxed app, its permissions on its page,
/// and installing it (through appd, which headless runs never reach).
#[test]
fn offers_a_sandboxed_app() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("store-render");
    std::fs::create_dir_all(&dir).unwrap();
    let index = dir.join("format-2.toml");
    std::fs::write(
        &index,
        r##"format = 2
name = "Sandboxed"
[[apps]]
id = "org.example.player"
oci = "ghcr.io/example/player"
name = "Player"
summary = "Plays things"
color = "#C0392B"
keys = [{ id = "k", pem = """
-----BEGIN PUBLIC KEY-----
x
-----END PUBLIC KEY-----
""" }]
"##,
    )
    .unwrap();
    let (p, log) = render_index("oci-grid", &index, "");
    assert!(!log.contains("skipped"), "{log}");
    assert_eq!(
        pixel(&p, CARD_1.0 - 120, CARD_1.1),
        [0xC0, 0x39, 0x2B],
        "its tile"
    );
    let (p, _) = render_index(
        "oci-page",
        &index,
        "oci-release:org.example.player@1.2.0 ok",
    );
    assert_eq!(pixel(&p, BUTTON_1.0, BUTTON_1.1), WHITE, "Install focused");
    let (_, log) = render_index(
        "oci-install",
        &index,
        "oci-release:org.example.player@1.2.0 ok ok",
    );
    assert!(log.contains("store: Install org.example.player"), "{log}");
}
