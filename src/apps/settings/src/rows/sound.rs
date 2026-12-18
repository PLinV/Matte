//! The Sound page and its per-device sub-pages.

use super::*;

impl Settings {
    /// The Bluetooth sub-page open, while it is.
    pub(crate) fn bt_sub_page(&self) -> Option<BtPage> {
        self.bt_page
            .clone()
            .filter(|_| self.nav.sub_depth() > 0 && self.nav.settings_cat == CAT_DEVICES)
    }

    /// The paired device whose page is open, while it is.
    pub(crate) fn bt_page_device(&self) -> Option<String> {
        match self.bt_sub_page() {
            Some(BtPage::Device(address)) => Some(address),
            _ => None,
        }
    }

    /// The audio device whose page is open, while it is.
    pub(crate) fn sub_page_device(&self) -> Option<String> {
        self.audio_page
            .clone()
            .filter(|_| self.nav.sub_depth() > 0 && self.nav.settings_cat == CAT_SOUND)
    }

    /// Sound > Disabled devices is on screen (not a device's page over it).
    pub(crate) fn disabled_list_open(&self) -> bool {
        self.disabled_page
            && self.audio_page.is_none()
            && self.nav.sub_depth() > 0
            && self.nav.settings_cat == CAT_SOUND
    }

    /// Focus on audio device `id`'s row, wherever it is now (it moves to
    /// Disabled devices when disabled, and back when used again); on
    /// Sound, Disabled devices if it went there.
    pub(crate) fn focus_device_row(&mut self, id: &str) {
        let ids = self.build_rows(self.nav.settings_cat).2;
        let row = ids
            .iter()
            .position(|x| matches!(x, RowId::AudioDevice(d) if d == id))
            .or_else(|| ids.iter().position(|x| *x == RowId::DisabledDevices));
        if let Some(i) = row {
            self.nav.settings_row = i;
        }
    }

    /// Every audio device the box knows (`outputs::device_list`).
    pub(crate) fn audio_device_list(&self) -> Vec<(String, String, Option<&AudioOutput>)> {
        matte_settings::outputs::device_list(self.store.get(), self.audio.as_ref())
    }

    /// Make device `index` of `audio_device_list()` the audio output
    /// (`None`: Auto).
    /// A Bluetooth device that isn't connected is connected too: sound goes
    /// to it as soon as it is.
    pub(crate) fn set_audio_output(&mut self, index: Option<usize>) -> std::io::Result<()> {
        // (id, name, connected)
        let dev = index.and_then(|i| {
            self.audio_device_list()
                .get(i)
                .map(|d| (d.0.clone(), d.1.clone(), d.2.is_some()))
        });
        if let Some((id, name, false)) = &dev {
            if let (Some(Ok(())), Some(address)) = (
                self.bt_audio_connectable(id),
                matte_settings::outputs::bt_address(id),
            ) {
                self.bt_request(BtRequest::Connect {
                    address: address.to_string(),
                });
                self.flash(format!("Connecting to {name}…"), 1);
            }
        }
        let id = dev.map(|d| d.0);
        self.store.update(move |s| s.audio_output = id.clone())
    }

    /// The name audio device `id` gives itself: what it reports while
    /// connected, else what it last reported.
    pub(crate) fn audio_reported_name(&self, id: &str) -> String {
        match self
            .audio
            .as_ref()
            .and_then(|a| a.outputs.iter().find(|o| o.id == id))
        {
            Some(o) => o.name.clone(),
            None => self.store.get().audio_device(id).name,
        }
    }

    /// Change the open device's settings.
    pub(crate) fn update_audio_device(
        &mut self,
        f: impl Fn(&mut matte_settings::AudioDevice) + Send + 'static,
    ) -> std::io::Result<()> {
        let Some(id) = self.audio_page.clone() else {
            return Ok(());
        };
        self.store.update(move |s| {
            let mut d = s.audio_device(&id);
            f(&mut d);
            s.audio_devices.insert(id.clone(), d);
        })
    }

    pub(crate) fn sound_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let list = self.audio_device_list();
        let disabled = matte_settings::outputs::disabled_list(s, self.audio.as_ref());
        let active = self.audio.as_ref().and_then(|a| a.active.clone());
        let mut rows = Rows::default();
        if list.is_empty() {
            rows.info("No audio device", "").description = if disabled.is_empty() {
                "Connect a TV, receiver, headset or DAC."
            } else {
                "All of them are disabled."
            }
            .into();
        } else {
            let name_of = |id: &str| list.iter().find(|d| d.0 == id).map(|d| d.1.clone());
            let value = match (&s.audio_output, &active) {
                (None, Some(a)) => format!("Auto · {}", name_of(a).unwrap_or_default()),
                (None, None) => "Auto".into(),
                (Some(p), a) if a.as_ref() == Some(p) => name_of(p).unwrap_or_default(),
                (Some(p), _) => format!(
                    "{} (not connected)",
                    name_of(p).unwrap_or_else(|| "A device".into())
                ),
            };
            rows.push(
                RowId::Choice(ChoiceKind::AudioOutput),
                "Audio output",
                value,
            )
            .description = "Where sound goes. Auto: the device plugged in last.".into();
        }
        for (i, d) in list.iter().enumerate() {
            let status = match d.2 {
                Some(_) if active.as_ref() == Some(&d.0) => "In use",
                Some(_) => "Connected",
                None => "Not connected",
            };
            let r = self.sound_device_row(&mut rows, d, status, ui);
            if i == 0 {
                r.header = "DEVICES".into();
            }
        }
        if !disabled.is_empty() {
            let r = rows.push(
                RowId::DisabledDevices,
                "Disabled devices",
                disabled.len().to_string(),
            );
            r.header = " ".into();
            r.description = "Devices you disabled. Open one to use it again.".into();
        }
        let r = rows.push(RowId::MusicLookup, "Look up music info online", "");
        r.header = "MUSIC".into();
        r.kind = kind::SWITCH;
        r.on = s.music_lookup_online;
        r.description = "Names and covers that a file or a CD doesn't have, from musicbrainz.org and coverartarchive.org. They are sent what is known of it: title and artist, or the CD's identifier. Off: nothing is sent.".into();
        let r = rows.push(RowId::LyricsLookup, "Look up lyrics online", "");
        r.kind = kind::SWITCH;
        r.on = s.lyrics_lookup_online;
        r.description = "Lyrics that a file doesn't have, from lrclib.net. It is sent the title, artist, album and length. Off: nothing is sent.".into();
        rows.finish()
    }

    /// Sound > Disabled devices.
    pub(crate) fn disabled_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let disabled =
            matte_settings::outputs::disabled_list(self.store.get(), self.audio.as_ref());
        let mut rows = Rows::default();
        if disabled.is_empty() {
            rows.info("No disabled device", "").description =
                "Every device is in use again.".into();
        }
        for d in &disabled {
            self.sound_device_row(
                &mut rows,
                d,
                if d.2.is_some() {
                    "Connected"
                } else {
                    "Not connected"
                },
                ui,
            );
        }
        rows.finish()
    }

    /// A device on the Sound page: its name, `status` and what its
    /// settings make of it.
    pub(super) fn sound_device_row<'r>(
        &self,
        rows: &'r mut Rows,
        d: &matte_settings::outputs::Device,
        status: &str,
        ui: &SettingsWindow,
    ) -> &'r mut SettingRow {
        let (id, name, out) = d;
        let dev = self.store.get().audio_device(id);
        let mut summary = vec![dev.surround.label().to_string()];
        // From the saved settings, so a change shows at once (audiod
        // reports it on its next scan).
        if let Some(o) = out.filter(|_| dev.surround == SurroundMode::Auto) {
            let on: Vec<&str> = o
                .supported_passthrough
                .iter()
                .filter(|f| !dev.passthrough_off.contains(f))
                .map(|f| matte_settings::labels::passthrough_short(f))
                .collect();
            if !on.is_empty() {
                summary.push(format!("passes through {}", on.join(", ")));
            }
        }
        if dev.pcm_rate != 0 {
            summary.push(matte_settings::labels::rate(dev.pcm_rate));
        }
        if dev.pcm_bits != 0 {
            summary.push(pcm_bits_label(dev.pcm_bits));
        }
        if dev.pcm_channels != 0 && dev.surround != SurroundMode::Stereo {
            summary.push(format!(
                "up to {}",
                matte_settings::labels::channels(dev.pcm_channels)
            ));
        }
        if dev.delay_ms != 0 {
            summary.push(format!("delay {}", delay_label(dev.delay_ms)));
        }
        let r = rows.push(RowId::AudioDevice(id.clone()), name, status);
        r.icon = icon(
            if id.starts_with("hdmi:") {
                "tv"
            } else {
                "volume"
            },
            ui,
        );
        r.description = summary.join(" · ").into();
        r
    }

    /// The codec Auto picks among `codecs` (bluetooth.toml's order).
    pub(crate) fn bt_auto_codec(&self, codecs: &[String]) -> Option<String> {
        let policy = matte_policy::BluetoothPolicy::load().ok()?;
        policy.auto_codec(codecs).cloned()
    }

    /// One device's own settings page.
    pub(crate) fn audio_device_rows(&self, id: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let dev = s.audio_device(id);
        let out = self
            .audio
            .as_ref()
            .and_then(|a| a.outputs.iter().find(|o| o.id == id));
        let in_use = self
            .audio
            .as_ref()
            .is_some_and(|a| a.active.as_deref() == Some(id));
        let mut rows = Rows::default();

        // The device's id says how it is connected (audiod's prefixes).
        let connection = match id.split(':').next() {
            Some("hdmi") => "HDMI",
            Some("analog") => "Analog",
            Some("bt") => "Bluetooth",
            _ => "USB",
        };
        let value = match (out, in_use) {
            (Some(_), true) => format!("{connection} · in use"),
            (Some(_), false) => format!("{connection} · connected"),
            (None, _) => "Not connected".into(),
        };
        rows.info("Connection", value).description = match out {
            Some(o) => format!("Takes up to {} channels of PCM.", o.device_max_channels),
            None => "These settings apply when it's plugged in again.".into(),
        }
        .into();
        let reported = self.audio_reported_name(id);
        let r = rows.push(RowId::DeviceRename, "Name", s.audio_name(id, &reported));
        r.description = match &dev.display_name {
            Some(_) => format!("Its own name: {reported}"),
            None => "Give it a name of your own.".into(),
        }
        .into();

        // Bluetooth: how sound gets there (decision 0021).
        let bt = out.filter(|o| o.kind == OutputKind::Bluetooth && !o.codecs.is_empty());
        if let Some(o) = bt {
            let now = o.codec.clone().unwrap_or_default();
            let chosen = dev
                .codec
                .as_ref()
                .filter(|c| o.codecs.iter().any(|x| x.eq_ignore_ascii_case(c)));
            let value = match chosen {
                Some(c) => c.clone(),
                None => format!("Auto · {now}"),
            };
            let r = rows.push(RowId::Choice(ChoiceKind::Codec), "Codec", value);
            r.header = "SOUND".into();
            r.description =
                format!("In use: {now}. This device takes {}.", o.codecs.join(", ")).into();
        }
        let r = rows.push(
            RowId::Choice(ChoiceKind::Surround),
            "Surround sound",
            dev.surround.label(),
        );
        if bt.is_none() {
            r.header = "SOUND".into();
        }
        r.description = surround_description(dev.surround).into();

        rows.push(
            RowId::Choice(ChoiceKind::AudioDelay),
            "Audio delay",
            delay_label(dev.delay_ms),
        )
        .description = "Sound later (+) or earlier (−), for lip sync.".into();

        // PCM, for a device that gets decoded sound only: what it gets.
        // From the saved settings, so a change shows at once.
        if let Some(o) = out {
            let passes = dev.surround == SurroundMode::Auto
                && o.supported_passthrough
                    .iter()
                    .any(|f| !dev.passthrough_off.contains(f));
            if !passes {
                Self::pcm_rows(&mut rows, &dev, o);
            }
        }

        match out {
            Some(o) if !o.supported_passthrough.is_empty() => {
                for (i, f) in o.supported_passthrough.iter().enumerate() {
                    let r = rows.push(
                        RowId::DevicePassthrough(f.clone()),
                        matte_settings::labels::passthrough_full(f),
                        "",
                    );
                    if i == 0 {
                        r.header = "PASSTHROUGH".into();
                    }
                    r.kind = kind::SWITCH;
                    r.on = dev.surround == SurroundMode::Auto && !dev.passthrough_off.contains(f);
                    // What on/off means is said once, by the section's first row.
                    r.description = if dev.surround != SurroundMode::Auto {
                        format!("Off while Surround sound is {}.", dev.surround.label()).into()
                    } else if i == 0 {
                        "On: sent untouched for the device to decode. Off: decoded here.".into()
                    } else {
                        "".into()
                    };
                }
            }
            Some(_) => {
                let r = rows.info("Passthrough", "None");
                r.header = "PASSTHROUGH".into();
                r.description = "Everything is decoded here.".into();
            }
            None => {
                let r = rows.info("Passthrough", "Shown when connected");
                r.header = "PASSTHROUGH".into();
                r.description = "The formats come from the device itself.".into();
            }
        }

        let r = if dev.disabled {
            let r = rows.push(RowId::DeviceEnabled, "Use this device again", "");
            r.description = "Disabled: never used, hidden elsewhere.".into();
            r
        } else {
            let r = rows.push(RowId::DeviceEnabled, "Disable this device", "");
            r.tone = tone::DANGER;
            r.description = "Never used, hidden elsewhere.".into();
            r
        };
        r.header = " ".into();
        r.kind = kind::ACTION;
        let r = rows.push(RowId::DeviceForget, "Forget this device", "");
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = "Back to defaults next time it's plugged in.".into();
        rows.finish()
    }

    /// Sample rate, bit depth and channels of a device's PCM. A setting the
    /// device offers one value for is shown, not offered.
    pub(super) fn pcm_rows(rows: &mut Rows, dev: &matte_settings::AudioDevice, o: &AudioOutput) {
        let only = |v: &[u32]| (v.len() <= 1).then(|| v.first().copied()).flatten();
        let only_one = "The only one this device takes.";

        let rate = pcm_effective(dev.pcm_rate, &o.pcm_rates);
        let r = match only(&o.pcm_rates) {
            Some(r) => {
                let row = rows.info("Sample rate", matte_settings::labels::rate(r));
                row.description = only_one.into();
                row
            }
            None => {
                let row = rows.push(
                    RowId::Choice(ChoiceKind::PcmRate),
                    "Sample rate",
                    pcm_rate_label(rate),
                );
                row.description = pcm_rate_description(rate).into();
                row
            }
        };
        r.header = "PCM".into();

        let bits = pcm_effective(dev.pcm_bits, &o.pcm_bits);
        match only(&o.pcm_bits) {
            Some(b) => rows.info("Bit depth", pcm_bits_label(b)).description = only_one.into(),
            None => {
                rows.push(
                    RowId::Choice(ChoiceKind::PcmBits),
                    "Bit depth",
                    pcm_bits_label(bits),
                )
                .description = pcm_bits_description(bits).into()
            }
        }

        let channels = pcm_effective(dev.pcm_channels, &o.pcm_channels);
        let max = o.pcm_channels.last().copied().unwrap_or(2);
        if dev.surround == SurroundMode::Stereo {
            rows.info("Channels", "Stereo").description = "Set by Surround sound.".into();
        } else if o.pcm_channels.len() <= 1 {
            rows.info("Channels", matte_settings::labels::channels(max))
                .description = only_one.into();
        } else {
            rows.push(
                RowId::Choice(ChoiceKind::PcmChannels),
                "Channels",
                pcm_channels_label(channels),
            )
            .description = match channels {
                0 => format!(
                    "As many as the content has, up to {}.",
                    matte_settings::labels::channels(max)
                ),
                c => format!(
                    "Up to {}: content with more channels is mixed down.",
                    matte_settings::labels::channels(c)
                ),
            }
            .into();
        }
    }
}
