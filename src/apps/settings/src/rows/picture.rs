//! The Picture page, and its Advanced pages.

use super::*;

impl Settings {
    /// Picture: HDR and how video follows the TV, then the TV.
    pub(crate) fn picture_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let disp = self.display();
        let mut rows = Rows::default();

        let hdr = self.effective_hdr();
        let r = rows.push(RowId::Choice(ChoiceKind::Hdr), "HDR", hdr.label());
        r.description = match hdr {
            HdrMode::Auto => tr!("HDR only while HDR video plays. Menus stay SDR."),
            HdrMode::Off => tr!("Never switch the TV to HDR; HDR video is tone-mapped."),
        }
        .into();

        let tone = s.tone_mapping;
        let r = rows.push(
            RowId::Choice(ChoiceKind::ToneMapping),
            tr!("Tone mapping"),
            tone.label(),
        );
        r.description = tone_mapping_description(tone).into();

        let matching = self.effective_frame_rate_matching();
        rows.push(
            RowId::Choice(ChoiceKind::FrameRate),
            tr!("Match content frame rate"),
            matching.label(),
        )
        .description = match matching {
            FrameRateMatching::Always => {
                tr!("The TV follows the video. It blanks for a moment.")
            }
            FrameRateMatching::SeamlessOnly => {
                tr!("Follows the video with VRR, without blanking.")
            }
            FrameRateMatching::Off => match &disp {
                Some(d) => tr!("Video plays at {}, the menus' refresh rate.", d.ui_mode.rate_label()),
                None => tr!("Video plays at the menus' refresh rate."),
            },
        }
        .into();
        if let Some(d) = &disp {
            let hdr = match (d.hdr_pq, d.hdr_hlg) {
                (true, true) => "HDR10, HLG".into(),
                (true, false) => "HDR10".into(),
                (false, true) => "HLG".into(),
                _ => tr!("SDR only"),
            };
            let vrr = match (d.tv_vrr, d.vrr_capable) {
                (Some((lo, hi)), true) => tr!(" · VRR {}–{} Hz", format!("{:.0}", lo), format!("{:.0}", hi)),
                (Some((lo, hi)), false) => {
                    tr!(" · VRR {}–{} Hz (not usable with this GPU)", format!("{:.0}", lo), format!("{:.0}", hi))
                }
                (None, _) => " · no VRR".into(),
            };
            let r = rows.info(
                "TV",
                d.tv_name.clone().unwrap_or_else(|| d.connector.clone()),
            );
            r.header = "TV".into();
            r.description = trn!(
                "{0} · {n} mode offered · {1}{2}" | "{0} · {n} modes offered · {1}{2}" % d.offered.len(),
                d.connector,
                hdr,
                vrr
            )
            .into();
        }

        // Last: nobody needs it every day.
        let r = rows.push(RowId::Page(Page::PictureAdvanced), tr!("Advanced"), "");
        r.header = tr!("MORE").into();
        r.description =
            tr!("The menus' resolution and refresh rate, refresh rate multiples, software decoding").into();
        rows.finish()
    }

    /// Picture > Advanced: what hardly anyone needs to change.
    pub(crate) fn picture_advanced_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let disp = self.display();
        let mut rows = Rows::default();

        let value = match (&disp, s.ui_resolution) {
            (Some(d), None) => tr!("Auto · {}", d.ui_mode.size_label()),
            (Some(d), Some(_)) => d.ui_mode.size_label(),
            (None, None) => tr!("Auto"),
            (None, Some((w, h))) => Mode::new(w, h, 0.0).size_label(),
        };
        let r = rows.push(RowId::Resolution, tr!("Resolution"), value);
        r.header = tr!("MENUS").into();
        r.description = tr!("From the ones your TV offers.").into();

        let value = match (&disp, s.ui_refresh_hz) {
            (Some(d), None) => tr!("Auto · {}", d.ui_mode.rate_label()),
            (Some(d), Some(_)) => d.ui_mode.rate_label(),
            (None, None) => tr!("Auto"),
            (None, Some(hz)) => Mode::new(0, 0, hz).rate_label(),
        };
        rows.push(RowId::RefreshRate, tr!("Refresh rate"), value)
            .description = tr!("Video may switch to its own rate, then back.").into();

        // Nothing to choose at 1080p and below, or where the CPU draws.
        let drawn = disp
            .as_ref()
            .filter(|d| d.ui_mode.height > 1080)
            .and_then(|d| d.ui_size);
        if let Some((w, h)) = drawn {
            let sharp = s.menu_sharpness;
            let value = match sharp {
                MenuSharpness::Auto => tr!("Auto · {}", Mode::new(w, h, 0.0).size_label()),
                _ => sharp.label(),
            };
            rows.push(
                RowId::Choice(ChoiceKind::MenuSharpness),
                tr!("Menu sharpness"),
                value,
            )
            .description = menu_sharpness_description(sharp).into();
        }

        let matching = self.effective_frame_rate_matching();
        let r = rows.push(
            RowId::PreferRefreshMultiples,
            tr!("Prefer refresh rate multiples"),
            "",
        );
        r.header = tr!("VIDEO").into();
        r.kind = kind::SWITCH;
        r.disabled = matching == FrameRateMatching::Off;
        // Greyed out, it does nothing: shown off, whatever is saved.
        r.on = s.prefer_refresh_multiples && !r.disabled;
        r.description = if r.disabled {
            tr!("Needs Match content frame rate.")
        } else if r.on {
            tr!("24 fps plays at 72 or 120 Hz if the TV offers it: menus stay smooth.")
        } else {
            tr!("Video plays at its own rate, even 24 Hz, where menus stutter.")
        }
        .into();

        let (no_software, _) = self.no_software();
        let mode = s.software_decoding;
        let r = rows.push(
            RowId::Page(Page::SoftwareDecoding),
            tr!("Software video decoding"),
            mode.label(),
        );
        r.header = tr!("DECODING").into();
        r.description = software_decoding_description(mode, &no_software).into();
        rows.finish()
    }

    /// Picture > Advanced > Software video decoding: whether the processor
    /// decodes what the hardware can't, and which codecs.
    pub(crate) fn software_decoding_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let mut rows = Rows::default();
        // Decision 0063: the CPU decodes what the hardware can't, or not.
        let (no_software, viewer_sets) = self.no_software();
        let mode = s.software_decoding;
        let r = rows.push(
            RowId::Choice(ChoiceKind::SoftwareDecoding),
            tr!("Software video decoding"),
            mode.label(),
        );
        r.description = software_decoding_description(mode, &no_software).into();
        // A PC: the viewer says which codecs the processor keeps up with.
        if mode == SoftwareDecoding::Partial && viewer_sets {
            for (i, (codec, label)) in matte_policy::SOFTWARE_CODECS.iter().enumerate() {
                let r = rows.push(RowId::SoftwareCodec(codec.to_string()), label, "");
                r.kind = kind::SWITCH;
                r.on = !no_software.iter().any(|c| c == codec);
                if i == 0 {
                    r.header = tr!("SOFTWARE DECODING").into();
                    r.description = tr!("Off: plays only when the hardware decodes it.").into();
                }
            }
        }
        rows.finish()
    }
}
