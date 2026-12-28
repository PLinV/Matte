//! Which decoders the player may use: the V4L2 memory-to-memory codecs,
//! the VA-API render node, and the policy for decoding video on the CPU.

use std::ffi::{c_int, CString};

use crate::ffi::*;

/// `TAV_ENOSOFTWARE` (tav.h): the CPU would decode the video, and must not.
pub(crate) const TAV_ENOSOFTWARE: c_int = -0x5753_4F4E;

/// What the error of a video the CPU must not decode starts with, before
/// the codec's name; tav.c's own words when it is known at open.
pub(crate) const SOFTWARE_OFF: &str = "software video decoding is off for ";

/// Video the CPU may decode, for a title opened with `hwaccel` (issue
/// #126): with no hardware decoder for it, a video the CPU must not decode
/// isn't played (it fails at open, or at its first frame).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SoftwareVideo {
    /// Any: the CPU decodes what the hardware can't.
    #[default]
    Allowed,
    /// None: only what a hardware decoder takes plays.
    Refused,
    /// Any but these codecs (FFmpeg's names, "hevc").
    RefusedFor(Vec<String>),
}

impl SoftwareVideo {
    /// Whether the CPU must not decode video of `codec` (FFmpeg's name).
    pub fn refuses(&self, codec: &str) -> bool {
        match self {
            Self::Allowed => false,
            Self::Refused => true,
            Self::RefusedFor(codecs) => codecs.iter().any(|c| c == codec),
        }
    }
}

/// The codec of a video not played because the CPU must not decode it
/// ([`SoftwareVideo`]), from the error opening or decoding it gave (the
/// error itself, or a message around it); None for any other error.
pub fn software_refused(error: &str) -> Option<&str> {
    let at = error.find(SOFTWARE_OFF)? + SOFTWARE_OFF.len();
    let rest = &error[at..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end]).filter(|c| !c.is_empty())
}

/// FFmpeg's name for it ("h264", "mpeg2video") and the largest coded
/// picture it decodes. Only 8-bit 4:2:0 streams go to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M2mCodec {
    pub codec: String,
    pub max_width: u32,
    pub max_height: u32,
}

/// Codecs decoded by V4L2 M2M decoders, for every title opened from now
/// on with hardware decoding (none: the GPU's decoders, then the CPU).
pub(crate) static M2M: std::sync::Mutex<Vec<M2mCodec>> = std::sync::Mutex::new(Vec::new());

/// Decode these codecs with a V4L2 M2M decoder first (the Raspberry Pi 3's
/// firmware decoder): from the policy (`video-decoders.toml`).
pub fn set_m2m_codecs(codecs: Vec<M2mCodec>) {
    let mut m = M2M.lock().unwrap();
    if *m != codecs {
        if !codecs.is_empty() {
            let names: Vec<_> = codecs.iter().map(|c| c.codec.as_str()).collect();
            log::info!("av: {} decoded by V4L2 M2M decoders", names.join(", "));
        }
        *m = codecs;
    }
}

/// The codecs set with [`set_m2m_codecs`].
pub fn m2m_codecs() -> Vec<M2mCodec> {
    M2M.lock().unwrap().clone()
}

/// Whether `codecs` give a stream of `codec`, `width` x `height` coded, in
/// `pix_fmt` ("" if unknown), to a V4L2 M2M decoder: the rule the decoder
/// is chosen by (tav.c).
pub fn m2m_takes(codecs: &[M2mCodec], codec: &str, width: u32, height: u32, pix_fmt: &str) -> bool {
    let names: Vec<CString> = codecs
        .iter()
        .map(|c| CString::new(c.codec.as_str()).unwrap_or_default())
        .collect();
    let raw = raw_m2m(codecs, &names);
    let (Ok(codec), Ok(pix_fmt)) = (CString::new(codec), CString::new(pix_fmt)) else {
        return false;
    };
    unsafe {
        tav_m2m_takes(
            raw.as_ptr(),
            raw.len() as c_int,
            codec.as_ptr(),
            width.min(c_int::MAX as u32) as c_int,
            height.min(c_int::MAX as u32) as c_int,
            pix_fmt.as_ptr(),
        ) != 0
    }
}

/// `codecs` for C, their names in `names` (which must outlive the result).
pub(crate) fn raw_m2m(codecs: &[M2mCodec], names: &[CString]) -> Vec<RawM2m> {
    codecs
        .iter()
        .zip(names)
        .map(|(c, n)| RawM2m {
            codec: n.as_ptr(),
            max_width: c.max_width.min(c_int::MAX as u32) as c_int,
            max_height: c.max_height.min(c_int::MAX as u32) as c_int,
        })
        .collect()
}

/// The render node hardware decoding opens (decision 0044), for every
/// title opened from now on.
pub(crate) static HW_DEVICE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Decode on the GPU behind this render node (`/dev/dri/renderD129`); None:
/// the decoder library's default (libva: the first render node).
pub fn set_hw_device(node: Option<&str>) {
    let mut d = HW_DEVICE.lock().unwrap();
    if d.as_deref() != node {
        log::info!(
            "av: hardware decoding on {}",
            node.unwrap_or("the default GPU")
        );
        *d = node.map(str::to_owned);
    }
}

/// The render node set with [`set_hw_device`].
pub fn hw_device() -> Option<String> {
    HW_DEVICE.lock().unwrap().clone()
}

/// The KMS card device and video-plane DRM fourccs for exporting
/// software-decoded YUV frames as linear DMA-BUFs.
pub(crate) static PLANE_DEVICE: std::sync::Mutex<(Option<String>, Vec<u32>)> =
    std::sync::Mutex::new((None, Vec::new()));

/// Allocate linear DMA-BUFs for software-decoded YUV planes on `card`
/// (`/dev/dri/card2`) using the video plane's accepted DRM fourccs.
pub fn set_plane_device(card: Option<&str>, formats: &[u32]) {
    let mut d = PLANE_DEVICE.lock().unwrap();
    let next = (card.map(str::to_owned), formats.to_vec());
    if *d != next {
        if let Some(c) = card {
            log::info!(
                "av: software video planes on {c} ({} formats)",
                formats.len()
            );
        }
        *d = next;
    }
}

/// The KMS card and plane formats set with [`set_plane_device`].
pub fn plane_device() -> (Option<String>, Vec<u32>) {
    PLANE_DEVICE.lock().unwrap().clone()
}
