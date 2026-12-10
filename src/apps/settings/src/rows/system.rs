//! The System page, its sub-pages, apps and input.

use super::*;

impl Settings {
    pub(crate) fn system_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let (version, summary) = match &self.updater {
            Some(u) => (u.version.clone(), update_summary(u)),
            None => (env!("CARGO_PKG_VERSION").to_string(), String::new()),
        };
        let r = rows.push(
            RowId::System(SystemPage::Updates),
            "Version",
            format!("Matte {version}"),
        );
        r.header = "ABOUT".into();
        r.description = summary.into();
        rows.info("Kernel", self.kernel.as_str());
        let up = std::fs::read_to_string("/proc/uptime")
            .ok()
            .and_then(|s| {
                s.split_whitespace()
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
            })
            .unwrap_or(0.0) as u64;
        rows.info("Uptime", format!("{}h {:02}m", up / 3600, (up / 60) % 60));

        let zone = self.store.get().time_zone.clone();
        let r = rows.push(
            RowId::System(SystemPage::Zones),
            "Time zone",
            zone.as_deref().map_or("UTC".into(), zones::city),
        );
        r.header = "CLOCK".into();
        if zone.is_none() {
            r.description = "Choose yours for the right time here.".into();
        }
        if let Some(c) = self.net.as_ref().and_then(|n| n.clock.as_ref()) {
            let (value, what) = match (&c.server, &c.error) {
                (Some(_), None) => ("Set from the network", String::new()),
                (Some(_), Some(e)) => ("Set from the network", format!("Last try: {e}.")),
                (None, _) => (
                    "Not checked yet",
                    "If it is wrong, apps can't use secure (HTTPS) servers.".into(),
                ),
            };
            rows.info("Time", value).description = what.into();
        }

        let minutes = self.store.get().screen_saver_minutes;
        let saver = if minutes == 0 {
            "Never".to_string()
        } else {
            format!("After {minutes} min")
        };
        rows.push(
            RowId::Choice(ChoiceKind::ScreenSaver),
            "Screen saver",
            saver,
        )
        .header = "STANDBY".into();

        let button = self.store.get().power_button.label();
        rows.push(
            RowId::Choice(ChoiceKind::PowerButton),
            "Power button",
            button,
        )
        .header = "POWER".into();
        let r = rows.push(RowId::Restart, "Restart", "");
        r.kind = kind::ACTION;
        let r = rows.push(RowId::Poweroff, "Power off", "");
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        // Last: nobody needs it every day.
        let r = rows.push(RowId::System(SystemPage::Advanced), "Advanced", "");
        r.header = "MORE".into();
        r.description = "Time server".into();
        rows.finish()
    }

    /// System > Updates (decision 0054): the version, the channel, the
    /// update found and its progress.
    pub(super) fn update_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        use matte_api::update::State;
        let mut rows = Rows::default();
        let Some(u) = &self.updater else {
            rows.info("Updates", "Not available")
                .description = "The update service isn't running.".into();
            return rows.finish();
        };
        if let Some(v) = &u.rolled_back {
            let r = rows.info("Last update", "Didn't start");
            r.tone = tone::WARNING;
            r.description = format!("{v} went back to {}.", u.version).into();
        }
        let (value, tone_now) = match u.state {
            State::Idle => ("Up to date".to_string(), tone::SUCCESS),
            State::Checking => ("Checking…".into(), 0),
            State::Downloading => (
                format!("Downloading {}%", u.progress.unwrap_or(0) / 10),
                0,
            ),
            State::Ready => ("Ready".into(), tone::SUCCESS),
            State::Trial => ("Starting the new version".into(), 0),
            State::Failed => ("Didn't work".into(), tone::WARNING),
        };
        let r = rows.push(RowId::UpdateCheck, "Check now", value);
        r.header = format!("MATTE {}", u.version).into();
        r.kind = kind::ACTION;
        r.tone = tone_now;
        r.description = match (u.state, &u.reason, &u.available) {
            (State::Failed, Some(why), _) => format!("{why}."),
            (State::Downloading | State::Ready, _, Some(v)) => format!("Matte {v}."),
            _ => u
                .checked_at
                .map(|t| format!("Last checked {}.", ago(t)))
                .unwrap_or_default(),
        }
        .into();
        if u.state == State::Ready {
            let r = rows.push(RowId::UpdateRestart, "Restart to update", "");
            r.kind = kind::ACTION;
            r.description = "Or it updates on its own while the TV is off.".into();
        }
        let r = rows.push(
            RowId::Choice(ChoiceKind::UpdateChannel),
            "Channel",
            update_channel_label(u.channel),
        );
        r.header = "CHANNEL".into();
        r.description = update_channel_description(u.channel).into();
        rows.finish()
    }

    /// The page of System that is open, if one is.
    pub(super) fn system_page(&self) -> Option<SystemPage> {
        let depth = self.nav.sub_depth();
        (self.nav.settings_cat == CAT_SYSTEM && depth > 0)
            .then(|| self.system_pages.get(depth - 1).cloned())
            .flatten()
    }

    /// System > Time zone: the regions, and one region's cities.
    /// A region's countries (issue #92): a country with one zone there is
    /// that zone; one with more opens its cities.
    pub(super) fn country_rows(&self, region: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let all = self.zones.get_or_init(zones::list);
        let used = self.store.get().time_zone.clone();
        for (code, name, list) in zones::countries(all, region) {
            let here = list.iter().any(|z| used.as_ref() == Some(&z.id));
            let r = match list.as_slice() {
                [z] => {
                    let r = rows.push(RowId::Zone(Some(z.id.clone())), &name, "");
                    r.kind = kind::ACTION;
                    r
                }
                _ => rows.push(
                    RowId::System(SystemPage::Country(region.into(), code.clone())),
                    &name,
                    format!("{} time zones", list.len()),
                ),
            };
            if here {
                r.value = match list.as_slice() {
                    [_] => "In use".into(),
                    _ => used.as_deref().map(zones::city).unwrap_or_default().into(),
                };
                r.tone = tone::SUCCESS;
            }
        }
        rows.finish()
    }

    /// A country's cities in a region, each its own time zone.
    pub(super) fn city_rows(&self, region: &str, code: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let all = self.zones.get_or_init(zones::list);
        let used = self.store.get().time_zone.clone();
        for z in all
            .iter()
            .filter(|z| z.region() == region && z.code == code)
        {
            let r = rows.push(RowId::Zone(Some(z.id.clone())), &z.city(), "");
            r.kind = kind::ACTION;
            if used.as_ref() == Some(&z.id) {
                r.value = "In use".into();
                r.tone = tone::SUCCESS;
            }
        }
        rows.finish()
    }

    pub(super) fn zone_rows(&self, region: Option<&str>) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let all = self.zones.get_or_init(zones::list);
        let used = self.store.get().time_zone.clone();
        let Some(region) = region else {
            let r = rows.push(RowId::Zone(None), "UTC", "");
            r.kind = kind::ACTION;
            if used.is_none() {
                r.value = "In use".into();
                r.tone = tone::SUCCESS;
                // Nothing to open: no chevron.
                r.kind = kind::INFO;
            }
            let mut regions: Vec<&str> = all.iter().map(|z| z.region()).collect();
            regions.dedup();
            for (i, name) in regions.into_iter().enumerate() {
                let city = used
                    .as_deref()
                    .filter(|z| z.split('/').next() == Some(name))
                    .map(zones::city);
                let page = RowId::System(SystemPage::Region(name.into()));
                let r = rows.push(page, name, city.unwrap_or_default());
                if i == 0 {
                    r.header = "REGIONS".into();
                }
            }
            return rows.finish();
        };
        for z in all.iter().filter(|z| z.region() == region) {
            let r = rows.push(RowId::Zone(Some(z.id.clone())), &z.city(), "");
            r.kind = kind::ACTION;
            r.description = z.country.as_str().into();
            if used.as_ref() == Some(&z.id) {
                r.value = "In use".into();
                r.tone = tone::SUCCESS;
            }
        }
        rows.finish()
    }

    /// System > Advanced: what hardly anyone needs to change.
    pub(super) fn advanced_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let chosen = self.store.get().time_server.clone();
        let clock = self.net.as_ref().and_then(|n| n.clock.clone());
        let r = rows.push(
            RowId::TimeServer,
            "Time server",
            chosen.as_deref().unwrap_or("Auto"),
        );
        r.header = "CLOCK".into();
        let which = match chosen {
            Some(_) => "The only one asked for the time.",
            None => "The router's if it gives one, else public ones.",
        };
        let result = match clock {
            Some(ClockStatus { error: Some(e), .. }) => format!(" {e}."),
            Some(ClockStatus {
                server: Some(s), ..
            }) => format!(" Set by {s}."),
            Some(_) => " Not answered yet.".into(),
            None => String::new(),
        };
        r.description = format!("{which}{result}").into();
        rows.finish()
    }

    /// Settings > Apps: every app, where it comes from and what it opens;
    /// then the folders that hold no app the system could load.
    pub(crate) fn app_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        use matte_app::AppSource;
        let mut rows = Rows::default();
        if self.apps.is_empty() {
            let r = rows.info("No apps", "");
            r.description = "The system hasn't listed any app yet.".into();
            return rows.finish();
        }
        for (source, header, origin) in [
            (AppSource::System, "SYSTEM APPS", "Comes with Matte"),
            (AppSource::Sandboxed, "SANDBOXED APPS", "Signed, sandboxed"),
            (AppSource::Installed, "INSTALLED APPS", "Installed"),
        ] {
            let list: Vec<&matte_app::AppInfo> =
                self.apps.iter().filter(|a| a.source == source).collect();
            if list.is_empty() && source == AppSource::Sandboxed {
                continue;
            }
            if list.is_empty() {
                let r = rows.info("None installed", "");
                r.header = header.into();
                r.description = "Apps in /data/apps show here.".into();
                continue;
            }
            for (n, a) in list.iter().enumerate() {
                let r = match &a.error {
                    Some(e) => {
                        let r = rows.info(&a.name, "Not loaded");
                        r.tone = tone::DANGER;
                        r.description = format!("{e}. {}", a.dir).into();
                        r
                    }
                    None => {
                        let r = rows.push(
                            RowId::App(a.id.clone()),
                            &a.name,
                            format!("Version {}", a.version),
                        );
                        // The rest is on its page.
                        let mut parts = vec![format!("{origin} · {}", a.id)];
                        if a.running {
                            parts.push("Open now".into());
                        }
                        r.description = parts.join(" · ").into();
                        match self.app_icon(a.icon.as_deref(), crate::app_page::ROW_ICON) {
                            Some(p) => {
                                r.has_picture = true;
                                r.picture = p;
                            }
                            None => r.icon = icon("grid", ui),
                        }
                        r
                    }
                };
                if n == 0 {
                    r.header = header.into();
                }
            }
        }
        rows.finish()
    }

    /// Diagnostics, after what the devices report: init's services, each
    /// restartable.
    pub(super) fn service_rows(&self, rows: &mut Rows) {
        match &self.init_services {
            Some(list) => {
                for (n, svc) in list.iter().enumerate() {
                    let (value, t) = match (svc.running, svc.restarts) {
                        (true, 0) => ("Running".to_string(), tone::SUCCESS),
                        (true, r) => (format!("Running · restarted {r}×"), tone::WARNING),
                        (false, _) => ("Stopped".to_string(), tone::DANGER),
                    };
                    let r = rows.push(RowId::RestartService(svc.name.clone()), &svc.name, value);
                    r.tone = t;
                    r.description = "OK restarts this service.".into();
                    if n == 0 {
                        r.header = "SERVICES".into();
                    }
                }
            }
            None => rows.info("Services", "init isn't reachable").header = "SERVICES".into(),
        }
    }

    /// Remotes & devices, after Bluetooth: every input device read with
    /// the profile it uses, the profiles, and the keyboard layout.
    pub(super) fn input_rows(&self, rows: &mut Rows) {
        self.input_device_rows(rows);
        self.input_map_rows(rows);
    }

    /// Every remote, keyboard and controller read, and the TV's remote.
    pub(super) fn input_device_rows(&self, rows: &mut Rows) {
        use matte_input::{Bus, DeviceKind};

        let cec = self.cec.as_ref().and_then(|c| c.adapter.as_ref());
        match &self.input_devices {
            None => {
                let r = rows.info("Desktop window", "Keyboard · host layout");
                r.header = "DEVICES".into();
                r.description =
                    "Keys come from the window, typed in the computer's own layout.".into();
            }
            Some(devices) if devices.is_empty() && cec.is_none() => {
                let r = rows.info("No devices", "");
                r.header = "DEVICES".into();
                r.description = "Plug one in, or pair one above.".into();
            }
            Some(devices) => {
                let mut header = Some("DEVICES");
                for d in devices {
                    let layout = self.store.get().keyboard_layout_of(Some(&d.key));
                    let profile = match d.kind {
                        DeviceKind::Keyboard => layout.label().to_string(),
                        DeviceKind::Gamepad => "Controller buttons".into(),
                        DeviceKind::Remote => "Remote buttons".into(),
                    };
                    let bus = match d.bus {
                        Bus::Usb => "USB",
                        Bus::Bluetooth => "Bluetooth",
                        Bus::BuiltIn => "Built in",
                        Bus::Virtual => "Virtual",
                        Bus::Other => "Other connection",
                    };
                    let kind = match d.kind {
                        DeviceKind::Keyboard => "Keyboard",
                        DeviceKind::Gamepad => "Game controller",
                        DeviceKind::Remote => "Remote",
                    };
                    // A keyboard: OK picks its own layout (issue #93).
                    let r = if d.kind == DeviceKind::Keyboard {
                        rows.push(
                            RowId::Choice(ChoiceKind::KeyboardLayoutOf(d.key.clone())),
                            &d.name,
                            profile,
                        )
                    } else {
                        rows.info(&d.name, profile)
                    };
                    if let Some(h) = header.take() {
                        r.header = h.into();
                    }
                    r.description = format!("{kind} · {bus}").into();
                }
                if let Some(adapter) = cec {
                    let r = rows.info("TV remote", "Remote over HDMI-CEC");
                    if let Some(h) = header.take() {
                        r.header = h.into();
                    }
                    r.description = format!("Keys the TV forwards, through {adapter}.").into();
                }
            }
        }
    }

    /// What their buttons do, and the keyboard layout.
    pub(super) fn input_map_rows(&self, rows: &mut Rows) {
        let layout = self.keyboard_layout().label();
        let r = rows.info("Remotes", "Remote buttons");
        r.header = "BUTTONS".into();
        r.description = "From policy/keymaps/evdev.toml.".into();
        let r = rows.info("Game controllers", "Controller buttons");
        r.description = "From policy/keymaps/gamepad.toml.".into();

        let r = rows.push(
            RowId::Choice(ChoiceKind::KeyboardLayout),
            "Keyboard layout",
            layout,
        );
        r.header = "KEYBOARD".into();
        r.description = "For keyboards without their own, chosen under Devices.".into();
    }
}

/// One line under System > Version.
fn update_summary(u: &matte_api::update::Status) -> String {
    use matte_api::update::State;
    match (u.state, &u.available) {
        (State::Ready, Some(v)) => format!("Matte {v} is ready: restart to update."),
        (State::Downloading, Some(v)) => format!("Downloading Matte {v}."),
        _ if u.rolled_back.is_some() => "The last update didn't start.".into(),
        _ => String::new(),
    }
}

/// "5 min ago", "3 h ago", "2 days ago".
fn ago(t: i64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(t);
    let s = (now - t).max(0);
    match s {
        0..=59 => "just now".into(),
        60..=3599 => format!("{} min ago", s / 60),
        3600..=86399 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}
