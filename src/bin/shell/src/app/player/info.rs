//! The information panel: what plays, how it is decoded, the display and
//! the sound, line by line.

use super::*;

/// One line of the player's information panel.
#[derive(Debug, Clone, PartialEq)]
pub struct InfoLine {
    pub header: &'static str,
    pub label: &'static str,
    pub value: String,
    /// Something isn't as good as it could be (late frames, HDR shown as SDR...).
    pub warn: bool,
}

/// The passthrough format name audiod uses for a codec, if it has one.
pub(super) fn passthrough_format(codec: &str, profile: &str) -> Option<&'static str> {
    match codec {
        "ac3" => Some("ac3"),
        "eac3" => Some("eac3"),
        "truehd" | "mlp" => Some("truehd"),
        "dts" if profile.contains("MA") || profile.contains("HRA") => Some("dtshd-ma"),
        "dts" => Some("dts"),
        _ => None,
    }
}

pub(super) fn kbps_text(k: u32) -> String {
    if k >= 1000 {
        tr!("{} Mb/s", format!("{:.1}", k as f64 / 1000.0))
    } else {
        format!("{k} kb/s")
    }
}

impl Shell {
    /// The information panel's lines: values only.
    pub(in crate::app) fn player_info_lines(&self) -> Vec<InfoLine> {
        let mut out = Vec::new();
        let mut line = |header: &'static str, label: &'static str, value: String, warn: bool| {
            out.push(InfoLine {
                header,
                label,
                value,
                warn,
            });
        };
        let p = &self.player;
        let Some(st) = &p.stats else {
            line(tr_noop!("PLAYBACK"), tr_noop!("Status"), tr!("Waiting for the player"), false);
            return out;
        };
        let disp = self.display();
        let music = self.music_look();
        let many = p.info.as_ref().is_some_and(|i| i.audio_tracks.len() > 1);

        self.info_video(st, music, &mut line);
        self.info_display(&disp, music, &mut line);
        self.info_audio(st, music, many, &mut line);
        self.info_playback(st, &mut line);
        out
    }

    /// The video: its codec and format, how it is decoded and converted,
    /// and its frames.
    fn info_video(
        &self,
        st: &PlaybackStats,
        music: bool,
        line: &mut impl FnMut(&'static str, &'static str, String, bool),
    ) {
        match &st.video {
            Some(v) => {
                let codec = if v.profile.is_empty() {
                    codec_name(&v.codec)
                } else {
                    format!("{} · {}", codec_name(&v.codec), v.profile)
                };
                line(tr_noop!("VIDEO"), tr_noop!("Codec"), codec, false);
                line(
                    tr_noop!("VIDEO"),
                    tr_noop!("Picture"),
                    tr!("{} × {} · {} fps", v.width, v.height, format!("{:.3}", v.frame_rate))
                        .replace(".000 fps", " fps"),
                    false,
                );
                let transfer = match v.transfer.as_str() {
                    "smpte2084" => "PQ",
                    "arib-std-b67" => "HLG",
                    "" => "",
                    t => t,
                };
                let mut fmt = vec![tr!("{}-bit", v.bit_depth), v.pixel_format.clone()];
                if !v.primaries.is_empty() {
                    fmt.push(v.primaries.to_uppercase().replace("BT", "BT."));
                }
                if !transfer.is_empty() {
                    fmt.push(transfer.into());
                }
                if !v.range.is_empty() {
                    fmt.push(v.range.clone());
                }
                line(tr_noop!("VIDEO"), tr_noop!("Format"), fmt.join(" · "), false);
                if let Some(k) = v.bitrate_kbps.or(st.bitrate_kbps) {
                    line(tr_noop!("VIDEO"), tr_noop!("Bitrate"), kbps_text(k), false);
                }
                let decoder = if v.gpu {
                    let mut d = vec![tr!("VA-API")];
                    if !v.gpu_driver.is_empty() {
                        d.push(v.gpu_driver.trim_end_matches(" ()").to_string());
                    }
                    if !v.kernel_driver.is_empty() {
                        d.push(v.kernel_driver.clone());
                    }
                    d.join(" · ")
                } else {
                    match v.threads.max(1) {
                        1 => tr!("Software · 1 thread"),
                        n => tr!("Software · {} threads", n),
                    }
                };
                line(tr_noop!("VIDEO"), tr_noop!("Decoder"), decoder, false);
                if v.plane {
                    let note = if v.gpu {
                        tr!("{} on a display plane, to {} × {} by the display (no copy)", v.frame_format, v.output_width, v.output_height)
                    } else {
                        tr!("{} on a display plane, to {} × {} by the display", v.frame_format, v.output_width, v.output_height)
                    };
                    line(tr_noop!("VIDEO"), tr_noop!("Conversion"), note, false);
                } else {
                    let to = if self.hdr_on { "XRGB2101010" } else { "BGRX" };
                    let why = if !self.player.plane_refused.is_empty() {
                        tr!(" · the display refused its plane: {}", self.player.plane_refused)
                    } else if !v.plane_note.is_empty() {
                        format!(" · {}", v.plane_note)
                    } else {
                        String::new()
                    };
                    line(
                        tr_noop!("VIDEO"),
                        tr_noop!("Conversion"),
                        format!(
                            "{} → {to} {} × {} (CPU{why})",
                            v.frame_format, v.output_width, v.output_height
                        ),
                        false,
                    );
                }
                if !v.tone_mapping.is_empty() {
                    line(
                        tr_noop!("VIDEO"),
                        "HDR",
                        tr!("Tone-mapped to SDR · {}", v.tone_mapping),
                        false,
                    );
                }
                match self.host.video_totals() {
                    Some(t) => {
                        line(
                            tr_noop!("VIDEO"),
                            tr_noop!("Frames"),
                            match v.frames_skipped {
                                0 => tr!("{} shown · {} dropped · {} queued", t.shown, t.dropped, v.frames_queued),
                                s => tr!("{} shown · {} dropped · {} skipped (late) · {} queued", t.shown, t.dropped, s, v.frames_queued),
                            },
                            t.dropped + v.frames_skipped > t.shown / 100,
                        );
                        let avg = t.late_us_sum.checked_div(t.shown).unwrap_or(0) / 1000;
                        line(tr_noop!("VIDEO"), tr_noop!("Lateness"), tr!("{} ms average", avg), avg > 20);
                    }
                    None => line(
                        tr_noop!("VIDEO"),
                        tr_noop!("Frames"),
                        tr!("{} decoded", v.frames_decoded),
                        false,
                    ),
                }
            }
            None if music => {}
            None => line(tr_noop!("VIDEO"), tr_noop!("Video"), tr!("None"), false),
        }
    }

    /// The display: the output and its mode, rate matching, VRR, the
    /// signal and what HDR the TV takes. Nothing for music.
    fn info_display(
        &self,
        disp: &Option<Rc<DisplayState>>,
        music: bool,
        line: &mut impl FnMut(&'static str, &'static str, String, bool),
    ) {
        let p = &self.player;
        if music {
            // Music has nothing to do with the display.
        } else if let Some(d) = disp {
            let tv = d.tv_name.clone().unwrap_or_else(|| tr!("Unknown"));
            line(
                tr_noop!("DISPLAY"),
                tr_noop!("Output"),
                format!("{} · {tv}", d.connector),
                false,
            );
            line(tr_noop!("DISPLAY"), tr_noop!("Mode"), d.mode.label(), false);
            if !p.display_note.is_empty() {
                line(tr_noop!("DISPLAY"), tr_noop!("Rate match"), p.display_note.clone(), false);
            }
            let vrr = match (self.vrr_on, d.tv_vrr, d.vrr_capable) {
                (true, Some((lo, hi)), _) => tr!("On · {}–{} Hz", format!("{:.0}", lo), format!("{:.0}", hi)),
                (true, None, _) => tr!("On"),
                (false, Some((lo, hi)), true) => tr!("Off · {}–{} Hz available", format!("{:.0}", lo), format!("{:.0}", hi)),
                (false, Some(_), false) => tr!("Off · not supported by the GPU driver"),
                (false, None, _) => tr!("Off · not supported by the TV"),
            };
            line(tr_noop!("DISPLAY"), "VRR", vrr, false);
            let signal = if p.signal_note.is_empty() {
                "SDR · 8-bit RGB".to_string()
            } else {
                p.signal_note.clone()
            };
            line(tr_noop!("DISPLAY"), tr_noop!("Signal"), signal, false);
            let tv_hdr = match (d.hdr_pq, d.hdr_hlg) {
                (true, true) => "HDR10 · HLG".into(),
                (true, false) => "HDR10".into(),
                (false, true) => "HLG".into(),
                _ => tr!("None"),
            };
            line(tr_noop!("DISPLAY"), tr_noop!("TV HDR"), tv_hdr, false);
        } else {
            line(tr_noop!("DISPLAY"), tr_noop!("Output"), tr!("None"), false);
        }
    }

    /// The sound: the track, the device, decoding or passthrough, and the
    /// delays.
    fn info_audio(
        &self,
        st: &PlaybackStats,
        music: bool,
        many: bool,
        line: &mut impl FnMut(&'static str, &'static str, String, bool),
    ) {
        let p = &self.player;
        match &st.audio {
            Some(a) => {
                let mut t = vec![codec_name(&a.codec)];
                if !a.profile.is_empty() && !codec_name(&a.codec).contains(&a.profile) {
                    t.push(a.profile.clone());
                }
                t.push(if a.layout.is_empty() {
                    format!("{} ch", a.channels)
                } else {
                    a.layout.clone()
                });
                t.push(matte_settings::labels::rate(a.sample_rate));
                if let Some(k) = a.bitrate_kbps {
                    t.push(kbps_text(k));
                }
                if let Some(which) = self.audio_track_summary().filter(|_| !music || many) {
                    line(tr_noop!("AUDIO"), tr_noop!("Language"), which, false);
                }
                if let Some(i) = p.info.as_ref().filter(|i| i.sample_bits > 0) {
                    t.push(tr!("{}-bit", i.sample_bits));
                }
                line(tr_noop!("AUDIO"), tr_noop!("Track"), t.join(" · "), false);
                let out = self.audio.as_ref().and_then(|s| {
                    s.outputs
                        .iter()
                        .find(|o| o.pcm.is_some() && o.pcm == a.device)
                });
                match (&a.device, out) {
                    (Some(dev), Some(o)) => {
                        let name = self.store.get().audio_name(&o.id, &o.name);
                        line(
                            tr_noop!("AUDIO"),
                            tr_noop!("Device"),
                            format!(
                                "{name} · {} · {dev}",
                                matte_settings::labels::output_kind(o.kind)
                            ),
                            false,
                        )
                    }
                    (Some(dev), None) => line(tr_noop!("AUDIO"), tr_noop!("Device"), dev.clone(), false),
                    (None, _) => line(tr_noop!("AUDIO"), tr_noop!("Device"), tr!("None"), true),
                }
                let passing = a.output_format.starts_with("IEC 61937");
                if passing {
                    line(
                        tr_noop!("AUDIO"),
                        tr_noop!("Decoding"),
                        tr!("None: sent as is, {} · {} ch · {}", a.output_format, a.output_channels, matte_settings::labels::rate(a.output_rate)),
                        false,
                    );
                } else {
                    let mut dec = tr!("Software → PCM {} · {} ch · {}", a.output_format, a.output_channels, matte_settings::labels::rate(a.output_rate));
                    if a.output_channels < a.channels {
                        dec.push_str(&tr!(" · downmix from {} ch", a.channels));
                    }
                    line(tr_noop!("AUDIO"), tr_noop!("Decoding"), dec, false);
                }
                let pass = match (passthrough_format(&a.codec, &a.profile), out) {
                    (None, _) => tr!("n/a"),
                    _ if passing => tr!("Yes: the device decodes it"),
                    (Some(_), None) => tr!("No"),
                    (Some(f), Some(o)) if o.passthrough.iter().any(|x| x == f) => tr!("Starting"),
                    (Some(f), Some(o)) if o.supported_passthrough.iter().any(|x| x == f) => {
                        tr!("Off in device settings")
                    }
                    (Some(_), Some(_)) => tr!("Not supported by the device"),
                };
                if !music || pass != "n/a" {
                    line(tr_noop!("AUDIO"), tr_noop!("Passthrough"), pass, false);
                }
                if a.device.is_some() {
                    line(
                        tr_noop!("AUDIO"),
                        tr_noop!("Buffer"),
                        format!("{} ms", a.device_delay_ms),
                        false,
                    );
                    if !music {
                        line(tr_noop!("AUDIO"), tr_noop!("Lip-sync"), format!("{} ms", a.lipsync_ms), false);
                    }
                }
            }
            None => line(tr_noop!("AUDIO"), tr_noop!("Track"), tr!("None"), false),
        }
    }

    /// The playback: its clock, the source, the container and subtitles.
    fn info_playback(
        &self,
        st: &PlaybackStats,
        line: &mut impl FnMut(&'static str, &'static str, String, bool),
    ) {
        let p = &self.player;
        line(
            tr_noop!("PLAYBACK"),
            tr_noop!("Clock"),
            if st.clock == "sound" {
                tr!("Audio")
            } else {
                tr!("System")
            },
            false,
        );
        let source = p
            .info
            .as_ref()
            .map(|i| i.uri.trim_start_matches("file://").to_string())
            .unwrap_or_default();
        if !source.is_empty() {
            line(tr_noop!("PLAYBACK"), tr_noop!("Source"), source, false);
        }
        let mut c = st.container.clone();
        if let Some(k) = st.bitrate_kbps {
            c.push_str(&format!(" · {}", kbps_text(k)));
        }
        line(tr_noop!("PLAYBACK"), tr_noop!("Container"), c, false);
        if let Some(subs) = self.subtitle_summary() {
            line(tr_noop!("PLAYBACK"), tr_noop!("Subtitles"), subs, false);
        }
    }
}
