//! video-decoders.toml: the decoders the player uses beside the GPU's, and
//! the video the CPU may decode.

use super::*;

/// FFmpeg's names of the codecs it has a stateful V4L2 M2M decoder for
/// (`<name>_v4l2m2m`, by codec).
pub const M2M_CODECS: [&str; 9] = [
    "h264",
    "hevc",
    "mpeg1video",
    "mpeg2video",
    "mpeg4",
    "h263",
    "vc1",
    "vp8",
    "vp9",
];

/// The codecs whose software decoding the policy and the viewer may turn
/// off (issue #126): FFmpeg's name and what the viewer reads, in the order
/// Settings lists them.
pub const SOFTWARE_CODECS: [(&str, &str); 8] = [
    ("h264", "H.264"),
    ("hevc", "HEVC"),
    ("vp9", "VP9"),
    ("av1", "AV1"),
    ("vp8", "VP8"),
    ("mpeg2video", "MPEG-2"),
    ("mpeg4", "MPEG-4"),
    ("vc1", "VC-1"),
];

/// What the viewer reads for a codec (FFmpeg's name): "HEVC".
pub fn codec_label(codec: &str) -> String {
    SOFTWARE_CODECS
        .iter()
        .find(|(name, _)| *name == codec)
        .map(|(_, label)| label.to_string())
        .unwrap_or_else(|| codec.to_ascii_uppercase())
}

/// A codec decoded by a stateful V4L2 memory-to-memory decoder (decision
/// 0053), up to this coded size.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct M2mDecoder {
    pub codec: String,
    pub max_width: u32,
    pub max_height: u32,
}

/// video-decoders.toml.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoDecoderPolicy {
    /// Codecs a V4L2 M2M decoder decodes first (the Raspberry Pi 3's
    /// firmware decoder); none on most boards.
    pub v4l2_m2m: Vec<M2mDecoder>,
    /// Codecs the CPU can't decode in time on this board: not decoded in
    /// software when software video decoding is Partially allowed, the
    /// viewer's default (issue #126). FFmpeg's names, of
    /// [`SOFTWARE_CODECS`].
    pub no_software: Vec<String>,
    /// The viewer may change that list in Settings: a PC, whose GPU and
    /// CPU no one knows in advance. Off: the board's list is the list.
    pub viewer_sets_no_software: bool,
}

impl VideoDecoderPolicy {
    pub fn load() -> Result<Self> {
        Self::load_from(&policy_dir().join("video-decoders.toml"))
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let p: Self = load(path)?;
        p.validate(path)?;
        Ok(p)
    }

    pub fn parse(path: &Path, text: &str) -> Result<Self> {
        let p: Self = parse(path, text)?;
        p.validate(path)?;
        Ok(p)
    }

    /// The codecs not decoded in software when it is Partially allowed:
    /// the viewer's list (`chosen`, from the settings) where the board lets
    /// them have one, else the board's.
    pub fn no_software_in_effect<'a>(&'a self, chosen: Option<&'a [String]>) -> &'a [String] {
        match chosen {
            Some(c) if self.viewer_sets_no_software => c,
            _ => &self.no_software,
        }
    }

    fn validate(&self, path: &Path) -> Result<()> {
        for (i, c) in self.no_software.iter().enumerate() {
            if !SOFTWARE_CODECS.iter().any(|(name, _)| name == c) {
                return Err(invalid(
                    path,
                    format!(
                        "no_software: unknown codec `{c}` (known: {})",
                        SOFTWARE_CODECS.map(|(name, _)| name).join(", ")
                    ),
                ));
            }
            if self.no_software[..i].contains(c) {
                return Err(invalid(path, format!("no_software: `{c}` listed twice")));
            }
        }
        for (i, d) in self.v4l2_m2m.iter().enumerate() {
            if !M2M_CODECS.contains(&d.codec.as_str()) {
                return Err(invalid(
                    path,
                    format!(
                        "v4l2_m2m: unknown codec `{}` (known: {})",
                        d.codec,
                        M2M_CODECS.join(", ")
                    ),
                ));
            }
            if d.max_width == 0 || d.max_height == 0 {
                return Err(invalid(
                    path,
                    format!("v4l2_m2m: `{}` with no room for a picture", d.codec),
                ));
            }
            if self.v4l2_m2m[..i].iter().any(|o| o.codec == d.codec) {
                return Err(invalid(
                    path,
                    format!("v4l2_m2m: `{}` listed twice", d.codec),
                ));
            }
        }
        Ok(())
    }
}
