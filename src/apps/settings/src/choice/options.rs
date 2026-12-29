//! Each setting's title, intro and options on the Choice screen.

use super::*;

/// A Choice page's title, intro and options.
type Choices = (String, String, Vec<ChoiceOption>);

fn opt(
    label: impl AsRef<str>,
    description: String,
    unavailable: Option<String>,
    value: ChoiceValue,
) -> ChoiceOption {
    ChoiceOption {
        label: label.as_ref().into(),
        description,
        unavailable,
        value,
    }
}

impl Settings {
    /// The title, intro and options for `kind`. `pcm`: the open device
    /// page's output; `audio_list`: `audio_device_list()` for Audio output.
    pub(super) fn choices(
        &self,
        kind: &ChoiceKind,
        pcm: Option<&AudioOutput>,
        audio_list: &[(String, String, Option<&AudioOutput>)],
    ) -> Choices {
        match kind {
            ChoiceKind::Hdr => self.hdr_choices(),
            ChoiceKind::ToneMapping => self.tone_mapping_choices(),
            ChoiceKind::MenuSharpness => self.menu_sharpness_choices(),
            ChoiceKind::SoftwareDecoding => self.software_decoding_choices(),
            ChoiceKind::UpdateChannel => self.update_channel_choices(),
            ChoiceKind::FrameRate => self.frame_rate_choices(),
            ChoiceKind::Surround => self.surround_choices(),
            ChoiceKind::AudioDelay => self.audio_delay_choices(),
            ChoiceKind::PcmRate => self.pcm_rate_choices(pcm),
            ChoiceKind::PcmBits => self.pcm_bits_choices(pcm),
            ChoiceKind::PcmChannels => self.pcm_channels_choices(pcm),
            ChoiceKind::Codec => self.codec_choices(pcm),
            ChoiceKind::AudioOutput => self.audio_output_choices(audio_list),
            ChoiceKind::ScreenSaver => self.screen_saver_choices(),
            ChoiceKind::SleepAfter => self.sleep_after_choices(),
            ChoiceKind::PowerButton => self.power_button_choices(),
            ChoiceKind::SubtitleSize => self.subtitle_size_choices(),
            ChoiceKind::SubtitleColour => self.subtitle_colour_choices(),
            ChoiceKind::SubtitleBackground => self.subtitle_background_choices(),
            ChoiceKind::SubtitleHdrBrightness => self.subtitle_hdr_brightness_choices(),
            ChoiceKind::KeyboardLayout => self.keyboard_layout_choices(),
            ChoiceKind::KeyboardLayoutOf(_) => self.keyboard_layout_of_choices(),
            ChoiceKind::Language => self.ui_language_choices(),
            ChoiceKind::Wifi(_) | ChoiceKind::VpnRemove(_) => unreachable!("handled above"),
            ChoiceKind::Resolution => (
                tr!("Resolution"),
                tr!("You'll confirm a new one. A black screen comes back by itself."),
                self.resolution_options(),
            ),
            ChoiceKind::RefreshRate => (
                tr!("Refresh rate"),
                tr!("You'll confirm a new one. A black screen comes back by itself."),
                self.refresh_options(),
            ),
        }
    }

    /// HDR: Auto or Off.
    fn hdr_choices(&self) -> Choices {
        (
            String::from("HDR"),
            tr!("Whether the TV is switched to HDR for HDR video."),
            vec![
                opt(
                    tr!("Auto"),
                    tr!("HDR only while HDR video plays. Menus stay SDR."),
                    self.hdr_unavailable(),
                    ChoiceValue::Hdr(HdrMode::Auto),
                ),
                opt(
                    tr!("Off"),
                    tr!("Never switches the TV to HDR. HDR video is tone-mapped to SDR."),
                    None,
                    ChoiceValue::Hdr(HdrMode::Off),
                ),
            ],
        )
    }

    /// How HDR video is tone-mapped to SDR.
    fn tone_mapping_choices(&self) -> Choices {
        (
            tr!("Tone mapping"),
            tr!("How HDR video looks on a TV that isn't in HDR."),
            ToneMapping::ALL
                .into_iter()
                .map(|t| {
                    opt(
                        t.label(),
                        tone_mapping_description(t),
                        None,
                        ChoiceValue::ToneMapping(t),
                    )
                })
                .collect(),
        )
    }

    /// The size the menus are drawn at.
    fn menu_sharpness_choices(&self) -> Choices {
        (
            tr!("Menu sharpness"),
            tr!("The resolution menus are drawn at, then scaled to the TV's. Video isn't affected."),
            MenuSharpness::ALL
                .into_iter()
                .map(|m| {
                    opt(
                        m.label(),
                        menu_sharpness_description(m),
                        None,
                        ChoiceValue::MenuSharpness(m),
                    )
                })
                .collect(),
        )
    }

    /// Whether the CPU decodes what the hardware can't.
    fn software_decoding_choices(&self) -> Choices {
        let (no_software, _) = self.no_software();
        (
            tr!("Software video decoding"),
            tr!("Whether the processor decodes video the hardware can't. It can't keep up with every video."),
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

    /// The update channels.
    fn update_channel_choices(&self) -> Choices {
        (
            tr!("Update channel"),
            tr!("Which updates this box takes. It never goes back to an older version."),
            UPDATE_CHANNELS
                .into_iter()
                .map(|c| {
                    opt(
                        update_channel_label(c),
                        update_channel_description(c),
                        None,
                        ChoiceValue::UpdateChannel(c),
                    )
                })
                .collect(),
        )
    }

    /// Frame-rate matching.
    fn frame_rate_choices(&self) -> Choices {
        let at = self
            .display()
            .map(|d| d.ui_mode.rate_label())
            .unwrap_or_else(|| tr!("the Refresh rate setting"));
        (
            tr!("Match content frame rate"),
            tr!("How the output follows the frame rate of the video you watch."),
            vec![
                opt(
                    tr!("Always"),
                    tr!("The TV follows the video. It blanks for a moment."),
                    self.frame_rate_unavailable(FrameRateMatching::Always),
                    ChoiceValue::FrameRate(FrameRateMatching::Always),
                ),
                opt(
                    tr!("Seamless only"),
                    tr!("Follows the video with VRR, without blanking."),
                    self.frame_rate_unavailable(FrameRateMatching::SeamlessOnly),
                    ChoiceValue::FrameRate(FrameRateMatching::SeamlessOnly),
                ),
                opt(
                    tr!("Off"),
                    tr!("Video plays at {}, the Refresh rate setting.", at),
                    None,
                    ChoiceValue::FrameRate(FrameRateMatching::Off),
                ),
            ],
        )
    }

    /// The open audio device's surround mode.
    fn surround_choices(&self) -> Choices {
        (
            tr!("Surround sound"),
            tr!("For surround sound, on this device."),
            [SurroundMode::Auto, SurroundMode::Pcm, SurroundMode::Stereo]
                .into_iter()
                .map(|m| {
                    opt(
                        m.label(),
                        surround_description(m),
                        None,
                        ChoiceValue::Surround(m),
                    )
                })
                .collect(),
        )
    }

    /// The open audio device's delay, a step each.
    fn audio_delay_choices(&self) -> Choices {
        (
            tr!("Audio delay"),
            tr!("Sound later (+) or earlier (−), for lip sync."),
            (matte_settings::AUDIO_DELAY_MIN_MS..=matte_settings::AUDIO_DELAY_MAX_MS)
                .step_by(matte_settings::AUDIO_DELAY_STEP_MS as usize)
                .map(|ms| {
                    let d = match ms {
                        0 => tr!("In step with the picture, as the device reports it."),
                        _ => String::new(),
                    };
                    opt(
                        delay_label(ms),
                        d,
                        None,
                        ChoiceValue::AudioDelay(ms),
                    )
                })
                .collect(),
        )
    }

    /// Auto, then the sample rates `pcm` takes.
    fn pcm_rate_choices(&self, pcm: Option<&AudioOutput>) -> Choices {
        (
            tr!("Sample rate"),
            tr!("When sound is decoded here."),
            std::iter::once(0)
                .chain(pcm.map(|o| o.pcm_rates.clone()).unwrap_or_default())
                .map(|r| {
                    opt(
                        pcm_rate_label(r),
                        pcm_rate_description(r),
                        None,
                        ChoiceValue::PcmRate(r),
                    )
                })
                .collect(),
        )
    }

    /// Auto, then the bit depths `pcm` takes.
    fn pcm_bits_choices(&self, pcm: Option<&AudioOutput>) -> Choices {
        (
            tr!("Bit depth"),
            tr!("When sound is decoded here."),
            std::iter::once(0)
                .chain(pcm.map(|o| o.pcm_bits.clone()).unwrap_or_default())
                .map(|b| {
                    opt(
                        pcm_bits_label(b),
                        pcm_bits_description(b),
                        None,
                        ChoiceValue::PcmBits(b),
                    )
                })
                .collect(),
        )
    }

    /// Auto, then the channel counts `pcm` takes.
    fn pcm_channels_choices(&self, pcm: Option<&AudioOutput>) -> Choices {
        let choices = pcm.map(|o| o.pcm_channels.clone()).unwrap_or_default();
        let max = matte_settings::labels::channels(choices.last().copied().unwrap_or(2));
        (
            tr!("Channels"),
            tr!("When sound is decoded here."),
            std::iter::once(0)
                .chain(choices)
                .map(|c| {
                    let d = match c {
                        0 => tr!("As many as the content has, up to {}.", max),
                        2 => tr!("Surround is mixed down to two channels."),
                        c => tr!("Up to {}: content with more channels is mixed down.", matte_settings::labels::channels(c)),
                    };
                    opt(pcm_channels_label(c), d, None, ChoiceValue::PcmChannels(c))
                })
                .collect(),
        )
    }

    /// Auto, then the Bluetooth codecs `pcm` takes.
    fn codec_choices(&self, pcm: Option<&AudioOutput>) -> Choices {
        let codecs = pcm.map(|o| o.codecs.clone()).unwrap_or_default();
        let auto = self.bt_auto_codec(&codecs);
        (
            tr!("Codec"),
            tr!("How sound travels to it. Sound stops a moment on a change."),
            std::iter::once(opt(
                tr!("Auto"),
                match &auto {
                    Some(c) => tr!("The best this device takes: {} now. Order and codecs: bluetooth.toml.", c),
                    None => tr!("The best this device takes, in the order bluetooth.toml gives."),
                },
                None,
                ChoiceValue::Codec(None),
            ))
            .chain(codecs.iter().enumerate().map(|(i, c)| opt(c, codec_description(c), None, ChoiceValue::Codec(Some(i)))))
            .collect(),
        )
    }

    /// Auto, then every device in `list` (`audio_device_list`).
    fn audio_output_choices(&self, list: &[(String, String, Option<&AudioOutput>)]) -> Choices {
        let s = self.store.get();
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
                Some(n) => tr!("Auto · {}", n),
                None => tr!("Auto"),
            },
            tr!("The device plugged in last."),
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
                            tr!("Bluetooth · Connecting…")
                        } else {
                            tr!("Bluetooth · Not connected: choosing it connects it")
                        }
                        .to_string(),
                        None,
                    )
                }
                (None, Some(Err(why))) => (String::new(), Some(why)),
                (None, None) => (
                    String::new(),
                    Some(tr!("Not connected. Plug it in to choose it.")),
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
            tr!("Audio output"),
            tr!("Where sound goes. Each device keeps its own settings."),
            v,
        )
    }

    /// Never, then each of [`SCREEN_SAVER_STEPS`].
    fn screen_saver_choices(&self) -> Choices {
        (
            tr!("Screen saver"),
            tr!("The time on a black screen, when nobody uses the box. Not while video plays."),
            SCREEN_SAVER_STEPS
                .iter()
                .map(|&m| match m {
                    0 => opt(
                        tr!("Never"),
                        tr!("The screen stays as it is."),
                        None,
                        ChoiceValue::ScreenSaver(0),
                    ),
                    m => opt(
                        tr!("After {} min", m),
                        String::new(),
                        None,
                        ChoiceValue::ScreenSaver(m),
                    ),
                })
                .collect(),
        )
    }

    /// Never, then each of [`SLEEP_AFTER_STEPS`].
    fn sleep_after_choices(&self) -> Choices {
        let saver = self.store.get().screen_saver_minutes > 0;
        (
            tr!("Sleep"),
            if saver {
                tr!("Counted from the screen saver. The TV turns off too. Not while video or music plays.")
            } else {
                tr!("Counted from the last key pressed. The TV turns off too. Not while video or music plays.")
            },
            SLEEP_AFTER_STEPS
                .iter()
                .map(|&m| {
                    let (label, about) = match m {
                        0 => (tr!("Never"), tr!("The box stays on.")),
                        m => (tr!("After {} min", m), String::new()),
                    };
                    opt(label, about, None, ChoiceValue::SleepAfter(m))
                })
                .collect(),
        )
    }

    /// What the power button does.
    fn power_button_choices(&self) -> Choices {
        (
            tr!("Power button"),
            tr!("Asleep, any button wakes the box."),
            PowerButton::ALL
                .into_iter()
                .map(|b| {
                    let description = match b {
                        PowerButton::Sleep => {
                            tr!("The screen and the TV turn off; the box stays ready.")
                        }
                        PowerButton::PowerOff => tr!("The box shuts down at once."),
                        PowerButton::Menu => tr!("Choose Sleep, Restart or Power off each time."),
                    };
                    opt(
                        b.label(),
                        description,
                        None,
                        ChoiceValue::PowerButton(b),
                    )
                })
                .collect(),
        )
    }

    /// The look of text subtitles (decision 0050): their size.
    fn subtitle_size_choices(&self) -> Choices {
        (
            tr!("Subtitle size"),
            tr!("From the next title you play."),
            SubtitleSize::ALL
                .into_iter()
                .map(|v| opt(v.label(), String::new(), None, ChoiceValue::SubtitleSize(v)))
                .collect(),
        )
    }

    /// Their colour.
    fn subtitle_colour_choices(&self) -> Choices {
        (
            tr!("Subtitle colour"),
            tr!("Plain text subtitles, from the next title."),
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
        )
    }

    /// What is behind them.
    fn subtitle_background_choices(&self) -> Choices {
        (
            tr!("Subtitle background"),
            tr!("Plain text subtitles, from the next title."),
            SubtitleBackground::ALL
                .into_iter()
                .map(|v| {
                    let description = match v {
                        SubtitleBackground::Outline => tr!("A thin black edge around the letters."),
                        SubtitleBackground::Shadow => tr!("A soft shadow under the letters."),
                        SubtitleBackground::SemiTransparent => {
                            tr!("A dark box; the picture shows through.")
                        }
                        SubtitleBackground::Black => {
                            tr!("Easiest to read; covers more of the picture.")
                        }
                    };
                    opt(
                        v.label(),
                        description,
                        None,
                        ChoiceValue::SubtitleBackground(v),
                    )
                })
                .collect(),
        )
    }

    /// Their brightness while the TV is in HDR.
    fn subtitle_hdr_brightness_choices(&self) -> Choices {
        (
            tr!("Subtitle brightness in HDR"),
            tr!("Every subtitle, disc ones too, while the TV is in HDR. From the next title."),
            SubtitleHdrBrightness::ALL
                .into_iter()
                .map(|v| {
                    let description = match v {
                        SubtitleHdrBrightness::Dim => tr!("Half as bright: for a dark room."),
                        SubtitleHdrBrightness::SlightlyDim => tr!("A little softer."),
                        SubtitleHdrBrightness::Default => {
                            tr!("As bright as the TV shows SDR white.")
                        }
                        SubtitleHdrBrightness::Bright => tr!("Easier to read over bright scenes."),
                    };
                    opt(
                        v.label(),
                        tr!("{} {} nits.", description, v.nits()),
                        None,
                        ChoiceValue::SubtitleHdrBrightness(v),
                    )
                })
                .collect(),
        )
    }

    /// The layout keyboards without their own use.
    fn keyboard_layout_choices(&self) -> Choices {
        (
            tr!("Keyboard layout"),
            tr!("Layout for physical USB and Bluetooth keyboards."),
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
        )
    }

    /// One keyboard's own layout.
    fn keyboard_layout_of_choices(&self) -> Choices {
        (
            tr!("Keyboard layout"),
            tr!("What this keyboard types. Each keyboard keeps its own."),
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
        )
    }

    /// The languages, each in itself.
    fn ui_language_choices(&self) -> Choices {
        (
            tr!("Language"),
            tr!("The language of the menus and messages. Apps that offer it follow it."),
            language_choices()
                .into_iter()
                .enumerate()
                .map(|(i, tag)| {
                    opt(
                        matte_i18n::endonym(tag),
                        String::new(),
                        None,
                        ChoiceValue::Language(i),
                    )
                })
                .collect(),
        )
    }
}
