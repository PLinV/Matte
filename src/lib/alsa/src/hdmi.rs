//! HDMI sinks: the ELD the kernel reads from the TV or receiver, and the
//! pins of each card with one attached.

use crate::codec::{card_names, codec_name};
use crate::{ctl, FormatCaps, SinkCaps};
use std::path::{Path, PathBuf};

/// Display names of CTA-861 audio format codes (the kernel's are longer).
fn coding_type_label(code: u32) -> Option<&'static str> {
    Some(match code {
        1 => "LPCM",
        2 => "AC-3",
        3 => "MPEG-1",
        4 => "MP3",
        5 => "MPEG-2",
        6 => "AAC LC",
        7 => "DTS",
        8 => "ATRAC",
        9 => "DSD",
        10 => "E-AC-3",
        11 => "DTS-HD",
        12 => "Dolby TrueHD",
        13 => "DST",
        14 => "WMA Pro",
        _ => return None,
    })
}

/// Numbers after "[0x..]" in an ELD line: "[0xe0000] 16 20 24".
fn bracket_list(v: &str) -> Vec<u32> {
    v.split(']')
        .nth(1)
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|r| r.parse().ok())
        .collect()
}

fn coding_type_name(code: u32) -> Option<&'static str> {
    // CTA-861 Audio Format Codes.
    match code {
        2 => Some("ac3"),
        7 => Some("dts"),
        10 => Some("eac3"),
        11 => Some("dtshd-ma"),
        12 => Some("truehd"), // MLP
        _ => None,
    }
}

fn hex(v: &str) -> u32 {
    u32::from_str_radix(v.trim().trim_start_matches("0x"), 16).unwrap_or(0)
}

fn bracket_hex(v: &str) -> Option<u32> {
    let inner = v.trim().strip_prefix("[0x")?.split(']').next()?;
    u32::from_str_radix(inner, 16).ok()
}

/// Parse the text form of an ELD as printed by the HDA driver.
pub fn parse_eld(text: &str) -> SinkCaps {
    let mut caps = SinkCaps::default();
    // Per SAD: coding type, its name, channels, rates, bits, max bit rate.
    type Sad = (u32, String, u32, Vec<u32>, Vec<u32>, Option<u32>);
    let mut sads: std::collections::BTreeMap<u32, Sad> = Default::default();
    for line in text.lines() {
        let mut it = line.splitn(2, char::is_whitespace);
        let (Some(key), Some(value)) = (it.next(), it.next()) else {
            continue;
        };
        let value = value.trim();
        match key {
            "monitor_present" => caps.monitor_present = value == "1",
            "monitor_name" => caps.monitor_name = value.to_string(),
            "manufacture_id" => caps.manufacturer = hex(value),
            "product_id" => caps.product = hex(value),
            "connection_type" => caps.connection = value.to_string(),
            "aud_synch_delay" => caps.latency_ms = value.parse().ok().filter(|&ms: &u32| ms > 0),
            "speakers" => {
                caps.speakers = value
                    .split(']')
                    .nth(1)
                    .unwrap_or("")
                    .split_whitespace()
                    .map(str::to_string)
                    .collect()
            }
            _ => {
                let Some(rest) = key.strip_prefix("sad") else {
                    continue;
                };
                let Some((idx, field)) = rest.split_once('_') else {
                    continue;
                };
                let Ok(idx) = idx.parse::<u32>() else {
                    continue;
                };
                let e = sads.entry(idx).or_default();
                match field {
                    "coding_type" => {
                        e.0 = bracket_hex(value).unwrap_or(0);
                        e.1 = value
                            .split_once("] ")
                            .map(|(_, n)| n.trim().to_string())
                            .unwrap_or_default();
                    }
                    "channels" => e.2 = value.parse().unwrap_or(0),
                    "rates" => e.3 = bracket_list(value),
                    "bits" => e.4 = bracket_list(value),
                    // Bits per second.
                    "max_bitrate" => {
                        e.5 = value
                            .parse::<u32>()
                            .ok()
                            .filter(|&b| b > 0)
                            .map(|b| b / 1000)
                    }
                    _ => {}
                }
            }
        }
    }
    for (coding, label, channels, rates, bits, max_kbps) in sads.into_values() {
        caps.formats.push(FormatCaps {
            name: coding_type_label(coding)
                .map(str::to_string)
                .unwrap_or(label),
            channels,
            rates: rates.clone(),
            bits,
            max_kbps,
        });
        if coding == 1 {
            caps.pcm_max_channels = caps.pcm_max_channels.max(channels);
            for r in rates {
                if !caps.pcm_rates.contains(&r) {
                    caps.pcm_rates.push(r);
                }
            }
        } else if let Some(name) = coding_type_name(coding) {
            if !caps.bitstreams.iter().any(|b| b == name) {
                caps.bitstreams.push(name.to_string());
            }
        }
    }
    caps.pcm_rates.sort_unstable();
    caps
}

/// One HDMI audio pin with its ELD.
#[derive(Debug, Clone)]
pub struct HdmiPin {
    pub card: u32,
    pub eld_path: PathBuf,
    pub caps: SinkCaps,
}

impl HdmiPin {
    /// Who the sink is, stable across ports and reboots: EDID manufacturer
    /// and product codes plus its name.
    pub fn device_id(&self) -> String {
        format!(
            "hdmi:{:04x}{:04x}:{}",
            self.caps.manufacturer, self.caps.product, self.caps.monitor_name
        )
    }
}

/// The PCM device an HDMI/DP jack control is for: "HDMI/DP,pcm=N Jack"
/// (HD-Audio), or "HDMI Jack" of a system-on-chip's HDMI port, a card of its
/// own with one PCM device (the Raspberry Pi's vc4).
pub(crate) fn hdmi_jack_pcm(name: &str) -> Option<u32> {
    if name == "HDMI Jack" {
        return Some(0);
    }
    name.strip_prefix("HDMI/DP,pcm=")?
        .strip_suffix(" Jack")?
        .parse()
        .ok()
}

/// PCM devices of `card` whose HDMI/DP jack reports a screen, in order.
pub fn connected_hdmi_pcms(card: u32) -> Vec<u32> {
    let Ok(c) = ctl::Ctl::open(card) else {
        return vec![];
    };
    let Ok(elems) = c.list() else { return vec![] };
    let mut out: Vec<u32> = elems
        .iter()
        .filter(|e| e.iface == ctl::IFACE_CARD)
        .filter_map(|e| {
            let n = hdmi_jack_pcm(&e.name)?;
            let on = c.read(e.numid, 1).ok()?.first().copied()? != 0;
            on.then_some(n)
        })
        .collect();
    out.sort_unstable();
    out
}

/// Find every HDMI pin with a monitor attached.
pub fn hdmi_pins(proc_asound: &Path) -> Vec<HdmiPin> {
    pins_with(proc_asound, |card| !connected_hdmi_pcms(card).is_empty())
}

/// `hdmi_pins`, asking `jack` whether a card's HDMI jack reports a screen.
///
/// HD-Audio's ELD file says itself whether a monitor is there. A
/// system-on-chip's (ASoC's hdmi-codec) has no such line, and after the TV
/// is unplugged it still describes it: there the jack says.
pub(crate) fn pins_with(proc_asound: &Path, jack: impl Fn(u32) -> bool) -> Vec<HdmiPin> {
    let names = card_names(proc_asound);
    let mut pins = Vec::new();
    let Ok(cards) = std::fs::read_dir(proc_asound) else {
        return pins;
    };
    for card in cards.flatten() {
        let name = card.file_name().to_string_lossy().into_owned();
        let Some(n) = name.strip_prefix("card").and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Ok(files) = std::fs::read_dir(card.path()) else {
            continue;
        };
        for f in files.flatten() {
            if !f.file_name().to_string_lossy().starts_with("eld#") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(f.path()) {
                let mut caps = parse_eld(&text);
                if !text.lines().any(|l| l.starts_with("monitor_present")) {
                    caps.monitor_present = jack(n);
                }
                if caps.monitor_present {
                    caps.card = names.get(&n).cloned().unwrap_or_default();
                    // eld#C.P: pin P of codec C.
                    let codec = f
                        .file_name()
                        .to_string_lossy()
                        .trim_start_matches("eld#")
                        .split('.')
                        .next()
                        .unwrap_or("0")
                        .to_string();
                    caps.chip = codec_name(proc_asound, n, &codec);
                    pins.push(HdmiPin {
                        card: n,
                        eld_path: f.path(),
                        caps,
                    });
                }
            }
        }
    }
    pins
}
