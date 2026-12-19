//! System > Diagnostics: its switches, then a row for each page of what
//! the devices report (`crate::diagnostics` makes their lines).

use super::*;
use crate::diagnostics::Line;

impl DiagPage {
    pub(crate) fn title(self) -> &'static str {
        match self {
            DiagPage::Bridge => "Debug bridge",
            DiagPage::Display => "Display",
            DiagPage::Resolutions => "Resolutions",
            DiagPage::Signal => "Signal",
            DiagPage::Decoders => "Hardware decoders",
            DiagPage::Audio => "Audio",
            DiagPage::Bluetooth => "Bluetooth",
            DiagPage::Batteries => "Batteries",
            DiagPage::Services => "Services",
        }
    }
}

/// "1 device", "3 devices".
fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

/// Lines as rows that only show a value.
fn push_lines(rows: &mut Rows, lines: Vec<Line>) {
    for l in lines {
        let r = rows.info(&l.label, l.value);
        r.header = l.header.into();
        r.description = l.description.into();
        r.tone = l.tone;
    }
}

impl Settings {
    /// Diagnostics' own rows: the switches, then a row a sub-page.
    pub(crate) fn diagnostics_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let mut rows = Rows::default();
        let r = rows.push(RowId::ShowUiFps, "Show UI frame rate", "");
        r.kind = kind::SWITCH;
        r.on = s.show_ui_fps;
        r.description = "Frames per second, on screen.".into();
        let r = rows.push(RowId::ShowSystemStats, "Show system stats", "");
        r.kind = kind::SWITCH;
        r.on = s.show_system_stats;
        r.description = "CPU, memory, load, temperature.".into();
        let r = rows.push(RowId::ShowErrorDetails, "Show error details", "");
        r.kind = kind::SWITCH;
        r.on = s.show_error_details;
        r.description = "Why something failed, in technical terms: for developers.".into();

        // The debug bridge, where bridged runs (development builds).
        if let Some(b) = &self.bridge {
            let on = s.debug_bridge;
            let r = rows.push(
                RowId::System(SystemPage::Diag(DiagPage::Bridge)),
                DiagPage::Bridge.title(),
                if on { "On" } else { "Off" },
            );
            r.header = "DEVELOPMENT".into();
            r.description = match (on, b.sessions.len()) {
                (true, n) if n > 0 => format!("{} connected.", count(n, "computer", "computers")),
                _ => "A root shell for a computer on this network.".into(),
            }
            .into();
        }

        let display = self.display();
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Display)),
            DiagPage::Display.title(),
            display.as_ref().map_or("None".into(), |d| {
                d.tv_name.clone().unwrap_or_else(|| d.connector.clone())
            }),
        );
        r.header = "WHAT THE DEVICES REPORT".into();
        r.description = "The TV, the mode it runs and the sound it declares.".into();
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Signal)),
            DiagPage::Signal.title(),
            "",
        );
        r.description = "What the box sends, and the HDR, colour and rates the TV takes.".into();

        let value = match self.decoders.as_deref() {
            None => "Looking…".to_string(),
            Some([]) => "None".into(),
            Some(list) => {
                let mut apis: Vec<&str> = list.iter().map(|d| d.api.label()).collect();
                apis.dedup();
                apis.join(" · ")
            }
        };
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Decoders)),
            DiagPage::Decoders.title(),
            value,
        );
        r.description = "The video decoders in the hardware, and their codecs.".into();

        let (value, t) = match &self.audio {
            None => ("Not running".to_string(), tone::WARNING),
            Some(a) => (count(a.outputs.len(), "device", "devices"), tone::NORMAL),
        };
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Audio)),
            DiagPage::Audio.title(),
            value,
        );
        r.tone = t;
        r.description = "What each audio device reports: formats, rates, channels.".into();

        let (value, t) = match &self.bt {
            None => ("Not running".to_string(), tone::WARNING),
            Some(b) if b.adapter.is_none() => ("No adapter".into(), tone::NORMAL),
            Some(b) => (count(b.devices.len(), "device", "devices"), tone::NORMAL),
        };
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Bluetooth)),
            DiagPage::Bluetooth.title(),
            value,
        );
        r.tone = t;
        r.description = "The adapter, and every device it knows.".into();

        let batteries = self.all_batteries().len();
        if batteries > 0 {
            rows.push(
                RowId::System(SystemPage::Diag(DiagPage::Batteries)),
                DiagPage::Batteries.title(),
                count(batteries, "battery", "batteries"),
            );
        }

        let (value, t) = match &self.init_services {
            None => ("Not reachable".to_string(), tone::WARNING),
            Some(list) => match list.iter().filter(|s| !s.running).count() {
                0 => (count(list.len(), "running", "running"), tone::NORMAL),
                n => (format!("{n} stopped"), tone::DANGER),
            },
        };
        let r = rows.push(
            RowId::System(SystemPage::Diag(DiagPage::Services)),
            DiagPage::Services.title(),
            value,
        );
        r.tone = t;
        r.description = "init's services, each restartable.".into();
        rows.finish()
    }

    /// The rows of Diagnostics' page `page`.
    pub(crate) fn diag_page_rows(&self, page: DiagPage) -> (Vec<SettingRow>, Vec<RowId>) {
        use crate::diagnostics as d;
        let display = self.display();
        let display = display.as_deref();
        let mut rows = Rows::default();
        match page {
            DiagPage::Bridge => self.bridge_rows(&mut rows),
            DiagPage::Display => {
                let lines = d::display_lines(display);
                // Resolutions under the mode in use.
                let at = lines
                    .iter()
                    .rposition(|l| l.label == "Current mode" || l.label == "Menus")
                    .map_or(lines.len(), |i| i + 1);
                let mut lines = lines.into_iter();
                push_lines(&mut rows, lines.by_ref().take(at).collect());
                if let Some(d) = display {
                    let r = rows.push(
                        RowId::System(SystemPage::Diag(DiagPage::Resolutions)),
                        DiagPage::Resolutions.title(),
                        count(d.offered.len(), "mode", "modes"),
                    );
                    r.description = "Every mode the TV offers, by resolution.".into();
                }
                push_lines(&mut rows, lines.collect());
            }
            DiagPage::Resolutions => push_lines(&mut rows, d::resolution_lines(display)),
            DiagPage::Signal => push_lines(&mut rows, d::signal_page_lines(display)),
            DiagPage::Decoders => match self.decoders.as_deref() {
                None => {
                    rows.info("Hardware decoders", "Looking…");
                }
                list => push_lines(&mut rows, d::decoder_lines(list)),
            },
            DiagPage::Audio => push_lines(&mut rows, d::audio_lines(self.audio.as_ref())),
            DiagPage::Bluetooth => push_lines(&mut rows, d::bt_lines(self.bt.as_ref())),
            DiagPage::Batteries => push_lines(&mut rows, d::battery_lines(&self.all_batteries())),
            DiagPage::Services => self.service_rows(&mut rows),
        }
        rows.finish()
    }
}
