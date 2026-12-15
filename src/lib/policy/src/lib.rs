//! Policy: what the box supports, loaded from TOML files and validated.
//!
//! Policy lives in `/etc/matte/policy` on the box (read-only root) and in the
//! repository's `policy/` directory in desktop mode (`$MATTE_POLICY_DIR`).
//! A policy file that fails to parse or validate is a hard error: the service
//! that needs it refuses to start rather than guessing.

use serde::Deserialize;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use matte_ipc::Action;

mod apps;
mod audio;
mod bluetooth;
mod display;
mod keymaps;
mod live;
mod storage;
mod text;
mod time;
mod video;

pub use apps::*;
pub use audio::*;
pub use bluetooth::*;
pub use display::*;
pub use keymaps::*;
pub use live::*;
pub use storage::*;
pub use text::*;
pub use time::*;
pub use video::*;

#[derive(Debug)]
pub struct PolicyError {
    pub file: PathBuf,
    pub message: String,
}

impl fmt::Display for PolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.message)
    }
}

impl std::error::Error for PolicyError {}

type Result<T> = std::result::Result<T, PolicyError>;

pub fn policy_dir() -> PathBuf {
    std::env::var_os("MATTE_POLICY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/etc/matte/policy"))
}

fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T> {
    let text = std::fs::read_to_string(path).map_err(|e| PolicyError {
        file: path.into(),
        message: e.to_string(),
    })?;
    parse(path, &text)
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path, text: &str) -> Result<T> {
    toml::from_str(text).map_err(|e| PolicyError {
        file: path.into(),
        message: e.to_string(),
    })
}

fn invalid(path: &Path, message: impl Into<String>) -> PolicyError {
    PolicyError {
        file: path.into(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo_policy() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy")
    }

    #[test]
    fn live_policy_from_the_repository_and_its_limits() {
        let p = LivePolicy::load_from(&repo_policy().join("live.toml")).unwrap();
        let t = &p.timeshift;
        assert_eq!(t.store, TimeshiftStore::Ram);
        assert_eq!(*t, TimeshiftPolicy::default());
        // 512 MiB at most, a quarter of what is free.
        assert_eq!(t.ram_bytes(8 << 30), Some(512 << 20));
        assert_eq!(t.ram_bytes(1 << 30), Some(256 << 20));
        assert_eq!(t.ram_bytes(32 << 20), None, "too little");
        // 8 GiB at most, 2 GiB left free.
        assert_eq!(t.disk_bytes(100 << 30), Some(8192 << 20));
        assert_eq!(t.disk_bytes(3 << 30), Some(1 << 30));
        assert_eq!(t.disk_bytes(2 << 30), None);
        let p = LivePolicy::parse(
            Path::new("live.toml"),
            "[timeshift]\nstore = \"disk\"\nmax_minutes = 60\nmax_ram_mb = 1\n\
             max_ram_share = 0.1\ndisk_dir = \"/mnt/ssd/ts\"\nmax_disk_mb = 1\nmin_free_mb = 1\n",
        )
        .unwrap();
        assert_eq!(p.timeshift.store, TimeshiftStore::Disk);
        for bad in [
            "[timeshift]\nstore = \"tape\"",
            "[timeshift]\nstore = \"ram\"\nmax_minutes = 0\nmax_ram_mb = 1\nmax_ram_share = 0.1\ndisk_dir = \"/d\"\nmax_disk_mb = 1\nmin_free_mb = 1\n",
            "[timeshift]\nstore = \"ram\"\nmax_minutes = 5\nmax_ram_mb = 1\nmax_ram_share = 0.1\ndisk_dir = \"d\"\nmax_disk_mb = 1\nmin_free_mb = 1\n",
        ] {
            assert!(LivePolicy::parse(Path::new("live.toml"), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn store_from_the_repository() {
        let s = StorePolicy::load_from(&repo_policy().join("store.toml")).unwrap();
        assert_eq!(s.repositories, vec!["RichardDorian/tvos".to_string()]);
    }

    #[test]
    fn time_policies_from_the_repository() {
        let qemu = "../external/board/qemu/rootfs-overlay/etc/matte/policy/time.toml";
        for f in ["time.toml", qemu] {
            let p = TimePolicy::load_from(&repo_policy().join(f)).unwrap();
            assert!(p.servers.contains(&"time.cloudflare.com".to_string()));
        }
    }

    #[test]
    fn bluetooth_policy_from_the_repository() {
        let p = BluetoothPolicy::load_from(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/bluetooth.toml"),
        )
        .unwrap();
        assert_eq!(
            p.auto_codec(&["SBC".into(), "AAC".into(), "aptX".into()])
                .map(String::as_str),
            Some("aptX")
        );
        assert_eq!(
            p.auto_codec(&["SBC".into(), "FastStream".into()])
                .map(String::as_str),
            Some("SBC"),
            "FastStream only by choice"
        );
        let all: Vec<String> = BT_CODECS.iter().map(|c| c.to_string()).collect();
        let args = p.bluealsa_args(true, &all).join(" ");
        assert!(args.starts_with("-p a2dp-source -p hfp-ag "), "{args}");
        assert!(
            args.contains("-c LDAC")
                && args.contains("-c aptX-HD")
                && args.contains("--ldac-abr --ldac-quality=high"),
            "{args}"
        );
        assert!(!args.contains("Opus"), "{args}");
        // A bluealsa built with SBC only: no codec flag at all.
        assert_eq!(
            p.bluealsa_args(true, &["SBC".into()]),
            vec!["-p", "a2dp-source", "-p", "hfp-ag"]
        );
        let path = std::env::temp_dir().join(format!("bt-policy-{}.toml", std::process::id()));
        std::fs::write(
            &path,
            "codecs = [\"MP3\"]\nldac_quality = \"high\"\nprofiles = [\"a2dp-source\"]\n",
        )
        .unwrap();
        assert!(BluetoothPolicy::load_from(&path).is_err(), "unknown codec");
        std::fs::write(
            &path,
            "codecs = [\"AAC\"]\nldac_quality = \"high\"\nprofiles = [\"a2dp-source\"]\n",
        )
        .unwrap();
        let p = BluetoothPolicy::load_from(&path).unwrap();
        assert_eq!(p.codecs, vec!["AAC", "SBC"]);
        assert_eq!(p.bluealsa_args(false, &all), vec!["-c", "AAC"]);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn volume_is_even_in_decibels() {
        let v = AudioPolicy::load_from(&repo_policy().join("audio-formats.toml"))
            .unwrap()
            .volume;
        let db = |p| 20.0 * v.gain(p).log10();
        assert_eq!(v.gain(100), 1.0);
        assert_eq!(v.gain(0), 0.0);
        assert!((db(1) + v.range_db).abs() < 0.01);
        // Every step is the same number of dB.
        let step = db(55) - db(50);
        assert!((db(95) - db(90) - step).abs() < 0.01 && (db(10) - db(5) - step).abs() < 0.01);
        assert_eq!(v.step(98, 1), 100);
        assert_eq!(v.step(3, -1), 0);
        assert_eq!(v.initial(matte_ipc::OutputKind::Hdmi), 100);
    }

    #[test]
    fn shipped_policy_files_are_valid() {
        let dir = repo_policy();
        DisplayPolicy::load_from(&dir.join("display-modes.toml")).unwrap();
        AudioPolicy::load_from(&dir.join("audio-formats.toml")).unwrap();
        let display = DisplayPolicy::load_from(&dir.join("display-modes.toml")).unwrap();
        // An external TV or monitor beats a laptop's own panel.
        assert!(display.output_rank("HDMI-A") < display.output_rank("eDP"));
        assert!(display.output_rank("DP") < display.output_rank("eDP"));
        assert_eq!(
            display.output_rank("Virtual"),
            None,
            "the VM output is only in the QEMU board's policy"
        );
        let storage = StoragePolicy::load_from(&dir.join("storage.toml")).unwrap();
        assert!(storage.read_only && storage.fs("vfat").is_some());
        assert!(storage.fs("udf").is_some() && storage.fs("iso9660").is_some());
        let evdev = Keymap::load_from(&dir.join("keymaps/evdev.toml")).unwrap();
        assert_eq!(evdev.lookup("KEY_UP"), Some(Action::Up));
        assert!(evdev.repeat.is_some());
        let text = TextMap::load_from(&dir.join("keymaps/text.toml")).unwrap();
        assert_eq!(text.lookup("KEY_A", false), Some('a'));
        assert_eq!(text.lookup("KEY_2", true), Some('@'));
        let cec = Keymap::load_from(&dir.join("keymaps/cec.toml")).unwrap();
        assert_eq!(cec.lookup("0D"), Some(Action::Back));
        let qemu = DisplayPolicy::load_from(
            &dir.join("../external/board/qemu/rootfs-overlay/etc/matte/policy/display-modes.toml"),
        )
        .unwrap();
        assert_eq!(qemu.ui[0].height, 1080);
        assert_eq!(qemu.output_rank("Virtual"), Some(0));
    }

    #[test]
    fn video_decoder_policies_from_the_repository() {
        let dir = repo_policy();
        let p = VideoDecoderPolicy::load_from(&dir.join("video-decoders.toml")).unwrap();
        assert!(p.v4l2_m2m.is_empty(), "the GPU's decoders, then the CPU");
        // A PC: HEVC isn't the CPU's by default, and the viewer may say
        // otherwise (issue #126).
        assert_eq!(p.no_software, vec!["hevc".to_string()]);
        assert!(p.viewer_sets_no_software);
        let board = |b: &str| {
            VideoDecoderPolicy::load_from(&dir.join(format!(
                "../external/board/{b}/rootfs-overlay/etc/matte/policy/video-decoders.toml"
            )))
            .unwrap()
        };
        let rpi3 = board("rpi3");
        assert_eq!(
            rpi3.v4l2_m2m,
            vec![M2mDecoder {
                codec: "h264".into(),
                max_width: 1920,
                max_height: 1088,
            }]
        );
        // The Pis: their list, fixed.
        for (name, pi) in [
            ("rpi3", rpi3),
            ("rpi4", board("rpi4")),
            ("rpi5", board("rpi5")),
        ] {
            assert_eq!(pi.no_software, vec!["hevc".to_string()], "{name}");
            assert!(!pi.viewer_sets_no_software, "{name}");
            let mine = ["h264".to_string()];
            assert_eq!(
                pi.no_software_in_effect(Some(&mine[..])),
                ["hevc"],
                "{name}"
            );
        }
        let mine = ["av1".to_string()];
        assert_eq!(p.no_software_in_effect(Some(&mine[..])), ["av1"]);
        assert_eq!(
            p.no_software_in_effect(Some(&[] as &[String])),
            [] as [&str; 0]
        );
        assert_eq!(p.no_software_in_effect(None), ["hevc"]);
        assert_eq!(codec_label("hevc"), "HEVC");
        assert_eq!(codec_label("mpeg2video"), "MPEG-2");
        assert_eq!(codec_label("prores"), "PRORES");
        let path = Path::new("video-decoders.toml");
        let ok = "no_software = []\nviewer_sets_no_software = false";
        assert!(VideoDecoderPolicy::parse(path, &format!("v4l2_m2m = []\n{ok}")).is_ok());
        for bad in [
            format!(
                "v4l2_m2m = [{{ codec = \"h265\", max_width = 1920, max_height = 1088 }}]\n{ok}"
            ),
            format!("v4l2_m2m = [{{ codec = \"h264\", max_width = 0, max_height = 1088 }}]\n{ok}"),
            format!(
                "v4l2_m2m = [{{ codec = \"h264\", max_width = 1920, max_height = 1088 }}, \
                 {{ codec = \"h264\", max_width = 1280, max_height = 720 }}]\n{ok}"
            ),
            format!("v4l2_m2m = [{{ codec = \"h264\" }}]\n{ok}"),
            "v4l2_m2m = []\nno_software = [\"h265\"]\nviewer_sets_no_software = false".into(),
            "v4l2_m2m = []\nno_software = [\"hevc\", \"hevc\"]\nviewer_sets_no_software = false"
                .into(),
            "v4l2_m2m = []\nno_software = [\"hevc\"]".into(),
            "v4l2_m2m = []\nviewer_sets_no_software = true".into(),
        ] {
            assert!(VideoDecoderPolicy::parse(path, &bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_kernel_command_line_picks_the_renderer() {
        use crate::Renderer;
        assert_eq!(
            Renderer::from_cmdline("quiet matte.renderer=software"),
            Some(Renderer::Software)
        );
        assert_eq!(
            Renderer::from_cmdline("matte.renderer=gpu loglevel=3"),
            Some(Renderer::Gpu)
        );
        assert_eq!(Renderer::from_cmdline("matte.renderer=fast"), None);
        assert_eq!(Renderer::from_cmdline("quiet"), None);
    }

    #[test]
    fn unknown_action_is_rejected() {
        let err = Keymap::parse(Path::new("x.toml"), "[keys]\nKEY_A = \"teleport\"\n").unwrap_err();
        assert!(err.message.contains("teleport"));
    }

    #[test]
    fn display_policy_rejects_empty_ui() {
        let text = "outputs = [\"HDMI-A\"]\nkeep_firmware_mode = true\nrenderer = \"gpu\"\nui = []\nplayback = []\n[refresh_matching]\ntolerance_hz = 0.01\nallow_multiples = true\nlinger_secs = 1\nvrr = false\n";
        assert!(DisplayPolicy::parse(Path::new("d.toml"), text).is_err());
    }

    #[test]
    fn apps_policy_in_the_repo_loads() {
        let p = AppsPolicy::load_from(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../policy/apps.toml"),
        )
        .unwrap();
        assert_eq!(p.dirs[0], Path::new("/usr/share/matte/apps"));
        assert!(
            AppsPolicy::parse(Path::new("x"), "dirs = [\"apps\"]\nstop_timeout_ms = 1000").is_err(),
            "relative dir"
        );
        assert!(
            AppsPolicy::parse(Path::new("x"), "dirs = [\"/a\"]\nstop_timeout_ms = 5").is_err(),
            "timeout"
        );
        // The cache's limits: from the file, else the defaults.
        assert_eq!(p.cache.min_free_mb, 512);
        let bare =
            AppsPolicy::parse(Path::new("x"), "dirs = [\"/a\"]\nstop_timeout_ms = 1000").unwrap();
        assert_eq!(bare.cache, CachePolicy::default());
        let low = "dirs = [\"/a\"]\nstop_timeout_ms = 1000\n[cache]\nmin_free_mb = 900\ntarget_free_mb = 800\nmax_per_app_mb = 0\ncheck_secs = 60";
        assert!(
            AppsPolicy::parse(Path::new("x"), low).is_err(),
            "target under min"
        );
    }
}
