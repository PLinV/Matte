//! What decodes each codec on this box, for apps asking before they play
//! (decision 0067): the decoders a title would open with, by the rules
//! `tav.c` follows, and the CPU as decisions 0063 lets it.

use matte_av::decoders::{self as av, Gpu, MaxSize};
use matte_av::SoftwareVideo;
use matte_ipc::{CodecDecoders, HardwareDecoder};
use std::sync::{Arc, Mutex};

/// The sound a title may be in: FFmpeg's names, those its build decodes.
/// The CPU decodes all of it (passthrough to a receiver is audiod's, and
/// depends on what is plugged in: not said here).
const AUDIO: [&str; 11] = [
    "aac", "mp3", "mp2", "ac3", "eac3", "dts", "truehd", "flac", "alac", "opus", "vorbis",
];

/// A codec's profiles a V4L2 M2M decoder is given: the 8-bit 4:2:0 ones
/// (tav_m2m_takes), by the names dev.mattetv.player.v1 uses.
fn m2m_profiles(codec: &str) -> Vec<String> {
    let p: &[&str] = match codec {
        "h264" => &["constrained_baseline", "main", "high"],
        "hevc" => &["main"],
        "vp9" | "vp8" => &["0"],
        "mpeg2video" => &["simple", "main"],
        "mpeg4" => &["simple", "advanced_simple"],
        "vc1" => &["simple", "main", "advanced"],
        _ => &[],
    };
    p.iter().map(|s| s.to_string()).collect()
}

/// What the box has for a video codec, whatever the settings say.
#[derive(Debug, Clone, PartialEq)]
struct VideoFacts {
    codec: &'static str,
    /// FFmpeg's default decoder of it runs on the CPU.
    software_decoder: bool,
    /// The board's V4L2 M2M decoder, tried first (decision 0053).
    m2m: Option<HardwareDecoder>,
    /// The GPU's (VA-API) or the SoC's request API decoder.
    gpu: Option<HardwareDecoder>,
}

impl VideoFacts {
    /// What decodes it under `sw`; None: nothing, it doesn't play.
    fn under(&self, sw: &SoftwareVideo) -> Option<CodecDecoders> {
        let refused = sw.refuses(self.codec);
        let mut hardware: Vec<_> = self.m2m.iter().cloned().collect();
        hardware.extend(self.gpu.iter().cloned());
        let software = self.software_decoder && !refused;
        (software || !hardware.is_empty()).then(|| CodecDecoders {
            codec: self.codec.to_string(),
            hardware,
            software,
        })
    }
}

fn hardware(api: &str, profiles: Option<Vec<String>>, max: MaxSize) -> HardwareDecoder {
    HardwareDecoder {
        api: api.to_string(),
        profiles,
        max_width: max.map(|m| m.0),
        max_height: max.map(|m| m.1),
    }
}

/// The smaller of two limits, either unknown.
fn within(a: MaxSize, b: MaxSize) -> MaxSize {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.min(b.1))),
        (a, b) => a.or(b),
    }
}

/// Ask FFmpeg and the devices, for titles decoding on render node `device`.
fn probe(device: Option<&str>) -> Vec<VideoFacts> {
    let gpu = av::gpu(device);
    let m2m = match matte_policy::VideoDecoderPolicy::load() {
        Ok(p) => p.v4l2_m2m,
        Err(e) => {
            log::warn!("video decoders: {e}");
            Vec::new()
        }
    };
    matte_policy::SOFTWARE_CODECS
        .iter()
        .map(|&(codec, _)| {
            let default = av::default_decoder(codec);
            let m2m = m2m
                .iter()
                .find(|d| d.codec == codec && av::has_m2m_decoder(codec))
                .and_then(|d| {
                    let device = av::v4l2_decoder(codec, false)?;
                    let max = within(Some((d.max_width, d.max_height)), device);
                    Some(hardware("V4L2 M2M", Some(m2m_profiles(codec)), max))
                });
            let gpu = match &gpu {
                Gpu::VaApi(profiles) => {
                    let mine: Vec<_> = profiles.iter().filter(|p| p.codec == codec).collect();
                    let on = av::decoder_on(codec, "vaapi").filter(|_| !mine.is_empty());
                    let max = mine.iter().filter_map(|p| p.max_size).max();
                    let names = mine.iter().map(|p| p.profile.clone()).collect();
                    on.map(|_| hardware("VA-API", Some(names), max))
                }
                Gpu::Drm => {
                    let device =
                        av::decoder_on(codec, "drm").and_then(|_| av::v4l2_decoder(codec, true));
                    device.map(|max| hardware("V4L2 request", None, max))
                }
                Gpu::None => None,
            };
            VideoFacts {
                codec,
                software_decoder: default.as_ref().is_some_and(|(_, hw)| !hw),
                m2m,
                gpu,
            }
        })
        .collect()
}

/// The last probe, and the render node it was for: the hardware doesn't
/// change while the box runs, the shell's GPU is told once (decision 0044).
type Probed = (Option<String>, Arc<Vec<VideoFacts>>);
static PROBED: Mutex<Option<Probed>> = Mutex::new(None);

fn video_facts() -> Arc<Vec<VideoFacts>> {
    let device = matte_av::hw_device();
    let mut g = PROBED.lock().unwrap();
    if let Some((d, facts)) = g.as_ref() {
        if *d == device {
            return facts.clone();
        }
    }
    let facts = Arc::new(probe(device.as_deref()));
    log::info!("decoders: {facts:?}");
    *g = Some((device, facts.clone()));
    facts
}

/// What decodes each codec a title may be in, video then sound: with the
/// settings as they are now. A codec left out doesn't play.
pub fn decoders() -> (Vec<CodecDecoders>, Vec<CodecDecoders>) {
    let sw = super::settings::software_video();
    let video = video_facts().iter().filter_map(|v| v.under(&sw)).collect();
    let audio = AUDIO
        .iter()
        .filter(|c| av::default_decoder(c).is_some_and(|(_, hw)| !hw))
        .map(|c| CodecDecoders {
            codec: c.to_string(),
            hardware: Vec::new(),
            software: true,
        })
        .collect();
    (video, audio)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn va() -> HardwareDecoder {
        hardware("VA-API", Some(vec!["main".into()]), Some((4096, 4096)))
    }

    fn facts(codec: &'static str) -> VideoFacts {
        VideoFacts {
            codec,
            software_decoder: true,
            m2m: None,
            gpu: Some(va()),
        }
    }

    #[test]
    fn the_gpu_and_the_cpu_both_decode_while_software_is_allowed() {
        let d = facts("hevc").under(&SoftwareVideo::Allowed).unwrap();
        assert_eq!(d.hardware, vec![va()]);
        assert!(d.software);
        let d = facts("hevc")
            .under(&SoftwareVideo::RefusedFor(vec!["hevc".into()]))
            .unwrap();
        assert_eq!(d.hardware, vec![va()]);
        assert!(!d.software);
        let d = facts("h264")
            .under(&SoftwareVideo::RefusedFor(vec!["hevc".into()]))
            .unwrap();
        assert!(d.software);
    }

    #[test]
    fn a_codec_nothing_decodes_is_left_out() {
        let mut f = facts("hevc");
        f.gpu = None;
        assert_eq!(f.under(&SoftwareVideo::Refused), None);
        assert!(f.under(&SoftwareVideo::Allowed).is_some());
        f.software_decoder = false;
        assert_eq!(f.under(&SoftwareVideo::Allowed), None);
    }

    #[test]
    fn the_m2m_decoder_comes_first() {
        let mut f = facts("h264");
        let m2m = hardware("V4L2 M2M", Some(m2m_profiles("h264")), Some((1920, 1088)));
        f.m2m = Some(m2m.clone());
        let d = f.under(&SoftwareVideo::Refused).unwrap();
        assert_eq!(d.hardware, vec![m2m, va()]);
    }

    #[test]
    fn limits_take_the_smaller() {
        assert_eq!(within(Some((1920, 1088)), Some((4096, 2304))), Some((1920, 1088)));
        assert_eq!(within(Some((1920, 1088)), None), Some((1920, 1088)));
        assert_eq!(within(None, None), None);
    }

    /// On the machine running the tests: whatever it has, the sound FFmpeg
    /// always decodes is there, and every codec listed is decoded by
    /// something.
    #[test]
    fn this_machine_answers() {
        let (video, audio) = decoders();
        assert!(audio.iter().any(|c| c.codec == "aac"), "{audio:?}");
        for c in video.iter().chain(&audio) {
            assert!(c.software || !c.hardware.is_empty(), "{c:?}");
        }
    }
}
