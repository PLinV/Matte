//! Characters the design system's fonts don't have (Korean, Japanese,
//! Chinese, Arabic, notes and stars; Cyrillic and Greek in Space Grotesk):
//! taken from Noto Sans CJK and Noto Sans Arabic, installed on the box. The
//! shell and every app load them with [`load`].
//!
//! They are 16 MB, so they aren't built into each program: they are mapped
//! from their files, in memory once for all of them, and only the parts
//! they draw.

use slint::fontique_012::{fontique, shared_collection};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The fonts, and the scripts each stands in for. Latin: for signs within
/// Latin text.
const FONTS: [(&str, &[&[u8; 4]]); 2] = [
    (
        "NotoSansCJKsc-Medium.otf",
        &[
            b"Hang", b"Hira", b"Kana", b"Hani", b"Bopo", b"Zyyy", b"Zinh", b"Latn", b"Cyrl",
            b"Grek",
        ],
    ),
    ("NotoSansArabic-Medium.ttf", &[b"Arab"]),
];

/// Where the box's fonts are; `MATTE_FONT_DIR` in development.
fn dir() -> PathBuf {
    std::env::var_os("MATTE_FONT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| "/usr/share/matte/fonts".into())
}

/// Have Slint take the characters its fonts lack from the box's. Once,
/// after the platform is set. Where a font isn't (a desktop), nothing
/// changes: the system's own are used.
pub fn load() {
    let dir = dir();
    for (file, scripts) in FONTS {
        if let Err(e) = load_font(&dir.join(file), scripts) {
            log::info!("fonts: {file}: {e}");
        }
    }
}

fn load_font(path: &Path, scripts: &[&[u8; 4]]) -> Result<(), String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    // The file is the system image's, read-only: it doesn't change under
    // the map.
    let map = unsafe { memmap2::Mmap::map(&file) }.map_err(|e| e.to_string())?;
    let mut fonts = shared_collection();
    let families: Vec<_> = fonts
        .register_fonts(fontique::Blob::new(Arc::new(map)), None)
        .into_iter()
        .map(|f| f.0)
        .collect();
    if families.is_empty() {
        return Err("not a font".into());
    }
    for &s in scripts {
        let key = fontique::FallbackKey::new(fontique::Script::from_bytes(*s), None);
        fonts.append_fallbacks(key, families.iter().copied());
    }
    Ok(())
}
