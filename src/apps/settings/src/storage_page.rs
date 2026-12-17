//! Settings > Storage: how much is free, then the apps by size (each
//! opening its page) and the drives plugged in.

use crate::app_page::{measure, ROW_ICON};
use crate::rows::{kind, RowId, Rows};
use crate::storage::{self, format_size};
use crate::SettingRow;
use crate::{icon, later, Settings, SettingsWindow};
use std::collections::HashMap;
use std::path::PathBuf;

impl Settings {
    /// Measure every app on one thread; the page sorts them once all are.
    /// A run under way is let finish, then started again.
    pub(super) fn measure_storage_apps(&mut self) {
        if self.storage_measuring {
            self.storage_measure_again = true;
            return;
        }
        self.storage_measuring = true;
        let data = matte_settings::data_dir();
        let apps: Vec<(String, PathBuf, bool)> = storage::app_order(&self.apps, None)
            .into_iter()
            .map(|a| {
                let sandboxed = a.source == matte_app::AppSource::Sandboxed;
                (a.id.clone(), PathBuf::from(&a.dir), sandboxed)
            })
            .collect();
        let spawned = std::thread::Builder::new()
            .name("storage-apps".into())
            .spawn(move || {
                let sizes: HashMap<String, u64> = apps
                    .into_iter()
                    .map(|(id, dir, sandboxed)| {
                        let total = measure(&data, &id, &dir, sandboxed).total();
                        (id, total)
                    })
                    .collect();
                later(move |s| s.storage_apps_measured(sizes));
            });
        if let Err(e) = spawned {
            self.storage_measuring = false;
            log::warn!("storage: {e}");
        }
    }

    fn storage_apps_measured(&mut self, sizes: HashMap<String, u64>) {
        self.storage_measuring = false;
        // The list sorts now: the focus stays on the app it was on.
        self.keep_focus(|s| s.storage_sizes = Some(sizes));
        if std::mem::take(&mut self.storage_measure_again) {
            self.measure_storage_apps();
        }
        self.show_storage();
    }

    /// The sizes measured, if every app listed now has one.
    pub(super) fn storage_sizes_complete(&self) -> Option<&HashMap<String, u64>> {
        self.storage_sizes.as_ref().filter(|sizes| {
            storage::app_order(&self.apps, None)
                .iter()
                .all(|a| sizes.contains_key(&a.id))
        })
    }

    /// The Storage page's rows: the apps, then the drives plugged in.
    pub(crate) fn storage_rows(&self, ui: &SettingsWindow) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let sizes = self.storage_sizes_complete();
        let apps = storage::app_order(&self.apps, sizes);
        if apps.is_empty() {
            let r = rows.info("No apps", "");
            r.header = "APPS".into();
        }
        for (n, a) in apps.iter().enumerate() {
            let value = match sizes.and_then(|sizes| sizes.get(&a.id)) {
                Some(&size) => format_size(size),
                None => "Measuring…".into(),
            };
            let r = rows.push(RowId::App(a.id.clone()), &a.name, value);
            r.kind = kind::NAV;
            r.busy = sizes.is_none();
            if n == 0 {
                r.header = "APPS".into();
            }
            match self.app_icon(a.icon.as_deref(), ROW_ICON) {
                Some(p) => {
                    r.has_picture = true;
                    r.picture = p;
                }
                None => r.icon = icon("grid", ui),
            }
        }
        for (n, (name, value)) in storage::external_drives(&self.storage, self.volumes())
            .into_iter()
            .enumerate()
        {
            let r = rows.info(&name, value);
            r.icon = icon("storage", ui);
            if n == 0 {
                r.header = "USB DRIVES".into();
            }
        }
        rows.finish()
    }
}
