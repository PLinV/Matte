//! Setup's steps (decision 0045): Continue first, then the rows of the
//! Settings pages each step is about, taken from those pages.

use super::*;
use crate::setup::Step;

impl Rows {
    /// The rows of `page` that `keep` keeps, as that page has them.
    fn take(&mut self, page: (Vec<SettingRow>, Vec<RowId>), keep: impl Fn(&RowId) -> bool) {
        for (row, id) in page.0.into_iter().zip(page.1) {
            if keep(&id) {
                self.rows.push(row);
                self.ids.push(id);
            }
        }
    }
}

impl Settings {
    /// Title and rows of setup step `step`, on its own page.
    pub(crate) fn setup_rows(&self, step: Step) -> (String, Vec<SettingRow>, Vec<RowId>) {
        let Some(ui) = self.ui.upgrade() else {
            return (step.title().into(), vec![], vec![]);
        };
        let mut rows = Rows::default();
        let next = rows.push(RowId::SetupNext, "Continue", "");
        next.kind = kind::ACTION;
        match step {
            Step::Welcome => {
                next.label = "Start".into();
                next.description = "A few questions. Change any later in Settings.".into();
                let powered = self
                    .bt
                    .as_ref()
                    .and_then(|b| b.adapter.as_ref())
                    .is_some_and(|a| a.powered);
                if powered && self.store.get().bluetooth_enabled {
                    let r = rows.push(RowId::BtPairPage, "Pair a Bluetooth remote", "Optional");
                    r.icon = icon("bluetooth", &ui);
                    r.description = "USB and the TV's remote need nothing.".into();
                }
            }
            Step::Network => {
                match self.connection() {
                    Some(how) => {
                        let using = if how == "Ethernet" {
                            "Ethernet"
                        } else {
                            "Wi-Fi"
                        };
                        next.value = format!("Connected using {using}").into();
                        next.tone = tone::SUCCESS;
                        next.description = if how == "Ethernet" && !self.store.get().wifi_enabled {
                            "Wi-Fi is off: the cable does the work.".into()
                        } else {
                            format!("The box is online through {how}.").into()
                        };
                    }
                    None => {
                        next.label = "Skip for now".into();
                        next.description = "Drives and discs play without one.".into();
                    }
                }
                // Not a VPN yet: Settings has it, for later.
                rows.take(self.net_rows_with(&ui, false), |id| {
                    !matches!(
                        id,
                        RowId::Vpn(_) | RowId::VpnAdd | RowId::VpnOpen(_) | RowId::VpnSwitch(_)
                    )
                });
            }
            Step::TimeZone => {
                next.description = match &self.store.get().time_zone {
                    Some(z) => format!("The clock shows {}'s time.", zones::city(z)),
                    None => "The clock shows UTC until you choose.".into(),
                }
                .into();
                // System > Time zone's regions, right here.
                rows.take(self.zone_rows(None), |_| true);
            }
            Step::Keyboard => {
                next.description = "Choose the layout printed on your keyboard's keys.".into();
                let mut maps = Rows::default();
                self.input_map_rows(&mut maps);
                rows.take(maps.finish(), |id| {
                    *id == RowId::Choice(ChoiceKind::KeyboardLayout)
                });
            }
            Step::Display => {
                next.description = match self.display() {
                    Some(d) => format!(
                        "The TV shows {} at {}. If the picture looks wrong, change it below.",
                        d.ui_mode.size_label(),
                        d.ui_mode.rate_label()
                    ),
                    None => "If the picture looks wrong, change it below.".into(),
                }
                .into();
                rows.take(self.display_rows(), |id| {
                    matches!(id, RowId::Resolution | RowId::RefreshRate)
                });
                let n = rows.ids.len();
                rows.take(self.display_rows(), |id| *id == RowId::TakeOverInput);
                if let Some(r) = rows.rows.get_mut(n) {
                    r.header = "TV".into();
                    r.description = "Waking the box also switches the TV to it.".into();
                }
            }
            Step::Sound => {
                let n = rows.ids.len();
                rows.take(self.sound_rows(&ui), |id| {
                    *id == RowId::Choice(ChoiceKind::AudioOutput)
                });
                rows.rows[0].description = if rows.ids.len() > n {
                    "Sound goes to the device plugged in last. Choose another below."
                } else {
                    "No sound device yet. Plug in or pair one: Settings > Sound has them."
                }
                .into();
            }
            Step::Apps => match &self.setup_apps {
                None => {
                    next.description = "Looking for apps…".into();
                    next.busy = true;
                }
                Some(Err(_)) => {
                    next.label = "Skip for now".into();
                    next.description = "Apps can't be listed now (no network?). The App Store, on Home, has them later.".into();
                }
                Some(Ok(apps)) => {
                    let n = self.setup_picked.len();
                    next.description = "Pick apps to install now. They install in the App Store when setup is done; more are there.".into();
                    if n > 0 {
                        next.value = format!("{n} to install").into();
                    }
                    for (i, a) in apps.iter().enumerate() {
                        let r = rows.push(RowId::SetupApp(a.id.clone()), &a.name, "");
                        r.kind = kind::SWITCH;
                        r.on = self.setup_picked.contains(&a.id);
                        r.description = a.summary.as_str().into();
                        if i == 0 {
                            r.header = "THE APP STORE'S".into();
                        }
                    }
                }
            },
            Step::Done => {
                next.label = "Go to Home".into();
                next.description = match self.setup_picked.len() {
                    0 => "More apps are in the App Store, on Home.".to_string(),
                    1 => "The App Store opens and installs the app you picked.".into(),
                    n => format!("The App Store opens and installs the {n} apps you picked."),
                }
                .into();
            }
        }
        let (rows, ids) = rows.finish();
        (step.title().into(), rows, ids)
    }

    /// How the box is online, if it is: "Ethernet", or the Wi-Fi network.
    pub(crate) fn connection(&self) -> Option<String> {
        let net = self.net.as_ref()?;
        let up = |k: LinkKind| {
            net.interfaces
                .iter()
                .any(|i| i.kind == k && i.state == LinkState::Connected && i.ipv4.is_some())
        };
        if up(LinkKind::Ethernet) {
            return Some("Ethernet".into());
        }
        match net.wifi.as_ref().map(|w| &w.state) {
            Some(WifiState::Connected { ssid }) if up(LinkKind::Wifi) => {
                Some(format!("Wi-Fi ({ssid})"))
            }
            _ => None,
        }
    }
}
