//! Settings > System > Developer: what the connected display and audio devices
//! report about themselves (EDID, ELD, USB and codec descriptors), and what
//! the box does with it. Values only, as the devices state them.

use crate::DisplayState;
use matte_display::edid::{Cta, Edid, VrrSource};
use matte_display::Mode;
use matte_ipc::{AudioOutput, AudioStatus};

/// One line of the page. `header` starts a section.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Line {
    pub header: String,
    pub label: String,
    pub value: String,
    pub description: String,
    /// 0 normal, 2 warning (matches the settings rows' tones).
    pub tone: i32,
}

fn line(label: impl AsRef<str>, value: impl Into<String>) -> Line {
    Line {
        label: label.as_ref().into(),
        value: value.into(),
        ..Default::default()
    }
}

fn yes_no(b: bool) -> String {
    if b {
        tr!("Yes")
    } else {
        tr!("No")
    }
}

/// "32, 44.1, 48 kHz".
pub fn rates_label(rates: &[u32]) -> String {
    if rates.is_empty() {
        return String::new();
    }
    let k: Vec<String> = rates
        .iter()
        .map(|&r| format!("{}", r as f64 / 1000.0))
        .collect();
    tr!("{} kHz", k.join(", "))
}

/// "16, 20, 24-bit".
fn bits_label(bits: &[u32]) -> String {
    if bits.is_empty() {
        return String::new();
    }
    let b: Vec<String> = bits.iter().map(u32::to_string).collect();
    tr!("{}-bit", b.join(", "))
}

fn join(parts: &[String]) -> String {
    parts
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Every resolution the TV offers with its refresh rates, largest first.
pub fn modes_by_size(offered: &[Mode]) -> Vec<((u32, u32), Vec<Mode>)> {
    let mut out: Vec<((u32, u32), Vec<Mode>)> = Vec::new();
    for m in offered {
        match out.iter_mut().find(|(s, _)| *s == m.size()) {
            Some((_, v)) => v.push(*m),
            None => out.push((m.size(), vec![*m])),
        }
    }
    out.sort_by(|a, b| {
        (b.0 .0 * b.0 .1)
            .cmp(&(a.0 .0 * a.0 .1))
            .then(b.0 .0.cmp(&a.0 .0))
    });
    for (_, v) in &mut out {
        v.sort_by(|a, b| b.refresh.total_cmp(&a.refresh));
        v.dedup_by(|a, b| (a.refresh - b.refresh).abs() < 0.001);
    }
    out
}

/// Without a display of Matte's own (a desktop window, a script).
fn no_display() -> Vec<Line> {
    let mut l = line(tr!("Display"), tr!("None"));
    l.description = tr!("Matte doesn't own a display in this mode.");
    vec![l]
}

/// Diagnostics > Display: the TV, the mode it runs, and the sound it
/// declares; its signal and every resolution have pages of their own.
pub fn display_lines(d: Option<&DisplayState>) -> Vec<Line> {
    let Some(d) = d else {
        return no_display();
    };
    let e = d.edid.as_ref();
    let mut out = Vec::new();
    let name = d.tv_name.clone().unwrap_or_else(|| d.connector.clone());
    let mut l = line(
        tr!("Connection"),
        join(&[
            d.connector.clone(),
            e.and_then(|e| e.interface).unwrap_or("").to_string(),
        ]),
    );
    l.header = name.to_uppercase();
    l.description = if d.driver.is_empty() {
        String::new()
    } else {
        tr!("GPU driver: {}", d.driver)
    };
    out.push(l);
    if !d.ui_renderer.is_empty() {
        // "GPU · Mesa Intel(R) Graphics (MTL), OpenGL ES 3.2 Mesa 26.2.8",
        // "CPU · the GPU can't: ...": the first word, the rest below.
        let (what, more) = d
            .ui_renderer
            .split_once(" · ")
            .unwrap_or((d.ui_renderer.as_str(), ""));
        let mut l = line(tr!("UI drawn by"), what);
        l.description = more.to_string();
        out.push(l);
    }
    if let Some(e) = e {
        out.extend(identity_lines(e));
    } else {
        out.push(line(tr!("EDID"), tr!("None")));
    }

    // What runs now.
    out.push(line(
        tr!("Native resolution"),
        d.native
            .map(|(w, h)| format!("{w} × {h}"))
            .unwrap_or_else(|| tr!("Unknown")),
    ));
    out.push(line(
        tr!("Current mode"),
        format!(
            "{} × {} · {}",
            d.mode.width,
            d.mode.height,
            d.mode.rate_label()
        ),
    ));
    if d.ui_mode != d.mode {
        out.push(line(
            tr!("Menus"),
            format!(
                "{} × {} · {}",
                d.ui_mode.width,
                d.ui_mode.height,
                d.ui_mode.rate_label()
            ),
        ));
    }
    if let Some(cta) = e.and_then(|e| e.cta.as_ref()) {
        if !cta.audio.is_empty() || !cta.speakers.is_empty() {
            for (i, a) in cta.audio.iter().enumerate() {
                let mut l = line(a.format, format!("{} ch", a.channels));
                if a.atmos {
                    l.value = tr!("{} ch · Atmos", a.channels);
                }
                let kbps = a
                    .max_kbps
                    .map(|k| tr!("up to {} kbit/s", k))
                    .unwrap_or_default();
                let bits: Vec<u32> = a.bits.iter().map(|&b| b as u32).collect();
                l.description = join(&[rates_label(&a.rates), bits_label(&bits), kbps]);
                if i == 0 {
                    l.header = "TV SOUND (EDID)".into();
                }
                out.push(l);
            }
            if !cta.speakers.is_empty() {
                let mut l = line(tr!("Speakers"), cta.speakers.join(" "));
                if cta.audio.is_empty() {
                    l.header = "TV SOUND (EDID)".into();
                }
                out.push(l);
            }
        }
    }
    out
}

/// Diagnostics > Signal: what the box sends, and what the TV takes.
pub fn signal_page_lines(d: Option<&DisplayState>) -> Vec<Line> {
    let Some(d) = d else {
        return no_display();
    };
    let mut l = line(tr!("Output signal"), "8-bit RGB · SDR");
    l.description = match d.max_bpc {
        Some((_, max)) => tr!("The driver allows up to {} bits per colour on this output.", max),
        None => tr!("The driver has no bit depth setting for this output."),
    };
    let mut out = vec![l];
    match &d.edid {
        Some(e) => out.extend(signal_lines(e, d)),
        None => {
            let mut l = line("TV", tr!("Unknown"));
            l.description = tr!("The TV sent no EDID: what it takes isn't known.");
            out.push(l);
        }
    }
    out
}

/// Developer > Display > Resolutions: every mode, one line per
/// resolution, largest first.
pub fn resolution_lines(d: Option<&DisplayState>) -> Vec<Line> {
    let Some(d) = d else {
        return no_display();
    };
    modes_by_size(&d.offered)
        .into_iter()
        .map(|((w, h), modes)| {
            let rates: Vec<String> = modes
                .iter()
                .map(|m| m.rate_label().trim_end_matches(" Hz").to_string())
                .collect();
            let mut l = line(format!("{w} × {h}"), trn!("{n} rate" | "{n} rates" % modes.len()));
            if modes.len() == 1 {
                l.value = "1 rate".into();
            }
            l.description = tr!("{} Hz", rates.join(", "));
            if d.native == Some((w, h)) {
                l.label.push_str(" (native)");
            }
            l
        })
        .collect()
}

/// Who the TV is.
fn identity_lines(e: &Edid) -> Vec<Line> {
    let mut out = Vec::new();
    out.push(line(
        tr!("Manufacturer"),
        tr!("{} · product {}", e.manufacturer, format!("{:04X}", e.product_code)),
    ));
    if let Some(s) = &e.serial {
        out.push(line(tr!("Serial number"), s.clone()));
    }
    let made = match (e.year, e.week, e.model_year) {
        (Some(y), _, true) => tr!("Model year {}", y),
        (Some(y), Some(w), _) => tr!("Week {} of {}", w, y),
        (Some(y), None, _) => y.to_string(),
        _ => String::new(),
    };
    if !made.is_empty() {
        out.push(line(tr!("Manufactured"), made));
    }
    if let Some((w, h)) = e.size_cm {
        let inches = ((w as f64).hypot(h as f64) / 2.54).round();
        out.push(line(tr!("Screen size"), format!("{w} × {h} cm · {inches}″")));
    }
    let cta = e
        .cta
        .as_ref()
        .map(|c| tr!("CTA-861 rev {}", c.revision))
        .unwrap_or_default();
    out.push(line(
        tr!("EDID"),
        join(&[format!("{}.{}", e.version.0, e.version.1), cta]),
    ));
    out
}

/// What signals the TV takes, and what the box can send.
fn signal_lines(e: &Edid, d: &DisplayState) -> Vec<Line> {
    let mut out = Vec::new();
    hdr_line(&mut out, e, d);
    bit_depth_line(&mut out, e);
    let cta = e.cta.as_ref();
    if let Some(c) = cta {
        colour_lines(&mut out, c);
    }
    vrr_lines(&mut out, e, d);
    if let Some(c) = cta {
        hdmi_lines(&mut out, c);
    }
    out
}

/// HDR: the formats the TV takes, its luminance, and whether HDR video
/// switches it.
fn hdr_line(out: &mut Vec<Line>, e: &Edid, d: &DisplayState) {
    let h = &e.hdr;
    let mut formats = Vec::new();
    if h.pq {
        formats.push("HDR10".to_string());
    }
    if h.hdr10_plus {
        formats.push("HDR10+".into());
    }
    if h.dolby_vision {
        formats.push("Dolby Vision".into());
    }
    if h.hlg {
        formats.push("HLG".into());
    }
    let mut l = line(
        "HDR",
        if formats.is_empty() {
            tr!("None")
        } else {
            formats.join(" · ")
        },
    );
    l.header = tr!("WHAT THE TV TAKES");
    let lum = |v: Option<f32>, what: String| {
        v.map(|v| {
            format!(
                "{what} {} cd/m²",
                if v < 10.0 {
                    format!("{v:.2}")
                } else {
                    format!("{v:.0}")
                }
            )
        })
    };
    let lums: Vec<String> = [
        lum(h.max_luminance, tr!("max")),
        lum(h.max_frame_avg, tr!("frame average")),
        lum(h.min_luminance, tr!("min")),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut desc = Vec::new();
    if !lums.is_empty() {
        desc.push(tr!("Luminance: {}.", lums.join(", ")));
    }
    desc.push(
        if d.hdr_metadata {
            tr!("HDR video switches the TV to HDR.")
        } else {
            tr!("The driver can't send HDR metadata on this output.")
        },
    );
    l.description = desc.join(" ");
    out.push(l);
}

/// The bit depths the TV takes.
fn bit_depth_line(out: &mut Vec<Line>, e: &Edid) {
    // Bit depths: 8 always, plus deep colour; EDID 1.4 states the panel's.
    let mut depths = vec![8u32];
    let cta = e.cta.as_ref();
    if let Some(hdmi) = cta.and_then(|c| c.hdmi.as_ref()) {
        depths.extend(hdmi.deep_color.iter().map(|&b| b as u32 / 3));
    }
    if let Some(b) = e.bits_per_color {
        depths.push(b as u32);
    }
    depths.sort_unstable();
    depths.dedup();
    let mut l = line(tr!("Bit depth"), bits_label(&depths));
    let mut notes = Vec::new();
    if let Some(hdmi) = cta.and_then(|c| c.hdmi.as_ref()) {
        if !hdmi.deep_color.is_empty() {
            notes.push(
                if hdmi.deep_color_444 {
                    tr!("Deep colour in RGB and YCbCr 4:4:4.")
                } else {
                    tr!("Deep colour in RGB.")
                }
                .to_string(),
            );
        }
    }
    if let Some(hf) = cta.and_then(|c| c.hdmi_forum.as_ref()) {
        if !hf.deep_color_420.is_empty() {
            let b: Vec<u32> = hf.deep_color_420.iter().map(|&b| b as u32 / 3).collect();
            notes.push(tr!("YCbCr 4:2:0: {}.", bits_label(&b)));
        }
    }
    l.description = notes.join(" ");
    out.push(l);
}

/// The colour formats and colorimetry of the TV's CTA block.
fn colour_lines(out: &mut Vec<Line>, c: &Cta) {
    let mut f = vec!["RGB"];
    if c.ycbcr444 {
        f.push("YCbCr 4:4:4");
    }
    if c.ycbcr422 {
        f.push("YCbCr 4:2:2");
    }
    if c.ycbcr420 {
        f.push("YCbCr 4:2:0");
    }
    out.push(line(tr!("Colour formats"), f.join(" · ")));
    let gamut = if c.colorimetry.is_empty() {
        "BT.709".to_string()
    } else {
        format!("BT.709 · {}", c.colorimetry.join(" · "))
    };
    out.push(line(tr!("Colorimetry"), gamut));
}

/// VRR, and the refresh range the TV states.
fn vrr_lines(out: &mut Vec<Line>, e: &Edid, d: &DisplayState) {
    // Variable refresh rate: the TV's range, and whether the GPU can use it.
    let mut l = line(
        "VRR",
        match e.vrr {
            Some(v) => {
                let src = match v.source {
                    VrrSource::HdmiForum => "HDMI 2.1",
                    VrrSource::FreeSync => "FreeSync",
                };
                match v.max_hz {
                    Some(max) => tr!("{}–{} Hz · {}", v.min_hz, max, src),
                    // HDMI VRRmax 0: up to the refresh rate of the mode in use.
                    None => tr!("From {} Hz · {}", v.min_hz, src),
                }
            }
            None => tr!("None"),
        },
    );
    if e.vrr.is_some() {
        l.description = if d.vrr_capable {
            tr!("The GPU driver can drive VRR on this output.")
        } else {
            tr!("The GPU driver can't drive VRR on this output.")
        };
        if !d.vrr_capable {
            l.tone = 2;
        }
    }
    out.push(l);
    if let Some((min, max)) = e.range_limits {
        out.push(line(tr!("Refresh range"), tr!("{}–{} Hz", min, max)));
    }
}

/// The TV's HDMI version and link, its CEC address, and whether it
/// underscans.
fn hdmi_lines(out: &mut Vec<Line>, c: &Cta) {
    if c.hdmi.is_some() || c.hdmi_forum.is_some() {
        let version = if c.hdmi_forum.is_some() {
            "HDMI 2.x"
        } else {
            "HDMI 1.x"
        };
        let tmds = c
            .hdmi_forum
            .as_ref()
            .and_then(|h| h.max_tmds_mhz)
            .or(c.hdmi.as_ref().and_then(|h| h.max_tmds_mhz))
            .map(|m| tr!("TMDS {} MHz", m))
            .unwrap_or_default();
        let frl = c
            .hdmi_forum
            .as_ref()
            .and_then(|h| h.max_frl)
            .map(|(lanes, gbps)| tr!("FRL {} × {} Gbit/s", lanes, gbps))
            .unwrap_or_default();
        out.push(line("HDMI", join(&[version.into(), tmds, frl])));
        if let Some(hf) = &c.hdmi_forum {
            out.push(line(tr!("Auto low-latency mode"), yes_no(hf.allm)));
        }
        if let Some(h) = &c.hdmi {
            let a = h.physical_address;
            out.push(line(
                tr!("CEC physical address"),
                format!("{}.{}.{}.{}", a[0], a[1], a[2], a[3]),
            ));
        }
    }
    out.push(line(tr!("Underscans by default"), yes_no(c.underscan)));
}

pub fn audio_lines(status: Option<&AudioStatus>) -> Vec<Line> {
    let Some(st) = status else {
        let mut l = line(tr!("Audio"), tr!("Service not running"));
        l.tone = 2;
        return vec![l];
    };
    if st.outputs.is_empty() {
        return vec![line(tr!("Audio devices"), tr!("None"))];
    }
    let mut out = Vec::new();
    for o in &st.outputs {
        out.extend(device_lines(o, st.active.as_deref() == Some(o.id.as_str())));
    }
    out
}

fn device_lines(o: &AudioOutput, active: bool) -> Vec<Line> {
    let d = &o.details;
    let mut out = Vec::new();
    let connection = if d.connection.is_empty() {
        matte_settings::labels::output_kind(o.kind).to_string()
    } else {
        d.connection.clone()
    };
    let mut l = line(
        tr!("Connection"),
        join(&[connection, o.pcm.clone().unwrap_or_default()]),
    );
    l.header = o.name.to_uppercase();
    l.description = join(&[d.card.clone(), d.chip.clone().unwrap_or_default()]);
    out.push(l);
    out.push(line(
        tr!("State"),
        match (active, o.connected) {
            (true, _) => tr!("In use"),
            (false, true) => tr!("Connected"),
            (false, false) => tr!("Not connected"),
        },
    ));
    for f in &d.formats {
        let mut l = line(&f.name, format!("{} ch", f.channels));
        l.description = join(&[
            rates_label(&f.rates),
            bits_label(&f.bits),
            f.max_kbps
                .map(|k| tr!("up to {} kbit/s", k))
                .unwrap_or_default(),
        ]);
        out.push(l);
    }
    if !o.codecs.is_empty() {
        // The codec in use is the format above (with its rate and bits);
        // bluez-alsa doesn't report the bit rate.
        let mut l = line(tr!("Codecs offered"), o.codecs.join(", "));
        l.description = tr!("Both take these, in Auto's order.");
        out.push(l);
    }
    if !d.sample_formats.is_empty() {
        out.push(line(tr!("Sample formats"), d.sample_formats.join(", ")));
    }
    if !d.speakers.is_empty() {
        out.push(line(tr!("Speakers"), d.speakers.join(" ")));
    }
    if let Some(ms) = d.latency_ms {
        out.push(line(tr!("Reported latency"), format!("{ms} ms")));
    }
    let supported: Vec<&str> = o
        .supported_passthrough
        .iter()
        .map(|f| matte_settings::labels::passthrough_short(f))
        .collect();
    let mut l = line(
        tr!("Passthrough"),
        if supported.is_empty() {
            tr!("None")
        } else {
            supported.join(" · ")
        },
    );
    if !supported.is_empty() {
        let on: Vec<&str> = o
            .passthrough
            .iter()
            .map(|f| matte_settings::labels::passthrough_short(f))
            .collect();
        l.description = if on.is_empty() {
            tr!("Off with this device's settings.")
        } else {
            tr!("On with this device's settings: {}.", on.join(", "))
        };
    }
    out.push(l);
    out.push(line(
        tr!("PCM channels"),
        tr!("{} (device) · {} with its settings", o.device_max_channels, o.max_pcm_channels),
    ));
    out.push(line(
        tr!("Lip-sync delay"),
        if o.delay_ms == 0 {
            "0 ms".into()
        } else {
            format!("{:+} ms", o.delay_ms)
        },
    ));
    out
}

/// The hardware decoders and the API each is reached through; nothing
/// while they are being looked for.
pub fn decoder_lines(devices: Option<&[crate::decoders::Device]>) -> Vec<Line> {
    use crate::decoders::Api;
    let Some(devices) = devices else {
        return vec![];
    };
    if devices.is_empty() {
        let mut l = line(tr!("Hardware decoders"), tr!("None"));
        l.description = tr!("Video decodes on the CPU.");
        return vec![l];
    }
    let mut out = Vec::new();
    for d in devices {
        let mut l = line(d.api.label(), d.driver.clone());
        // One section a device, where there are several.
        if devices.len() > 1 {
            l.header = d.node.clone();
        }
        l.description = format!(
            "{} · {}",
            d.node,
            match d.api {
                Api::Va => "The player decodes with VA-API.",
                Api::V4l2Stateful | Api::V4l2Stateless =>
                    "The player doesn't use V4L2 decoders yet: video decodes on the CPU.",
            }
        );
        out.push(l);
        if d.codecs.is_empty() {
            out.push(line(tr!("Codecs"), tr!("None")));
        }
        for c in &d.codecs {
            // VA-API lists profiles ("Main · Main 10"), V4L2 a size.
            let profiles = c.detail.split(" · ").count();
            if d.api == Api::Va {
                let mut l = line(
                    &c.name,
                    match profiles {
                        1 => "1 profile".to_string(),
                        n => trn!("{n} profile" | "{n} profiles" % n),
                    },
                );
                l.description = c.detail.clone();
                out.push(l);
            } else {
                out.push(line(&c.name, c.detail.clone()));
            }
        }
    }
    out
}

pub fn bt_lines(status: Option<&matte_ipc::BtStatus>) -> Vec<Line> {
    let Some(st) = status else {
        let mut l = line("Bluetooth", tr!("Service not running"));
        l.tone = 2;
        return vec![l];
    };
    let Some(a) = &st.adapter else {
        return vec![line(tr!("Adapter"), tr!("None"))];
    };
    let mut out = vec![line(tr!("Adapter"), join(&[a.name.clone(), a.address.clone()]))];
    out.push(line(tr!("Powered"), yes_no(a.powered)));
    for d in &st.devices {
        let state = match (d.paired, d.connected) {
            (_, true) => tr!("Connected"),
            (true, false) => tr!("Paired"),
            (false, false) => tr!("Found"),
        };
        let mut l = line(&d.name, state);
        l.description = join(&[
            d.address.clone(),
            format!("{:?}", d.kind),
            if d.audio {
                tr!("A2DP sink")
            } else {
                String::new()
            },
            d.battery
                .map(|b| tr!("battery {}%", b))
                .unwrap_or_default(),
            d.rssi.map(|r| tr!("{} dBm", r)).unwrap_or_default(),
        ]);
        out.push(l);
    }
    out
}

pub fn battery_lines(list: &[matte_ipc::Battery]) -> Vec<Line> {
    list.iter()
        .map(|b| {
            let level = b.level.map_or(tr!("Unknown"), |l| l.label());
            let mut l = line(&b.name, level);
            l.description = join(&[
                b.id.clone(),
                format!("{:?}", b.kind),
                if b.charging {
                    "charging".into()
                } else {
                    String::new()
                },
            ]);
            l
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_grouped_by_resolution_largest_first() {
        let m = |w, h, r| Mode::new(w, h, r);
        let g = modes_by_size(&[
            m(1280, 720, 60.0),
            m(1920, 1080, 50.0),
            m(1920, 1080, 120.0),
            m(1920, 1080, 60.0),
            m(640, 480, 60.0),
        ]);
        let sizes: Vec<_> = g.iter().map(|(s, v)| (*s, v.len())).collect();
        assert_eq!(
            sizes,
            vec![((1920, 1080), 3), ((1280, 720), 1), ((640, 480), 1)]
        );
        assert_eq!(g[0].1[0].refresh, 120.0, "fastest first");
    }

    #[test]
    fn rates_and_bits() {
        assert_eq!(rates_label(&[32000, 44100, 48000]), "32, 44.1, 48 kHz");
        assert_eq!(bits_label(&[16, 20, 24]), "16, 20, 24-bit");
    }

    #[test]
    fn decoders_page() {
        use crate::decoders::{Api, Codec, Device};
        assert!(decoder_lines(None).is_empty(), "nothing while looking");
        let none = decoder_lines(Some(&[]));
        assert_eq!(
            (none[0].header.as_str(), none[0].value.as_str()),
            ("", "None")
        );
        let codec = |name: &str, detail: &str| Codec {
            name: name.into(),
            detail: detail.into(),
        };
        let lines = decoder_lines(Some(&[
            Device {
                api: Api::Va,
                node: "/dev/dri/renderD128".into(),
                driver: "Intel iHD driver".into(),
                codecs: vec![codec("HEVC", "Main · Main 10")],
            },
            Device {
                api: Api::V4l2Stateless,
                node: "/dev/video19".into(),
                driver: "rpi-hevc-dec".into(),
                codecs: vec![codec("HEVC", "Up to 4096 × 2304")],
            },
        ]));
        let got: Vec<(&str, &str, &str)> = lines
            .iter()
            .map(|l| (l.header.as_str(), l.label.as_str(), l.value.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                ("/dev/dri/renderD128", "VA-API", "Intel iHD driver"),
                ("", "HEVC", "2 profiles"),
                ("/dev/video19", "V4L2 stateless", "rpi-hevc-dec"),
                ("", "HEVC", "Up to 4096 × 2304"),
            ]
        );
        assert_eq!(lines[1].description, "Main · Main 10");
        assert!(lines[2].description.starts_with("/dev/video19 · "));
    }

    #[test]
    fn simulated_tv_page() {
        let e = matte_display::edid::parse(include_bytes!(
            "../../../../external/board/qemu/firmware/edid/matte-tv.bin"
        ))
        .unwrap();
        let d = DisplayState {
            connector: "Virtual-1".into(),
            tv_name: e.name.clone(),
            mode: Mode::new(1920, 1080, 60.0),
            ui_mode: Mode::new(1920, 1080, 60.0),
            auto_mode: Mode::new(1920, 1080, 60.0),
            offered: vec![Mode::new(1920, 1080, 60.0), Mode::new(1920, 1080, 50.0)],
            native: Some((1920, 1080)),
            hdr_pq: true,
            hdr_hlg: true,
            tv_vrr: Some((48.0, 60.0)),
            vrr_capable: false,
            video_planes: false,
            ui_renderer: "GPU · virgl, OpenGL ES 3.2".into(),
            ui_size: None,
            edid: Some(e),
            driver: "virtio_gpu".into(),
            max_bpc: None,
            hdr_metadata: false,
        };
        // The Display page, its Signal and its Resolutions.
        let lines: Vec<Line> = display_lines(Some(&d))
            .into_iter()
            .chain(signal_page_lines(Some(&d)))
            .chain(resolution_lines(Some(&d)))
            .collect();
        let get = |label: &str| {
            lines
                .iter()
                .find(|l| l.label == label)
                .map(|l| l.value.clone())
                .unwrap_or_default()
        };
        assert_eq!(get("UI drawn by"), "GPU");
        assert_eq!(get("HDR"), "HDR10 · HDR10+ · HLG");
        assert_eq!(get("Bit depth"), "8, 10, 12-bit");
        assert_eq!(get("Colour formats"), "RGB · YCbCr 4:4:4 · YCbCr 4:2:2");
        assert_eq!(get("VRR"), "From 48 Hz · HDMI 2.1");
        assert_eq!(get("HDMI"), "HDMI 2.x · TMDS 600 MHz");
        assert_eq!(get("E-AC-3"), "8 ch · Atmos");
        assert_eq!(get("1920 × 1080 (native)"), "2 rates");
        assert_eq!(lines[0].header, "MATTE TEST TV");
        assert_eq!(resolution_lines(Some(&d)).len(), 1, "one line a resolution");
    }
}
