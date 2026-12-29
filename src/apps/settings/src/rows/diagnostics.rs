//! System > Developer: its switches, then a row for each page of what
//! the devices report (`crate::diagnostics` makes their lines).

use super::*;
use crate::diagnostics::Line;

impl DiagPage {
    pub(crate) fn title(self) -> String {
        match self {
            DiagPage::Bridge => tr!("Debug bridge"),
            DiagPage::Display => tr!("Display"),
            DiagPage::Resolutions => tr!("Resolutions"),
            DiagPage::Signal => tr!("Signal"),
            DiagPage::Decoders => tr!("Hardware decoders"),
            DiagPage::Audio => tr!("Audio"),
            DiagPage::Bluetooth => "Bluetooth".into(),
            DiagPage::Batteries => tr!("Batteries"),
            DiagPage::Services => tr!("Services"),
        }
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
    /// Developer's own rows: the switches, then a row a sub-page.
    pub(crate) fn diagnostics_rows(&self) -> (Vec<SettingRow>, Vec<RowId>) {
        let s = self.store.get();
        let mut rows = Rows::default();
        let r = rows.push(RowId::ShowUiFps, tr!("Show UI frame rate"), "");
        r.kind = kind::SWITCH;
        r.on = s.show_ui_fps;
        r.description = tr!("Frames per second and how long they take, on screen.").into();
        let r = rows.push(RowId::ShowSystemStats, tr!("Show system stats"), "");
        r.kind = kind::SWITCH;
        r.on = s.show_system_stats;
        r.description = tr!("CPU, memory, load, temperature, resolutions.").into();
        let r = rows.push(RowId::ShowErrorDetails, tr!("Show error details"), "");
        r.kind = kind::SWITCH;
        r.on = s.show_error_details;
        r.description = tr!("Why something failed, in technical terms: for developers.").into();

        // The debug bridge, where bridged runs (development builds).
        if let Some(b) = &self.bridge {
            let on = s.debug_bridge;
            let r = rows.push(
                RowId::Page(Page::Diag(DiagPage::Bridge)),
                DiagPage::Bridge.title(),
                if on { tr!("On") } else { tr!("Off") },
            );
            r.header = tr!("DEVELOPMENT").into();
            r.description = match (on, b.sessions.len()) {
                (true, n) if n > 0 => trn!("{n} computer connected." | "{n} computers connected." % n),
                _ => tr!("A root shell for a computer on this network."),
            }
            .into();
        }

        let display = self.display();
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Display)),
            DiagPage::Display.title(),
            display.as_ref().map_or(tr!("None"), |d| {
                d.tv_name.clone().unwrap_or_else(|| d.connector.clone())
            }),
        );
        r.header = tr!("WHAT THE DEVICES REPORT").into();
        r.description = tr!("The TV, the mode it runs and the sound it declares.").into();
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Signal)),
            DiagPage::Signal.title(),
            "",
        );
        r.description = tr!("What the box sends, and the HDR, colour and rates the TV takes.").into();

        let value = match self.decoders.as_deref() {
            None => tr!("Looking…"),
            Some([]) => tr!("None"),
            Some(list) => {
                let mut apis: Vec<String> = list.iter().map(|d| d.api.label()).collect();
                apis.dedup();
                apis.join(" · ")
            }
        };
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Decoders)),
            DiagPage::Decoders.title(),
            value,
        );
        r.description = tr!("The video decoders in the hardware, and their codecs.").into();

        let (value, t) = match &self.audio {
            None => (tr!("Not running"), tone::WARNING),
            Some(a) => (trn!("{n} device" | "{n} devices" % a.outputs.len()), tone::NORMAL),
        };
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Audio)),
            DiagPage::Audio.title(),
            value,
        );
        r.tone = t;
        r.description = tr!("What each audio device reports: formats, rates, channels.").into();

        let (value, t) = match &self.bt {
            None => (tr!("Not running"), tone::WARNING),
            Some(b) if b.adapter.is_none() => (tr!("No adapter"), tone::NORMAL),
            Some(b) => (trn!("{n} device" | "{n} devices" % b.devices.len()), tone::NORMAL),
        };
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Bluetooth)),
            DiagPage::Bluetooth.title(),
            value,
        );
        r.tone = t;
        r.description = tr!("The adapter, and every device it knows.").into();

        let batteries = self.all_batteries().len();
        if batteries > 0 {
            rows.push(
                RowId::Page(Page::Diag(DiagPage::Batteries)),
                DiagPage::Batteries.title(),
                trn!("{n} battery" | "{n} batteries" % batteries),
            );
        }

        let (value, t) = match &self.init_services {
            None => (tr!("Not reachable"), tone::WARNING),
            Some(list) => match list.iter().filter(|s| !s.running).count() {
                0 => (trn!("{n} running" | "{n} running" % list.len()), tone::NORMAL),
                n => (tr!("{} stopped", n), tone::DANGER),
            },
        };
        let r = rows.push(
            RowId::Page(Page::Diag(DiagPage::Services)),
            DiagPage::Services.title(),
            value,
        );
        r.tone = t;
        r.description = tr!("init's services, each restartable.").into();
        rows.finish()
    }

    /// The rows of Developer's page `page`.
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
                    .rposition(|l| l.label == tr!("Current mode") || l.label == tr!("Menus"))
                    .map_or(lines.len(), |i| i + 1);
                let mut lines = lines.into_iter();
                push_lines(&mut rows, lines.by_ref().take(at).collect());
                if let Some(d) = display {
                    let r = rows.push(
                        RowId::Page(Page::Diag(DiagPage::Resolutions)),
                        DiagPage::Resolutions.title(),
                        trn!("{n} mode" | "{n} modes" % d.offered.len()),
                    );
                    r.description = tr!("Every mode the TV offers, by resolution.").into();
                }
                push_lines(&mut rows, lines.collect());
            }
            DiagPage::Resolutions => push_lines(&mut rows, d::resolution_lines(display)),
            DiagPage::Signal => push_lines(&mut rows, d::signal_page_lines(display)),
            DiagPage::Decoders => match self.decoders.as_deref() {
                None => {
                    rows.info(tr!("Hardware decoders"), tr!("Looking…"));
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
