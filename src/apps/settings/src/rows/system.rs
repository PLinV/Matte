//! The System page, its sub-pages, apps and input.

use super::*;

impl Settings {
    pub(crate) fn system_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let r = rows.push(
            RowId::System(SystemPage::Name),
            "Name",
            self.store.get().device_name(),
        );
        r.header = "ABOUT".into();
        r.description = format!("On the network: {}.", self.store.get().hostname()).into();
        let (version, summary) = match &self.updater {
            Some(u) => (u.version.clone(), update_summary(u)),
            None => (env!("CARGO_PKG_VERSION").to_string(), String::new()),
        };
        let r = rows.push(
            RowId::System(SystemPage::Updates),
            "Version",
            format!("Matte {version}"),
        );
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
                (Some(_), Some(e)) => (
                    "Set from the network",
                    format!("The last try didn't work{}.", matte_settings::why(e)),
                ),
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
        // Last: nobody needs them every day.
        let r = rows.push(RowId::System(SystemPage::Diagnostics), "Diagnostics", "");
        r.header = "MORE".into();
        r.description = "What the TV and the devices report, the services, the debug bridge".into();
        let r = rows.push(RowId::System(SystemPage::Advanced), "Advanced", "");
        r.description = "Time server".into();
        rows.finish()
    }

    /// System > Updates (decision 0054): the version, the channel, the
    /// update found and its progress.
    pub(super) fn update_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        use matte_api::update::State;
        let mut rows = Rows::default();
        let Some(u) = &self.updater else {
            rows.info("Updates", "Not available").description =
                "The update service isn't running.".into();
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
            State::Downloading => (format!("Downloading {}%", u.progress.unwrap_or(0) / 10), 0),
            State::Ready => ("Ready".into(), tone::SUCCESS),
            State::Trial => ("Starting the new version".into(), 0),
            State::Failed => ("Didn't work".into(), tone::WARNING),
        };
        let r = rows.push(RowId::UpdateCheck, "Check now", value);
        r.header = format!("MATTE {}", u.version).into();
        r.kind = kind::ACTION;
        r.tone = tone_now;
        r.description = match (u.state, &u.reason, &u.available) {
            (State::Failed, Some(why), _) => {
                matte_settings::reason_or(format!("{why}."), "Couldn't update. Try again later.")
            }
            (State::Downloading | State::Ready, _, Some(v)) => format!("Matte {v}."),
            _ => u
                .checked_at
                .map(|t| format!("Last checked {}.", ago(t)))
                .unwrap_or_default(),
        }
        .into();
        let automatic = self.store.get().automatic_updates;
        if u.state == State::Ready {
            let r = rows.push(RowId::UpdateRestart, "Restart to update", "");
            r.kind = kind::ACTION;
            if automatic {
                r.description = "Or it updates on its own while the TV is off.".into();
            }
        }
        self.automatic_updates_row(&mut rows);
        let r = rows.push(
            RowId::Choice(ChoiceKind::UpdateChannel),
            "Channel",
            update_channel_label(u.channel),
        );
        r.header = "CHANNEL".into();
        r.description = update_channel_description(u.channel).into();
        rows.finish()
    }

    /// The Automatic updates switch, on System > Updates and in setup.
    pub(super) fn automatic_updates_row(&self, rows: &mut Rows) {
        let r = rows.push(RowId::AutomaticUpdates, "Automatic updates", "");
        r.kind = kind::SWITCH;
        r.on = self.store.get().automatic_updates;
        r.description = if r.on {
            "Updates download on their own and install while the TV is off."
        } else {
            "Updates come only when you choose Check now."
        }
        .into();
    }

    /// The page of System that is open, if one is.
    pub(super) fn system_page(&self) -> Option<SystemPage> {
        let depth = self.nav.sub_depth();
        (self.nav.settings_cat == CAT_SYSTEM && depth > 0)
            .then(|| self.system_pages.get(depth - 1).cloned())
            .flatten()
    }

    /// System > Name (issue #183): the names offered, the one typed if it
    /// isn't one of them, and a row to type another.
    pub(crate) fn name_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let used = self.store.get().device_name().to_string();
        let typed = (!matte_settings::DEVICE_NAMES.contains(&used.as_str())).then_some(&used);
        for (i, name) in typed
            .map(String::as_str)
            .into_iter()
            .chain(matte_settings::DEVICE_NAMES)
            .enumerate()
        {
            let r = rows.push(RowId::DeviceName(Some(name.into())), name, "");
            r.kind = kind::ACTION;
            if name == used {
                r.value = "In use".into();
                r.tone = tone::SUCCESS;
            }
            if i == 0 {
                r.header = "NAMES".into();
            }
        }
        let r = rows.push(RowId::DeviceName(None), "Another name", "");
        r.description = "Type the name you want.".into();
        rows.finish()
    }

    /// Name `name` chosen: saved, and back to System (in setup, the next
    /// step).
    pub(crate) fn name_chosen(&mut self, name: String) {
        while self.nav.sub_depth() > 0 {
            self.nav.close_sub_page();
        }
        let name = (name != matte_settings::DEFAULT_DEVICE_NAME).then_some(name);
        match self.store.update(move |s| s.device_name = name.clone()) {
            Ok(()) => self.setup_answered(),
            Err(e) => self.save_failed(e),
        }
    }

    /// System > Time zone: the regions, and one region's cities.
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
            Some(ClockStatus { error: Some(e), .. }) => {
                format!(" The last try didn't work{}.", matte_settings::why(e))
            }
            Some(ClockStatus {
                server: Some(s), ..
            }) => format!(" Set by {s}."),
            Some(_) => " Not answered yet.".into(),
            None => String::new(),
        };
        r.description = format!("{which}{result}").into();
        rows.finish()
    }

    /// Settings > Apps: the apps installed, then the system's, each with
    /// where it comes from and what it opens.
    pub(crate) fn app_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        use matte_app::AppSource;
        let mut rows = Rows::default();
        if self.apps.is_empty() {
            let r = rows.info("No apps", "");
            r.description = "The system hasn't listed any app yet.".into();
            return rows.finish();
        }
        // What the viewer installed first, sandboxed then the old
        // packages (/data/apps), only those marked; then what comes with
        // Matte, which its header already says.
        let origin = |source: AppSource| match source {
            AppSource::Installed => Some("Installed"),
            AppSource::System | AppSource::Sandboxed => None,
        };
        for (header, sources) in [
            (
                "INSTALLED APPS",
                &[AppSource::Sandboxed, AppSource::Installed][..],
            ),
            ("SYSTEM APPS", &[AppSource::System][..]),
        ] {
            let list: Vec<&matte_app::AppInfo> = sources
                .iter()
                .flat_map(|s| self.apps.iter().filter(move |a| a.source == *s))
                .collect();
            if list.is_empty() {
                if sources[0] != AppSource::System {
                    let r = rows.info("None installed", "");
                    r.header = header.into();
                    r.description = "The apps you install from the App Store show here.".into();
                }
                continue;
            }
            for (n, a) in list.iter().enumerate() {
                let r = match &a.error {
                    Some(e) => {
                        let r = rows.info(&a.name, "Not loaded");
                        r.tone = tone::DANGER;
                        r.description = format!(
                            "{}. {}",
                            matte_settings::reason_or(e, "Couldn't load this app"),
                            a.dir
                        )
                        .into();
                        r
                    }
                    None => {
                        let r = rows.push(
                            RowId::App(a.id.clone()),
                            &a.name,
                            format!("Version {}", a.version),
                        );
                        // The rest is on its page.
                        r.description = match origin(a.source) {
                            Some(o) => format!("{o} · {}", a.id),
                            None => a.id.clone(),
                        }
                        .into();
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
                for svc in list {
                    let (value, t) = match (svc.running, svc.restarts) {
                        (true, 0) => ("Running".to_string(), tone::SUCCESS),
                        (true, r) => (format!("Running · restarted {r}×"), tone::WARNING),
                        (false, _) => ("Stopped".to_string(), tone::DANGER),
                    };
                    let r = rows.push(RowId::RestartService(svc.name.clone()), &svc.name, value);
                    r.tone = t;
                    r.description = "OK restarts this service.".into();
                }
            }
            None => {
                rows.info("Services", "init isn't reachable");
            }
        }
    }

    /// Diagnostics > Debug bridge (decision 0065), where bridged runs
    /// (development builds): the switch, the address to type on the
    /// computer, the shells open, the computers allowed always.
    pub(super) fn bridge_rows(&self, rows: &mut Rows) {
        let Some(b) = &self.bridge else {
            return;
        };
        let on = self.store.get().debug_bridge;
        let ip = self.bridge_ip();
        // What to type: the port only if it isn't the usual one.
        let typed = ip.as_ref().map(|ip| {
            if b.port == matte_settings::DEFAULT_DEBUG_BRIDGE_PORT {
                ip.clone()
            } else {
                format!("{ip}:{}", b.port)
            }
        });
        let r = rows.push(RowId::DebugBridge, "Debug bridge", "");
        r.kind = kind::SWITCH;
        r.on = on;
        r.description = match (&b.error, b.listening, &typed) {
            (Some(e), _, _) if on => {
                r.tone = tone::DANGER;
                e.clone()
            }
            (_, true, Some(a)) => format!("On a computer: matte-bridge connect {a}"),
            (_, true, None) => "Connect this box to a network first.".into(),
            _ => "A root shell for a computer on this network, once you allow it here.".into(),
        }
        .into();
        if b.listening {
            let r = rows.info(
                "Address",
                ip.as_ref()
                    .map_or_else(|| "No network".into(), |ip| format!("{ip}:{}", b.port)),
            );
            r.description = format!("This box's key: {}.", b.fingerprint).into();
        }
        for s in &b.sessions {
            let r = rows.info(&s.name, "Connected");
            r.tone = tone::SUCCESS;
            r.description = format!("{} · connected {}", s.address, ago(s.since)).into();
        }
        let mut computers = b.computers.clone();
        computers.sort_by_key(|c| std::cmp::Reverse(c.last_seen));
        for (i, c) in computers.iter().enumerate() {
            let r = rows.push(
                RowId::BridgeForget(c.fingerprint.clone()),
                &c.name,
                "Always allowed",
            );
            if i == 0 {
                r.header = "COMPUTERS ALWAYS ALLOWED".into();
            }
            r.description = format!("Last connected {}. OK forgets it.", ago(c.last_seen)).into();
        }
    }

    /// The box's address for the computer: its first connected link's
    /// IPv4 address.
    fn bridge_ip(&self) -> Option<String> {
        let ip = self
            .net
            .as_ref()?
            .interfaces
            .iter()
            .filter(|i| i.state == LinkState::Connected)
            .find_map(|i| i.ipv4.as_ref())?
            .address
            .clone();
        Some(ip)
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
