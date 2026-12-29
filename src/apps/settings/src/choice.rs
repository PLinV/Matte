use super::*;

mod options;

/// Settings with several values, each shown on the Choice screen.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum ChoiceKind {
    Hdr,
    ToneMapping,
    /// The size the menus are drawn at (decision 0044).
    MenuSharpness,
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
    SleepAfter,
    PowerButton,
    /// The look of text subtitles (decision 0050).
    SubtitleSize,
    SubtitleColour,
    SubtitleBackground,
    SubtitleHdrBrightness,
    KeyboardLayout,
    /// One keyboard's own layout (its `InputDevice::key`).
    KeyboardLayoutOf(String),
    /// The language of the box's text.
    Language,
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
    MenuSharpness(MenuSharpness),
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
    SleepAfter(u32),
    PowerButton(PowerButton),
    SubtitleSize(SubtitleSize),
    SubtitleColour(SubtitleColour),
    SubtitleBackground(SubtitleBackground),
    SubtitleHdrBrightness(SubtitleHdrBrightness),
    KeyboardLayout(KeyboardLayout),
    /// An index in [`language_choices`].
    Language(usize),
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

pub(super) const SCREEN_SAVER_STEPS: [u32; 5] = [0, 5, 10, 30, 60];
pub(super) const SLEEP_AFTER_STEPS: [u32; 7] = [0, 5, 10, 20, 30, 60, 120];

/// The languages offered: English, those with a catalogue, and the
/// pseudo-language in development builds (to find text not translated).
pub(super) fn language_choices() -> Vec<&'static str> {
    let mut v = matte_i18n::languages();
    if matte_ipc::logger::development() {
        v.push(matte_i18n::PSEUDO);
    }
    v
}

impl Settings {
    /// Language `i` of [`language_choices`] chosen: saved and shown at
    /// once (the shell, the other apps and the daemons follow the file).
    /// In setup, the language's keyboard layout too, until a country says
    /// better.
    pub(super) fn language_chosen(&mut self, i: usize) -> std::io::Result<()> {
        let tag = language_choices()
            .get(i)
            .copied()
            .unwrap_or(matte_i18n::SOURCE);
        let layout = self
            .setup
            .and_then(|_| KeyboardLayout::for_language(tag));
        let saved = self.store.update(move |s| {
            s.language = (tag != matte_i18n::SOURCE).then(|| tag.to_string());
            if let Some(l) = layout {
                s.keyboard_layout = l;
            }
        });
        matte_app::set_language(tag);
        saved
    }

    /// Setup's Language step: the languages, each in itself. Choosing one
    /// goes on to the next step.
    pub(super) fn language_rows_setup(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        for (i, tag) in language_choices().into_iter().enumerate() {
            rows.push(RowId::Language(i), matte_i18n::endonym(tag), "").kind = kind::ACTION;
        }
        rows.finish()
    }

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
                label: tr!("Auto · {}", d.auto_mode.size_label()),
                description: tr!("Picked from what your TV offers, by display-modes.toml."),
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
                tr!("{} × {}, up to {}", size.0, size.1, top)
            } else {
                tr!("Up to {}", top)
            };
            if d.native == Some(size) {
                description = tr!("Your TV's native resolution. {}", description);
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
                label: tr!("Auto · {}", auto.rate_label()),
                description: tr!("Picked from what your TV offers, by display-modes.toml."),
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
                tr!("Menus animate less smoothly at this rate.")
            } else {
                String::new()
            };
            v.push(ChoiceOption {
                label: mode.rate_label(),
                description,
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
        // The open device page's output, for its PCM choices.
        let device = self.sub_page_device();
        let pcm = device
            .as_ref()
            .and_then(|id| self.audio.as_ref()?.outputs.iter().find(|o| &o.id == id));
        // Listed once: the options and the current one both need it.
        let audio_list = if kind == ChoiceKind::AudioOutput {
            self.audio_device_list()
        } else {
            vec![]
        };
        let (title, intro, options) = self.choices(&kind, pcm, &audio_list);
        let current_value = self.current_value(&kind, pcm, &audio_list);
        let current = self.current_option(&kind, &options, current_value);
        ChoicePage {
            title,
            intro,
            options,
            current,
        }
    }

    /// The value in effect for `kind` (None: none, or one
    /// [`current_option`](Self::current_option) finds itself).
    fn current_value(
        &self,
        kind: &ChoiceKind,
        pcm: Option<&AudioOutput>,
        audio_list: &[(String, String, Option<&AudioOutput>)],
    ) -> Option<ChoiceValue> {
        let s = self.store.get();
        let device = self.sub_page_device();
        match *kind {
            ChoiceKind::Hdr => Some(ChoiceValue::Hdr(self.effective_hdr())),
            ChoiceKind::ToneMapping => Some(ChoiceValue::ToneMapping(s.tone_mapping)),
            ChoiceKind::MenuSharpness => Some(ChoiceValue::MenuSharpness(s.menu_sharpness)),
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
            ChoiceKind::Surround => device
                .as_ref()
                .map(|id| ChoiceValue::Surround(s.audio_device(id).surround)),
            ChoiceKind::AudioDelay => device
                .as_ref()
                .map(|id| ChoiceValue::AudioDelay(s.audio_device(id).delay_ms)),
            ChoiceKind::PcmRate => device.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmRate(pcm_effective(s.audio_device(id).pcm_rate, &o.pcm_rates))
            }),
            ChoiceKind::PcmBits => device.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmBits(pcm_effective(s.audio_device(id).pcm_bits, &o.pcm_bits))
            }),
            ChoiceKind::PcmChannels => device.as_ref().zip(pcm).map(|(id, o)| {
                ChoiceValue::PcmChannels(pcm_effective(
                    s.audio_device(id).pcm_channels,
                    &o.pcm_channels,
                ))
            }),
            ChoiceKind::Codec => device.as_ref().zip(pcm).map(|(id, o)| {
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
            ChoiceKind::SleepAfter => Some(ChoiceValue::SleepAfter(s.sleep_after_minutes)),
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
            ChoiceKind::Language => {
                let now = matte_i18n::resolve(s.language.as_deref());
                language_choices()
                    .iter()
                    .position(|t| *t == now)
                    .map(ChoiceValue::Language)
            }
            ChoiceKind::KeyboardLayoutOf(ref key) => Some(ChoiceValue::KeyboardLayout(
                s.keyboard_layout_of(Some(key.as_str())),
            )),
            ChoiceKind::Resolution
            | ChoiceKind::RefreshRate
            | ChoiceKind::Wifi(_)
            | ChoiceKind::VpnRemove(_) => None, // below / above
        }
    }

    /// The index in `options` of the one in effect, 0 (Auto) when none is.
    fn current_option(
        &self,
        kind: &ChoiceKind,
        options: &[ChoiceOption],
        current_value: Option<ChoiceValue>,
    ) -> usize {
        let s = self.store.get();
        match *kind {
            // Auto (first) unless a setting is saved; then the option giving
            // the mode on screen.
            ChoiceKind::Resolution | ChoiceKind::RefreshRate => {
                let saved = if *kind == ChoiceKind::Resolution {
                    s.ui_resolution.is_some()
                } else {
                    s.ui_refresh_hz.is_some()
                };
                let ui = self.display().map(|d| d.ui_mode);
                let same = |o: &ChoiceOption| match o.value {
                    ChoiceValue::UiMode { mode, .. } if *kind == ChoiceKind::Resolution => {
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
            ChoiceValue::MenuSharpness(v) => self.store.update(move |s| s.menu_sharpness = v),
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
                    let id = &self.sub_page_device()?;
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
            ChoiceValue::SleepAfter(v) => self.store.update(move |s| s.sleep_after_minutes = v),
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
            ChoiceValue::Language(i) => self.language_chosen(i),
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
                self.flash(tr!("Connecting to {}…", target), 1);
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
                self.flash(tr!("{} forgotten", target), 1);
                Ok(())
            }
            ChoiceValue::VpnRemove => self.vpn_remove(target),
            ChoiceValue::Cancel => Ok(()),
        };
        match res {
            // The step's question answered: the next one.
            Ok(())
                if matches!(
                    kind,
                    ChoiceKind::Language | ChoiceKind::KeyboardLayout | ChoiceKind::AudioOutput
                ) =>
            {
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
