//! What a piece of music is, for the shell: its cover art as a picture file
//! it can read, and the tags of files that aren't playing.
//!
//! Reading a music file is the player's alone (a bad one can't take the
//! launcher down): the shell only gets words and a picture.

use matte_av::{Media, OpenOptions};
use matte_ipc::MusicTags;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// A bigger picture is left out: the run folder is in memory.
const MAX_COVER: u64 = 16 << 20;
/// How the files copied out are named, in the run folder.
const PREFIX: &str = "cover-";

/// A title's cover art. A copy goes when this does.
#[derive(Debug)]
pub(super) struct Cover {
    path: PathBuf,
    copy: bool,
}

impl Cover {
    /// The picture `media` carries, else the one in the folder of `file`.
    pub(super) fn of(media: &Media, file: Option<&Path>) -> Option<Self> {
        if let Some(data) = media.cover().filter(|d| d.len() as u64 <= MAX_COVER) {
            static N: AtomicU64 = AtomicU64::new(0);
            let path = matte_ipc::run_dir().join(format!(
                "{PREFIX}{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::write(&path, data) {
                Ok(()) => return Some(Self { path, copy: true }),
                Err(e) => {
                    log::warn!("cover art: {}: {e}", path.display());
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        in_folder(file?.parent()?).map(|path| Self { path, copy: false })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        if self.copy {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// An album folder's picture: `cover`, `folder` or `front`, in this order.
fn in_folder(dir: &Path) -> Option<PathBuf> {
    let rank = |p: &Path| {
        let ext = p.extension()?.to_str()?.to_ascii_lowercase();
        if !["jpg", "jpeg", "png", "webp"].contains(&ext.as_str()) {
            return None;
        }
        let stem = p.file_stem()?.to_str()?.to_ascii_lowercase();
        ["cover", "folder", "front"].iter().position(|n| *n == stem)
    };
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter_map(|e| Some((rank(&e.path())?, e)))
        // A file, not a link to one elsewhere.
        .filter(|(_, e)| {
            e.metadata()
                .is_ok_and(|m| m.is_file() && m.len() <= MAX_COVER)
        })
        .min_by_key(|(r, e)| (*r, e.file_name()))
        .map(|(_, e)| e.path())
}

/// The tags and length (ms, 0 unknown) of the file at `uri`.
pub(super) fn probe(uri: &str) -> Result<(MusicTags, u64), String> {
    let path = uri.strip_prefix("file://").unwrap_or(uri);
    if !path.starts_with('/') {
        return Err("not a file".into());
    }
    let m = Media::open_with(
        path,
        &OpenOptions {
            video: false,
            protocols: Some("file".into()),
            ..Default::default()
        },
    )?;
    let ms = m.info().duration_us.map_or(0, |d| d as u64 / 1000);
    Ok((matte_media::tags::parse(&m.tags()), ms))
}

/// Look up what `tags` doesn't say of the music at `uri`, its cover and its
/// lyrics, telling `found` each as it comes. What was found before is used
/// whatever the settings are now; `wanted`: it still plays.
pub(super) fn look_up(
    uri: &str,
    tags: &MusicTags,
    has_cover: bool,
    duration_ms: u64,
    wanted: &(dyn Fn() -> bool + Sync),
    found: impl Fn(MusicTags, Option<String>) + Sync,
) {
    let file = uri.strip_prefix("file://").map(Path::new);
    let Some(piece) = matte_lookup::piece::Piece::of(tags, file, duration_ms) else {
        return;
    };
    let l = matte_lookup::piece::Lookup::new(&matte_settings::data_dir().join("music-info"));
    // A CD is looked up whole, by the app that plays it.
    let cd = matte_cdda::Location::parse(uri).is_some();
    let lyrics = || {
        let allowed = || wanted() && matte_lookup::lyrics_allowed();
        match l.lyrics(&piece, &allowed) {
            Ok(Some(lyrics)) => found(
                MusicTags {
                    lyrics,
                    ..Default::default()
                },
                None,
            ),
            Ok(None) => log::info!("lyrics: not found online"),
            Err(e) => log::info!("lyrics: {e}"),
        }
    };
    let info = || {
        let allowed = || wanted() && matte_lookup::info_allowed();
        // Its names as soon as they are known, then its cover.
        match l.info(&piece, false, &allowed) {
            Ok(Some(f)) => {
                found(f.tags, None);
                if has_cover {
                    return;
                }
                if let Ok(Some(matte_lookup::piece::Found { cover: Some(c), .. })) =
                    l.info(&piece, true, &allowed)
                {
                    found(MusicTags::default(), Some(c.to_string_lossy().into_owned()));
                }
            }
            Ok(None) => log::info!("music info: not found online"),
            Err(e) => log::info!("music info: {e}"),
        }
    };
    // At once: neither waits for the other's server.
    std::thread::scope(|s| {
        if tags.lyrics.is_empty() {
            s.spawn(lyrics);
        }
        if !cd && (matte_lookup::piece::lacks_info(tags) || !has_cover) {
            info();
        }
    });
}

/// Copies left by a player that crashed.
pub fn remove_stale_covers() {
    for e in std::fs::read_dir(matte_ipc::run_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        if e.file_name().to_string_lossy().starts_with(PREFIX) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run the ffmpeg CLI; false without it, or if it lacks the encoder.
    fn ffmpeg(args: &[&str], out: &Path) -> bool {
        let ok = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-y"])
            .args(args)
            .arg(out)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg CLI for {}: skipped", out.display());
        }
        ok
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("matte-music-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const TONE: [&str; 4] = ["-f", "lavfi", "-i", "sine=duration=1"];

    #[test]
    fn tags_are_read_from_every_usual_format() {
        let d = dir("tags");
        for ext in ["flac", "mp3", "m4a", "ogg", "opus"] {
            let f = d.join(format!("a.{ext}"));
            let mut args = TONE.to_vec();
            for kv in [
                "title=Été",
                "artist=AC/DC",
                "album=Live",
                "album_artist=Various",
                "track=3/12",
                "date=1991",
                "genre=Rock",
            ] {
                args.extend(["-metadata", kv]);
            }
            if !ffmpeg(&args, &f) {
                continue;
            }
            let (t, ms) = probe(&format!("file://{}", f.display())).unwrap();
            assert_eq!(t.title, "Été", "{ext}");
            assert_eq!(t.artists, ["AC/DC"], "{ext}");
            assert_eq!(t.album, "Live", "{ext}");
            assert_eq!(t.album_artist, "Various", "{ext}");
            assert_eq!(t.track, Some(3), "{ext}: {t:?}");
            assert_eq!(t.year(), Some("1991"), "{ext}");
            assert_eq!(t.genres, ["Rock"], "{ext}");
            assert!((900..1200).contains(&ms), "{ext}: {ms} ms");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_files_own_cover_is_found() {
        let d = dir("cover");
        let png = d.join("p.png");
        if !ffmpeg(
            &["-f", "lavfi", "-i", "color=red:s=64x64", "-frames:v", "1"],
            &png,
        ) {
            return;
        }
        let bytes = std::fs::read(&png).unwrap();
        for ext in ["flac", "mp3", "m4a"] {
            let f = d.join(format!("a.{ext}"));
            let mut args = TONE.to_vec();
            args.extend(["-i", png.to_str().unwrap(), "-map", "0", "-map", "1"]);
            args.extend(["-c:v", "copy", "-disposition:v", "attached_pic"]);
            if !ffmpeg(&args, &f) {
                continue;
            }
            let m = Media::open(f.to_str().unwrap(), false).unwrap();
            assert_eq!(m.info().video, None, "{ext}: a cover isn't video");
            assert_eq!(m.cover(), Some(&bytes[..]), "{ext}");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_folders_cover_is_found_in_order_and_links_are_not_followed() {
        let d = dir("folder");
        assert_eq!(in_folder(&d), None);
        std::fs::write(d.join("back.jpg"), b"x").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", d.join("cover.png")).unwrap();
        assert_eq!(in_folder(&d), None);
        std::fs::write(d.join("front.png"), b"x").unwrap();
        std::fs::write(d.join("Folder.JPG"), b"x").unwrap();
        assert_eq!(in_folder(&d), Some(d.join("Folder.JPG")));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn only_files_are_probed() {
        assert!(probe("http://example.invalid/a.mp3").is_err());
        assert!(probe("concat:/etc/passwd").is_err());
    }
}
