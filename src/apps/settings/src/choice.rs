use super::*;

/// Settings with several values, each shown on the Choice screen.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ChoiceKind {
    Hdr,
    ToneMapping,
    FrameRate,
    /// Whether the CPU decodes video the hardware can't (decision 0063).
    SoftwareDecoding,
    /// The open audio device's settings.
    Surround,
    AudioDelay,
    PcmRate,
    PcmBits,
    PcmChannels,
    /// The open Bluetooth device's A2DP codec.
    Codec,
    /// Which device sound goes to.
    AudioOutput,
    ScreenSaver,
    PowerButton,
    /// The look of text subtitles (decision 0050).
    SubtitleSize,
    SubtitleColour,
    SubtitleBackground,
    SubtitleHdrBrightness,
    KeyboardLayout,
    /// One keyboard's own layout (its `InputDevice::key`).
    KeyboardLayoutOf(String),
    Resolution,
    RefreshRate,
    /// What to do with a saved or connected Wi-Fi network.
    Wifi(String),
    /// Whether to remove a saved VPN (its id).
    VpnRemove(String),
    /// Which system updates the box takes (decision 0054).
    UpdateChannel,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum ChoiceValue {
    Hdr(HdrMode),
    ToneMapping(ToneMapping),
    SoftwareDecoding(SoftwareDecoding),
    UpdateChannel(matte_api::update::Channel),
    FrameRate(FrameRateMatching),
    Surround(SurroundMode),
    AudioDelay(i32),
    /// PCM settings; 0 = Auto.
    PcmRate(u32),
    PcmBits(u32),
    PcmChannels(u32),
    /// None = Auto; else an index in the open device's `codecs`.
    Codec(Option<usize>),
    /// None = Auto; else an index in `audio_device_list()`.
    AudioOutput(Option<usize>),
    ScreenSaver(u32),
    PowerButton(PowerButton),
    SubtitleSize(SubtitleSize),
    SubtitleColour(SubtitleColour),
    SubtitleBackground(SubtitleBackground),
    SubtitleHdrBrightness(SubtitleHdrBrightness),
    KeyboardLayout(KeyboardLayout),
    /// The UI mode: the settings to save (None = Auto) and the TV's mode
    /// they give.
    UiMode {
        size: Option<(u32, u32)>,
        hz: Option<f64>,
        mode: Mode,
    },
    WifiConnect,
    WifiDisconnect,
    WifiForget,
    VpnRemove,
    /// Nothing: back to the page.
    Cancel,
}

#[derive(Debug, Clone)]
pub(super) struct ChoiceOption {
    pub(super) label: String,
    pub(super) description: String,
    /// Why it can't be chosen here; shown instead of the description.
    pub(super) unavailable: Option<String>,
    pub(super) value: ChoiceValue,
}

pub(super) struct ChoicePage {
    pub(super) title: String,
    pub(super) intro: String,
    pub(super) options: Vec<ChoiceOption>,
    /// The option in effect (unavailable saved values show as their fallback).
    pub(super) current: usize,
}

/// Choice screen geometry, matching ui/choice.slint.
/// A page's options for the window. `descriptions`: the Choice screen
/// shows what each option does; the quick settings list only why one
/// can't be chosen.
pub(super) fn choice_rows(page: &ChoicePage, descriptions: bool) -> Vec<ChoiceRow> {
    page.options
        .iter()
        .enumerate()
        .map(|(i, o)| ChoiceRow {
            label: o.label.as_str().into(),
            description: match &o.unavailable {
                Some(why) => why.as_str().into(),
                None if descriptions => o.description.as_str().into(),
                None => "".into(),
            },
            available: o.unavailable.is_none(),
            selected: i == page.current,
        })
        .collect()
}

pub(super) const CHOICE_VIEWPORT: f32 = 1080.0 - 184.0;
pub(super) fn choice_row_height(o: &ChoiceOption) -> f32 {
    if o.description.is_empty() && o.unavailable.is_none() {
        72.0
    } else {
        96.0
    }
}

pub(super) const SCREEN_SAVER_STEPS: [u32; 5] = [0, 5, 10, 30, 60];

impl Settings {
    // -------------------------------------------------------- choices ----

    /// Why HDR "Auto" can't work on this TV, if it can't.
    pub(super) fn hdr_unavailable(&self) -> Option<String> {
        let d = self.display()?;
        matte_display::caps::hdr_unavailable(&d.caps())
    }

    /// Why a frame-rate matching option can't work with this TV and GPU.
    pub(super) fn frame_rate_unavailable(&self, m: FrameRateMatching) -> Option<String> {
        let d = self.display();
        matte_display::caps::frame_rate_unavailable(
            d.as_ref().map(|d| d.caps()).as_ref(),
            self.display_policy.as_ref(),
            m,
        )
    }

    /// The matching setting as it applies here (`caps::effective_frame_rate_matching`).
    pub(super) fn effective_frame_rate_matching(&self) -> FrameRateMatching {
        let m = self.store.get().match_frame_rate;
        if self.frame_rate_unavailable(m).is_some() {
            FrameRateMatching::Off
        } else {
            m
        }
    }

    /// HDR as it applies here: Auto on a TV without HDR is Off.
    pub(super) fn effective_hdr(&self) -> HdrMode {
        match self.store.get().hdr {
            HdrMode::Auto if self.hdr_unavailable().is_some() => HdrMode::Off,
            h => h,
        }
    }

    /// The rate Auto gives at `size`: Auto's own at its resolution, else
    /// the TV's rate closest to it.
    pub(super) fn auto_at(d: &DisplayState, size: (u32, u32)) -> Option<Mode> {
        if size == d.auto_mode.size() {
            Some(d.auto_mode)
        } else {
            matte_display::modes::closest_rate(&d.offered, size, d.auto_mode.refresh)
        }
    }

    /// Resolution options: Auto, then every resolution the TV offers,
    /// largest first. The refresh rate setting is kept where the TV offers
    /// it at the new resolution, else it goes back to Auto.
    pub(super) fn resolution_options(&self) -> Vec<ChoiceOption> {
        let Some(d) = self.display() else {
            return vec![];
        };
        let hz = self.store.get().ui_refresh_hz;
        let at = |size: (u32, u32)| -> Option<(Option<f64>, Mode)> {
            let kept = hz.and_then(|hz| {
                matte_display::modes::find_refresh(
                    &matte_display::modes::rates_at(&d.offered, size),
                    hz,
                )
            });
            match kept {
                Some(m) => Some((hz, m)),
                None => Some((None, Self::auto_at(&d, size)?)),
            }
        };
        let mut v = Vec::new();
        if let Some((hz, mode)) = at(d.auto_mode.size()) {
            v.push(ChoiceOption {
                label: format!("Auto · {}", d.auto_mode.size_label()),
                description: "Picked from what your TV offers, by display-modes.toml.".into(),
                unavailable: None,
                value: ChoiceValue::UiMode {
                    size: None,
                    hz,
                    mode,
                },
            });
        }
        for size in matte_display::modes::resolutions(&d.offered) {
            let Some((hz, mode)) = at(size) else { continue };
            let rates = matte_display::modes::rates_at(&d.offered, size);
            let top = rates.last().map(|m| m.rate_label()).unwrap_or_default();
            // 16:9 labels say "1080p"; the description gives the pixels.
            let mut description = if mode.size_label().ends_with('p') {
                format!("{} × {}, up to {top}", size.0, size.1)
            } else {
                format!("Up to {top}")
            };
            if d.native == Some(size) {
                description = format!("Your TV's native resolution. {description}");
            }
            if size.0 * 9 != size.1 * 16 {
                description.push_str(". Not 16:9: the menus keep their shape, with black bars");
            }
            v.push(ChoiceOption {
                label: mode.size_label(),
                description,
                unavailable: None,
                value: ChoiceValue::UiMode {
                    size: Some(size),
                    hz,
                    mode,
                },
            });
        }
        v
    }

    /// Refresh rate options: Auto, then every rate the TV offers at the
    /// UI's resolution, fastest first.
    pub(super) fn refresh_options(&self) -> Vec<ChoiceOption> {
        let Some(d) = self.display() else {
            return vec![];
        };
        let size = d.ui_mode.size();
        let saved_size = self.store.get().ui_resolution;
        let mut v = Vec::new();
        if let Some(auto) = Self::auto_at(&d, size) {
            v.push(ChoiceOption {
                label: format!("Auto · {}", auto.rate_label()),
                description: "Picked from what your TV offers, by display-modes.toml.".into(),
                unavailable: None,
                value: ChoiceValue::UiMode {
                    size: saved_size,
                    hz: None,
                    mode: auto,
                },
            });
        }
        for mode in matte_display::modes::rates_at(&d.offered, size)
            .into_iter()
            .rev()
        {
            let description = if mode.refresh < 40.0 {
                "Menus animate less smoothly at this rate."
            } else {
                ""
            };
            v.push(ChoiceOption {
                label: mode.rate_label(),
                description: description.into(),
                unavailable: None,
                value: ChoiceValue::UiMode {
                    size: saved_size,
                    hz: Some(mode.refresh),
                    mode,
                },
            });
        }
        v
    }

    /// Everything the Choice screen shows for one setting.
    pub(super) fn choice_page(&self, kind: ChoiceKind) -> ChoicePage {
        if let ChoiceKind::Wifi(ssid) = &kind {
            return self.wifi_choice_page(ssid);
        }
        if let ChoiceKind::VpnRemove(id) = &kind {
            return self.vpn_remove_page(id);
        }
        let s = self.store.get();
        let at = self
            .display()
            .map(|d| d.ui_mode.rate_label())
            .unwrap_or_else(|| "the Refresh rate setting".into());
        let opt = |label: &str,
                   description: String,
                   unavailable: Option<String>,
                   value: ChoiceValue| ChoiceOption {
            label: label.into(),
            description,
            unavailable,
            value,
        };
        // The open device page's output, for its PCM choices.
        let pcm = self
            .audio_page
            .as_ref()
            .and_then(|id| self.audio.as_ref()?.outputs.iter().find(|o| &o.id == id));
        // Listed once: the options and the current one both need it.
        let audio_list = if kind == ChoiceKind::AudioOutput {
            self.audio_device_list()
        } else {
            vec![]
        };
        let (title, intro, options) = match kind {
            ChoiceKind::Hdr => (
                "HDR",
                "Whether the TV is switched to HDR for HDR video.",
                vec![
                    opt(
                        "Auto",
                        "HDR only while HDR video plays. Menus stay SDR.".into(),
                        self.hdr_unavailable(),
                        ChoiceValue::Hdr(HdrMode::Auto),
                    ),
                    opt(
                        "Off",
                        "Never switches the TV to HDR. HDR video is tone-mapped to SDR.".into(),
                        None,
                        ChoiceValue::Hdr(HdrMode::Off),
                    ),
                ],
            ),
            ChoiceKind::ToneMapping => (
                "Tone mapping",
                "How HDR video looks on a TV that isn't in HDR.",
                ToneMapping::ALL
                    .into_iter()
                    .map(|t| {
                        opt(
                            t.label(),
                            tone_mapping_description(t).into(),
                            None,
                            ChoiceValue::ToneMapping(t),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::SoftwareDecoding => {
                let (no_software, _) = self.no_software();
                (
                    "Software video decoding",
                    "Whether the processor decodes video the hardware can't. It can't keep up with every video.",
                    SoftwareDecoding::ALL
                        .into_iter()
                        .map(|m| {
                            opt(
                                m.label(),
                                software_decoding_description(m, &no_software),
                                None,
                                ChoiceValue::SoftwareDecoding(m),
                            )
                        })
                        .collect(),
                )
            }
            ChoiceKind::UpdateChannel => (
                "Update channel",
                "Which updates this box takes. It never goes back to an older version.",
                UPDATE_CHANNELS
                    .into_iter()
                    .map(|c| {
                        opt(
                            update_channel_label(c),
                            update_channel_description(c).into(),
                            None,
                            ChoiceValue::UpdateChannel(c),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::FrameRate => (
                "Match content frame rate",
                "How the output follows the frame rate of the video you watch.",
                vec![
                    opt(
                        "Always",
                        "The TV follows the video. It blanks for a moment.".into(),
                        self.frame_rate_unavailable(FrameRateMatching::Always),
                        ChoiceValue::FrameRate(FrameRateMatching::Always),
                    ),
                    opt(
                        "Seamless only",
                        "Follows the video with VRR, without blanking.".into(),
                        self.frame_rate_unavailable(FrameRateMatching::SeamlessOnly),
                        ChoiceValue::FrameRate(FrameRateMatching::SeamlessOnly),
                    ),
                    opt(
                        "Off",
                        format!("Video plays at {at}, the Refresh rate setting."),
                        None,
                        ChoiceValue::FrameRate(FrameRateMatching::Off),
                    ),
                ],
            ),
            ChoiceKind::Surround => (
                "Surround sound",
                "For surround sound, on this device.",
                [SurroundMode::Auto, SurroundMode::Pcm, SurroundMode::Stereo]
                    .into_iter()
                    .map(|m| {
                        opt(
                            m.label(),
                            surround_description(m).into(),
                            None,
                            ChoiceValue::Surround(m),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::AudioDelay => (
                "Audio delay",
                "Sound later (+) or earlier (−), for lip sync.",
                (matte_settings::AUDIO_DELAY_MIN_MS..=matte_settings::AUDIO_DELAY_MAX_MS)
                    .step_by(matte_settings::AUDIO_DELAY_STEP_MS as usize)
                    .map(|ms| {
                        let d = match ms {
                            0 => "In step with the picture, as the device reports it.",
                            _ => "",
                        };
                        opt(
                            &delay_label(ms),
                            d.into(),
                            None,
                            ChoiceValue::AudioDelay(ms),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::PcmRate => (
                "Sample rate",
                "When sound is decoded here.",
                std::iter::once(0)
                    .chain(pcm.map(|o| o.pcm_rates.clone()).unwrap_or_default())
                    .map(|r| {
                        opt(
                            &pcm_rate_label(r),
                            pcm_rate_description(r),
                            None,
                            ChoiceValue::PcmRate(r),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::PcmBits => (
                "Bit depth",
                "When sound is decoded here.",
                std::iter::once(0)
                    .chain(pcm.map(|o| o.pcm_bits.clone()).unwrap_or_default())
                    .map(|b| {
                        opt(
                            &pcm_bits_label(b),
                            pcm_bits_description(b),
                            None,
                            ChoiceValue::PcmBits(b),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::PcmChannels => {
                let choices = pcm.map(|o| o.pcm_channels.clone()).unwrap_or_default();
                let max = matte_settings::labels::channels(choices.last().copied().unwrap_or(2));
                (
                    "Channels",
                    "When sound is decoded here.",
                    std::iter::once(0)
                        .chain(choices)
                        .map(|c| {
                            let d = match c {
                                0 => format!("As many as the content has, up to {max}."),
                                2 => "Surround is mixed down to two channels.".into(),
                                c => format!(
                                    "Up to {}: content with more channels is mixed down.",
                                    matte_settings::labels::channels(c)
                                ),
                            };
                            opt(&pcm_channels_label(c), d, None, ChoiceValue::PcmChannels(c))
                        })
                        .collect(),
                )
            }
            ChoiceKind::Codec => {
                let codecs = pcm.map(|o| o.codecs.clone()).unwrap_or_default();
                let auto = self.bt_auto_codec(&codecs);
                (
                    "Codec",
                    "How sound travels to it. Sound stops a moment on a change.",
                    std::iter::once(opt(
                        "Auto",
                        match &auto {
                            Some(c) => format!("The best this device takes: {c} now. Order and codecs: bluetooth.toml."),
                            None => "The best this device takes, in the order bluetooth.toml gives.".into(),
                        },
                        None,
                        ChoiceValue::Codec(None),
                    ))
                    .chain(codecs.iter().enumerate().map(|(i, c)| opt(c, codec_description(c).into(), None, ChoiceValue::Codec(Some(i)))))
                    .collect(),
                )
            }
            ChoiceKind::AudioOutput => {
                let list = &audio_list;
                let latest = self.audio.as_ref().and_then(|a| {
                    // What Auto picks: audiod's choice when no device is preferred.
                    if s.audio_output.is_none() {
                        a.active.clone()
                    } else {
                        None
                    }
                });
                let auto_name =
                    latest.and_then(|id| list.iter().find(|d| d.0 == id).map(|d| d.1.clone()));
                let mut v = vec![opt(
                    &match auto_name {
                        Some(n) => format!("Auto · {n}"),
                        None => "Auto".into(),
                    },
                    "The device plugged in last.".into(),
                    None,
                    ChoiceValue::AudioOutput(None),
                )];
                for (i, (id, name, out)) in list.iter().enumerate() {
                    // A Bluetooth device that isn't connected can still be
                    // chosen: choosing it connects it.
                    let (description, unavailable) = match (out, self.bt_audio_connectable(id)) {
                        (Some(o), _) => (
                            matte_settings::labels::output_kind(o.kind).to_string(),
                            None,
                        ),
                        (None, Some(Ok(()))) => {
                            let busy = matte_settings::outputs::bt_address(id)
                                .and_then(|a| self.bt_device(a))
                                .is_some_and(|d| d.busy);
                            (
                                if busy {
                                    "Bluetooth · Connecting…"
                                } else {
                                    "Bluetooth · Not connected: choosing it connects it"
                                }
                                .to_string(),
                                None,
                            )
                        }
                        (None, Some(Err(why))) => (String::new(), Some(why)),
                        (None, None) => (
                            String::new(),
                            Some("Not connected. Plug it in to choose it.".to_string()),
                        ),
                    };
                    v.push(opt(
                        name,
                        description,
                        unavailable,
                        ChoiceValue::AudioOutput(Some(i)),
                    ));
                }
                (
                    "Audio output",
                    "Where sound goes. Each device keeps its own settings.",
                    v,
                )
            }
            ChoiceKind::ScreenSaver => (
                "Screen saver",
                "Screen off when idle. Not while video plays.",
                SCREEN_SAVER_STEPS
                    .iter()
                    .map(|&m| match m {
                        0 => opt(
                            "Never",
                            "The screen stays on.".into(),
                            None,
                            ChoiceValue::ScreenSaver(0),
                        ),
                        m => opt(
                            &format!("After {m} min"),
                            String::new(),
                            None,
                            ChoiceValue::ScreenSaver(m),
                        ),
                    })
                    .collect(),
            ),
            ChoiceKind::PowerButton => (
                "Power button",
                "Asleep, any button wakes the box.",
                PowerButton::ALL
                    .into_iter()
                    .map(|b| {
                        let description = match b {
                            PowerButton::Sleep => {
                                "The screen and the TV turn off; the box stays ready."
                            }
                            PowerButton::PowerOff => "The box shuts down at once.",
                            PowerButton::Menu => "Choose Sleep, Restart or Power off each time.",
                        };
                        opt(
                            b.label(),
                            description.into(),
                            None,
                            ChoiceValue::PowerButton(b),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::SubtitleSize => (
                "Subtitle size",
                "From the next title you play.",
                SubtitleSize::ALL
                    .into_iter()
                    .map(|v| opt(v.label(), String::new(), None, ChoiceValue::SubtitleSize(v)))
                    .collect(),
            ),
            ChoiceKind::SubtitleColour => (
                "Subtitle colour",
                "Plain text subtitles, from the next title.",
                SubtitleColour::ALL
                    .into_iter()
                    .map(|v| {
                        opt(
                            v.label(),
                            String::new(),
                            None,
                            ChoiceValue::SubtitleColour(v),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::SubtitleBackground => (
                "Subtitle background",
                "Plain text subtitles, from the next title.",
                SubtitleBackground::ALL
                    .into_iter()
                    .map(|v| {
                        let description = match v {
                            SubtitleBackground::Outline => "A thin black edge around the letters.",
                            SubtitleBackground::Shadow => "A soft shadow under the letters.",
                            SubtitleBackground::SemiTransparent => {
                                "A dark box; the picture shows through."
                            }
                            SubtitleBackground::Black => {
                                "Easiest to read; covers more of the picture."
                            }
                        };
                        opt(
                            v.label(),
                            description.into(),
                            None,
                            ChoiceValue::SubtitleBackground(v),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::SubtitleHdrBrightness => (
                "Subtitle brightness in HDR",
                "Every subtitle, disc ones too, while the TV is in HDR. From the next title.",
                SubtitleHdrBrightness::ALL
                    .into_iter()
                    .map(|v| {
                        let description = match v {
                            SubtitleHdrBrightness::Dim => "Half as bright: for a dark room.",
                            SubtitleHdrBrightness::SlightlyDim => "A little softer.",
                            SubtitleHdrBrightness::Default => {
                                "As bright as the TV shows SDR white."
                            }
                            SubtitleHdrBrightness::Bright => "Easier to read over bright scenes.",
                        };
                        opt(
                            v.label(),
                            format!("{description} {} nits.", v.nits()),
                            None,
                            ChoiceValue::SubtitleHdrBrightness(v),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::KeyboardLayout => (
                "Keyboard layout",
                "Layout for physical USB and Bluetooth keyboards.",
                KeyboardLayout::ALL
                    .into_iter()
                    .map(|layout| {
                        opt(
                            layout.label(),
                            String::new(),
                            None,
                            ChoiceValue::KeyboardLayout(layout),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::KeyboardLayoutOf(_) => (
                "Keyboard layout",
                "What this keyboard types. Each keyboard keeps its own.",
                KeyboardLayout::ALL
                    .into_iter()
                    .map(|layout| {
                        opt(
                            layout.label(),
                            String::new(),
                            None,
                            ChoiceValue::KeyboardLayout(layout),
                        )
                    })
                    .collect(),
            ),
            ChoiceKind::Wifi(_) | ChoiceKind::VpnRemove(_) => unreachable!("handled above"),
            ChoiceKind::Resolution => (
                "Resolution",
                "You'll confirm a new one. A black screen comes back by itself.",
                self.resolution_options(),
            ),
            ChoiceKind::RefreshRate => (
                "Refresh rate",
                "You'll confirm a new one. A black screen comes back by itself.",
                self.refresh_options(),
            ),
        };
        let current_value = match kind {
            ChoiceKind::Hdr => Some(ChoiceValue::Hdr(self.effective_hdr())),
            ChoiceKind::ToneMapping => Some(ChoiceValue::ToneMapping(s.tone_mapping)),
            ChoiceKind::SoftwareDecoding => {
                Some(ChoiceValue::SoftwareDecoding(s.software_decoding))
            }
            ChoiceKind::UpdateChannel => self
                .updater
                .as_ref()
                .map(|u| ChoiceValue::UpdateChannel(u.channel)),
            ChoiceKind::FrameRate => {
                Some(ChoiceValue::FrameRate(self.effective_frame_rate_matching()))
            }
            ChoiceKind::Surround => self
                .audio_page
                .as_ref()
                .map(|id| ChoiceValue::Surround(s.audio_device(id).surround)),
            ChoiceKind::AudioDelay => self
                .audio_page
                .as_ref()
                .map(|id| ChoiceValue::AudioDelay(s.audio_device(id).delay_ms)),
            ChoiceKind::PcmRate => self.audio_page.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmRate(pcm_effective(s.audio_device(id).pcm_rate, &o.pcm_rates))
            }),
            ChoiceKind::PcmBits => self.audio_page.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmBits(pcm_effective(s.audio_device(id).pcm_bits, &o.pcm_bits))
            }),
            ChoiceKind::PcmChannels => self.audio_page.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmChannels(pcm_effective(
                    s.audio_device(id).pcm_channels,
                    &o.pcm_channels,
                ))
            }),
            ChoiceKind::Codec => self.audio_page.as_ref().zip(pcm).map(|(id, o)| {
                let saved = s.audio_device(id).codec;
                ChoiceValue::Codec(
                    saved.and_then(|c| o.codecs.iter().position(|x| x.eq_ignore_ascii_case(&c))),
                )
            }),
            ChoiceKind::AudioOutput => Some(ChoiceValue::AudioOutput(
                s.audio_output
                    .as_ref()
                    .and_then(|p| audio_list.iter().position(|d| &d.0 == p)),
            )),
            ChoiceKind::ScreenSaver => Some(ChoiceValue::ScreenSaver(s.screen_saver_minutes)),
            ChoiceKind::PowerButton => Some(ChoiceValue::PowerButton(s.power_button)),
            ChoiceKind::SubtitleSize => Some(ChoiceValue::SubtitleSize(s.subtitle_size)),
            ChoiceKind::SubtitleColour => Some(ChoiceValue::SubtitleColour(s.subtitle_colour)),
            ChoiceKind::SubtitleBackground => {
                Some(ChoiceValue::SubtitleBackground(s.subtitle_background))
            }
            ChoiceKind::SubtitleHdrBrightness => Some(ChoiceValue::SubtitleHdrBrightness(
                s.subtitle_hdr_brightness,
            )),
            ChoiceKind::KeyboardLayout => Some(ChoiceValue::KeyboardLayout(s.keyboard_layout)),
            ChoiceKind::KeyboardLayoutOf(ref key) => Some(ChoiceValue::KeyboardLayout(
                s.keyboard_layout_of(Some(key.as_str())),
            )),
            ChoiceKind::Resolution
            | ChoiceKind::RefreshRate
            | ChoiceKind::Wifi(_)
            | ChoiceKind::VpnRemove(_) => None, // below / above
        };
        let current = match kind {
            // Auto (first) unless a setting is saved; then the option giving
            // the mode on screen.
            ChoiceKind::Resolution | ChoiceKind::RefreshRate => {
                let saved = if kind == ChoiceKind::Resolution {
                    s.ui_resolution.is_some()
                } else {
                    s.ui_refresh_hz.is_some()
                };
                let ui = self.display().map(|d| d.ui_mode);
                let same = |o: &ChoiceOption| match o.value {
                    ChoiceValue::UiMode { mode, .. } if kind == ChoiceKind::Resolution => {
                        Some(mode.size()) == ui.map(|u| u.size())
                    }
                    ChoiceValue::UiMode { mode, .. } => Some(mode) == ui,
                    _ => false,
                };
                if saved {
                    options
                        .iter()
                        .skip(1)
                        .position(same)
                        .map(|i| i + 1)
                        .unwrap_or(0)
                } else {
                    0
                }
            }
            _ => options
                .iter()
                .position(|o| Some(o.value) == current_value)
                .unwrap_or(0),
        };
        ChoicePage {
            title: title.into(),
            intro: intro.into(),
            options,
            current,
        }
    }

    pub(super) fn open_choice(&mut self, kind: ChoiceKind) {
        let page = self.choice_page(kind.clone());
        self.choice = Some(kind);
        // Action lists (Wi-Fi) have no current option: focus the first.
        self.nav.open_choice(if page.current == usize::MAX {
            0
        } else {
            page.current
        });
    }

    pub(super) fn choose(&mut self, i: usize) {
        let Some(kind) = self.choice.clone() else {
            return;
        };
        // The network's SSID, the VPN's id, or the keyboard's key.
        let target = match &kind {
            ChoiceKind::Wifi(s) | ChoiceKind::VpnRemove(s) | ChoiceKind::KeyboardLayoutOf(s) => {
                s.clone()
            }
            _ => String::new(),
        };
        let page = self.choice_page(kind.clone());
        let Some(o) = page.options.get(i) else { return };
        if o.unavailable.is_some() {
            return;
        }
        let res = match o.value {
            ChoiceValue::Hdr(v) => self.store.update(move |s| s.hdr = v),
            ChoiceValue::ToneMapping(v) => self.store.update(move |s| s.tone_mapping = v),
            ChoiceValue::SoftwareDecoding(v) => self.store.update(move |s| s.software_decoding = v),
            ChoiceValue::UpdateChannel(c) => {
                crate::services::update_call(
                    matte_api::update::SET_CHANNEL,
                    matte_api::update::SetChannel { channel: c },
                );
                // Shown at once; matte-updated's status follows.
                if let Some(u) = self.updater.as_mut() {
                    u.channel = c;
                }
                Ok(())
            }
            ChoiceValue::FrameRate(v) => self.store.update(move |s| s.match_frame_rate = v),
            ChoiceValue::Surround(v) => self.update_audio_device(move |d| d.surround = v),
            ChoiceValue::AudioDelay(v) => self.update_audio_device(move |d| d.delay_ms = v),
            ChoiceValue::PcmRate(v) => self.update_audio_device(move |d| d.pcm_rate = v),
            ChoiceValue::PcmBits(v) => self.update_audio_device(move |d| d.pcm_bits = v),
            ChoiceValue::PcmChannels(v) => self.update_audio_device(move |d| d.pcm_channels = v),
            ChoiceValue::Codec(i) => {
                let name = i.and_then(|i| {
                    let id = self.audio_page.as_ref()?;
                    self.audio
                        .as_ref()?
                        .outputs
                        .iter()
                        .find(|o| &o.id == id)?
                        .codecs
                        .get(i)
                        .cloned()
                });
                self.update_audio_device(move |d| d.codec = name.clone())
            }
            ChoiceValue::AudioOutput(dev) => self.set_audio_output(dev),
            ChoiceValue::ScreenSaver(v) => self.store.update(move |s| s.screen_saver_minutes = v),
            ChoiceValue::PowerButton(v) => self.store.update(move |s| s.power_button = v),
            ChoiceValue::SubtitleSize(v) => self.store.update(move |s| s.subtitle_size = v),
            ChoiceValue::SubtitleColour(v) => self.store.update(move |s| s.subtitle_colour = v),
            ChoiceValue::SubtitleBackground(v) => {
                self.store.update(move |s| s.subtitle_background = v)
            }
            ChoiceValue::SubtitleHdrBrightness(v) => {
                self.store.update(move |s| s.subtitle_hdr_brightness = v)
            }
            ChoiceValue::KeyboardLayout(v) if !target.is_empty() => self.store.update(move |s| {
                s.keyboard_layouts.insert(target.clone(), v);
            }),
            ChoiceValue::KeyboardLayout(v) => self.store.update(move |s| s.keyboard_layout = v),
            ChoiceValue::UiMode { size, hz, .. } => {
                if i != page.current {
                    self.pick_mode(size, hz);
                }
                Ok(())
            }
            ChoiceValue::WifiConnect => {
                self.net_request(NetRequest::WifiConnect {
                    ssid: target.clone(),
                    passphrase: None,
                });
                self.flash(format!("Connecting to {target}…"), 1);
                Ok(())
            }
            ChoiceValue::WifiDisconnect => {
                self.net_request(NetRequest::WifiDisconnect);
                Ok(())
            }
            ChoiceValue::WifiForget => {
                self.net_request(NetRequest::WifiForget {
                    ssid: target.clone(),
                });
                self.flash(format!("{target} forgotten"), 1);
                Ok(())
            }
            ChoiceValue::VpnRemove => self.vpn_remove(target),
            ChoiceValue::Cancel => Ok(()),
        };
        match res {
            // The step's question answered: the next one.
            Ok(()) if matches!(kind, ChoiceKind::KeyboardLayout | ChoiceKind::AudioOutput) => {
                self.setup_answered()
            }
            Ok(()) => {}
            Err(e) => self.save_failed(e),
        }
    }

    /// Try a resolution or refresh rate (from the Choice screen): the shell
    /// switches and asks the viewer to keep it (decision 0022), and saves
    /// it if kept.
    pub(super) fn pick_mode(&mut self, size: Option<(u32, u32)>, hz: Option<f64>) {
        self.app.system(SystemRequest::SetUiMode {
            resolution: size,
            refresh_hz: hz,
        });
    }
}
