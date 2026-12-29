//! Settings > System > Apps > an app: what it is, what it takes on the disk, and
//! clearing its cache or its local storage (decision 0031). A sandboxed
//! app (decision 0038) also shows its permissions, can go back to the
//! version before (appd keeps it), and can be uninstalled (decision 0060).
//!
//! Sizes are measured, and folders emptied, on threads: a cache of
//! thousands of pictures takes a moment. An app that is open (under
//! Settings, or Settings itself) isn't cleared: it would find its files
//! gone under it.

use super::*;
use std::path::{Path, PathBuf};

/// An app's icon in the Apps list, and on the card at the top of its page
/// (ListRow).
pub const ROW_ICON: (f32, f32) = (40.0, 40.0);
pub const CARD_ICON: (f32, f32) = (56.0, 56.0);

/// What an app takes on the disk, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    /// The app itself: its folder.
    pub program: u64,
    /// What it keeps: its data folder, its LocalStorage in it.
    pub local: u64,
    /// Its CacheStorage.
    pub cache: u64,
}

impl Usage {
    pub fn total(&self) -> u64 {
        self.program + self.local + self.cache
    }
}

/// Which of an app's stores to clear.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clear {
    Cache,
    Local,
}

/// Where app `id` keeps its data (its LocalStorage is in it) and its
/// cache, under the data partition `data`.
pub fn folders(data: &Path, id: &str) -> (PathBuf, PathBuf) {
    (
        data.join("app-data").join(id),
        matte_storage::cache_dir(data, id),
    )
}

/// A sandboxed app's (appd's folder for it, `dir`): its versions, its
/// data and its cache, side by side.
pub fn sandboxed_folders(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    (dir.join("versions"), dir.join("data"), dir.join("cache"))
}

/// Measure app `id`, its program in `dir`.
pub fn measure(data: &Path, id: &str, dir: &Path, sandboxed: bool) -> Usage {
    let (program, local, cache) = if sandboxed {
        sandboxed_folders(dir)
    } else {
        let (local, cache) = folders(data, id);
        (dir.to_path_buf(), local, cache)
    };
    Usage {
        program: matte_storage::dir_size(&program),
        local: matte_storage::dir_size(&local),
        cache: matte_storage::dir_size(&cache),
    }
}

/// A permission, as the viewer reads it.
pub fn permission_label(p: &str) -> String {
    match p {
        "network" => tr!("The internet and your network"),
        "storage.shared.media:ro" => tr!("Your drives (read)"),
        "storage.shared.media:rw" => tr!("Your drives (read and change)"),
        "apps.install" => tr!("Installs and uninstalls apps"),
        p => p.into(),
    }
}

/// Empty app `id`'s `store`.
pub fn clear(data: &Path, id: &str, store: Clear) -> std::io::Result<()> {
    let (local, cache) = folders(data, id);
    matte_storage::empty_dir(match store {
        Clear::Cache => &cache,
        Clear::Local => &local,
    })
}

impl Settings {
    fn scale(&self) -> f32 {
        self.ui
            .upgrade()
            .map_or(1.0, |ui| ui.window().scale_factor())
    }

    /// App icon `path` at `size` (logical pixels), once decoded.
    pub(super) fn app_icon(&self, path: Option<&str>, size: (f32, f32)) -> Option<slint::Image> {
        let key = (path?.to_string(), matte_picture::px(size, self.scale()));
        self.app_icons.get(&key).cloned().flatten()
    }

    /// Decode, on a thread, the apps' icons not decoded yet at this scale,
    /// for the list and for the pages. They show once ready.
    pub(super) fn want_app_icons(&mut self) {
        let scale = self.scale();
        let mut want = Vec::new();
        for path in self.apps.iter().filter_map(|a| a.icon.clone()) {
            for size in [ROW_ICON, CARD_ICON] {
                let key = (path.clone(), matte_picture::px(size, scale));
                if !self.app_icons.contains_key(&key) {
                    self.app_icons.insert(key.clone(), None);
                    want.push(key);
                }
            }
        }
        if want.is_empty() {
            return;
        }
        let spawned = std::thread::Builder::new()
            .name("app-icons".into())
            .spawn(move || {
                let decoded: Vec<_> = want
                    .into_iter()
                    .filter_map(|(path, px)| {
                        let img = matte_picture::open(Path::new(&path))
                            .map_err(|e| log::warn!("apps: {path}: {e}"))
                            .ok()?
                            .into_rgba8();
                        let img = matte_picture::cover_rgba(&img, px);
                        Some(((path, px), matte_picture::rgba_buffer(&img)))
                    })
                    .collect();
                later(move |s| {
                    for (key, buf) in decoded {
                        s.app_icons
                            .insert(key, Some(matte_picture::rgba_image(buf)));
                    }
                });
            });
        if let Err(e) = spawned {
            log::warn!("apps: {e}");
        }
    }

    /// The app whose page is open, while it is.
    pub(super) fn app_sub_page(&self) -> Option<String> {
        match self.page() {
            Some(Page::App(id)) => Some(id),
            _ => None,
        }
    }

    fn app_info(&self, id: &str) -> Option<&AppInfo> {
        self.apps.iter().find(|a| a.id == id && a.error.is_none())
    }

    /// Open app `id`'s page, and measure it.
    pub(super) fn open_app_page(&mut self, id: String) {
        self.open_page(Page::App(id.clone()));
        self.app_usage = None;
        self.measure_app(id);
    }

    /// Measure app `id` on a thread; its page shows it once done. A
    /// sandboxed app's permissions and versions come from appd.
    pub(super) fn measure_app(&self, id: String) {
        let Some(a) = self.app_info(&id) else {
            return;
        };
        let dir = PathBuf::from(&a.dir);
        let sandboxed = a.source == matte_app::AppSource::Sandboxed;
        let data = matte_settings::data_dir();
        let spawned = std::thread::Builder::new()
            .name("app-usage".into())
            .spawn(move || {
                let usage = measure(&data, &id, &dir, sandboxed);
                let appd = sandboxed
                    .then(|| {
                        use matte_api::appd;
                        appd::call::<_, appd::ListReply>(appd::LIST, &matte_api::Empty {})
                            .map_err(|e| log::warn!("apps: appd: {e}"))
                            .ok()?
                            .apps
                            .into_iter()
                            .find(|a| a.id == id)
                    })
                    .flatten();
                later(move |s| {
                    if s.app_sub_page().as_deref() == Some(id.as_str()) {
                        s.app_appd = appd;
                        s.app_usage = Some((id, usage));
                    }
                });
            });
        if let Err(e) = spawned {
            log::warn!("apps: {e}");
        }
    }

    /// Go back to the open app's version before (appd), then say so.
    pub(super) fn roll_back_app(&mut self) {
        let Some(id) = self.app_sub_page() else {
            return;
        };
        let Some(a) = self.app_info(&id) else { return };
        if a.running {
            return;
        }
        let name = a.name.clone();
        let spawned = std::thread::Builder::new()
            .name("app-rollback".into())
            .spawn(move || {
                use matte_api::appd;
                let r = appd::call::<_, appd::VersionReply>(
                    appd::ROLLBACK,
                    &appd::Id { id: id.clone() },
                );
                later(move |s| {
                    match r {
                        Ok(v) => {
                            log::info!("apps: {id}: back to {}", v.version);
                            s.flash(tr!("{} is back to version {}", name, v.version), 0);
                        }
                        Err(e) => {
                            log::error!("apps: {id}: can't roll back: {e}");
                            s.toast(
                                matte_settings::failure(tr!("Couldn't go back"), appd::reason(&e)),
                                2,
                            );
                        }
                    }
                    s.measure_app(id);
                });
            });
        if let Err(e) = spawned {
            log::warn!("apps: {e}");
        }
    }

    /// Uninstall the open (sandboxed) app with appd, on a thread, then say
    /// so. The list follows the shell's news of it.
    pub(super) fn uninstall_app(&mut self) {
        let Some(id) = self.app_sub_page() else {
            return;
        };
        let Some(a) = self.app_info(&id) else { return };
        let name = a.name.clone();
        let spawned = std::thread::Builder::new()
            .name("app-uninstall".into())
            .spawn(move || {
                use matte_api::appd;
                let r = appd::call::<_, matte_api::Empty>(
                    appd::UNINSTALL,
                    &appd::Id { id: id.clone() },
                );
                later(move |s| match r {
                    Ok(_) => {
                        log::info!("apps: {id} uninstalled");
                        s.app_uninstalled(&id);
                        s.flash(tr!("{} is uninstalled", name), 0);
                    }
                    Err(e) => {
                        log::error!("apps: {id}: can't uninstall: {e}");
                        s.toast(
                            tr!("Couldn't uninstall {}: {}", name, appd::reason(&e)),
                            2,
                        );
                    }
                });
            });
        if let Err(e) = spawned {
            log::warn!("apps: {e}");
        }
    }

    /// `id` is gone: its page closes, back to the list it was opened from
    /// (Apps or Storage), unless the user already left it.
    pub(super) fn app_uninstalled(&mut self, id: &str) {
        if self.app_sub_page().as_deref() != Some(id) {
            return;
        }
        self.keep_focus(|s| {
            s.nav.close_sub_page();
            s.page_closed();
        });
    }

    /// Empty the open app's `store` on a thread, then say so and measure it
    /// again.
    pub(super) fn clear_app(&mut self, store: Clear) {
        let Some(id) = self.app_sub_page() else {
            return;
        };
        let Some(a) = self.app_info(&id) else { return };
        if a.running {
            return;
        }
        let name = a.name.clone();
        let sandboxed =
            (a.source == matte_app::AppSource::Sandboxed).then(|| PathBuf::from(&a.dir));
        let data = matte_settings::data_dir();
        let spawned = std::thread::Builder::new()
            .name("app-clear".into())
            .spawn(move || {
                let r = match (&sandboxed, store) {
                    (Some(dir), Clear::Cache) => {
                        matte_storage::empty_dir(&sandboxed_folders(dir).2)
                    }
                    // appd empties its data and its cache.
                    (Some(_), Clear::Local) => {
                        use matte_api::appd;
                        appd::call::<_, matte_api::Empty>(
                            appd::CLEAR_DATA,
                            &appd::Id { id: id.clone() },
                        )
                        .map(|_| ())
                        .map_err(|e| std::io::Error::other(appd::reason(&e)))
                    }
                    (None, _) => clear(&data, &id, store),
                };
                later(move |s| {
                    match r {
                        Ok(()) => {
                            log::info!("apps: {id}: {store:?} cleared");
                            s.flash(
                                match store {
                                    Clear::Cache => tr!("{}'s cache cleared", name),
                                    Clear::Local => tr!("{}'s local storage cleared", name),
                                },
                                0,
                            );
                        }
                        Err(e) => {
                            log::error!("apps: {id}: can't clear {store:?}: {e}");
                            s.toast(tr!("Couldn't clear {}'s data. Try again.", name), 2);
                        }
                    }
                    s.measure_app(id);
                });
            });
        if let Err(e) = spawned {
            log::warn!("apps: {e}");
        }
    }

    /// The open app's page: what it is, its sizes, the two buttons.
    pub(super) fn app_page_rows(&self, id: &str) -> (Vec<SettingRow>, Vec<RowId>) {
        let mut rows = Rows::default();
        let Some(a) = self.app_info(id) else {
            let r = rows.info(tr!("Not installed"), "");
            r.description = tr!("This app was removed.").into();
            return rows.finish();
        };
        let appd = self.app_appd.as_ref().filter(|x| x.id == id);
        self.app_about_rows(&mut rows, a, appd);
        self.app_storage_rows(&mut rows, id);
        self.app_action_rows(&mut rows, a, id, appd);
        rows.finish()
    }

    /// The app: its icon and name, where it comes from, what it may reach
    /// and open, and whether it is open now.
    fn app_about_rows(&self, rows: &mut Rows, a: &AppInfo, appd: Option<&matte_api::appd::App>) {
        use matte_app::AppSource;
        // Its icon and name, at the top.
        let picture = self.app_icon(a.icon.as_deref(), CARD_ICON);
        let r = rows.info(&a.name, tr!("Version {}", a.version));
        r.header = tr!("ABOUT").into();
        r.kind = kind::CARD;
        r.has_picture = picture.is_some();
        r.picture = picture.unwrap_or_default();
        if !r.has_picture {
            if let Some(ui) = self.ui.upgrade() {
                r.icon = icon("grid", &ui);
            }
        }
        let r = rows.info(
            tr!("Source"),
            match a.source {
                AppSource::System => tr!("Comes with Matte"),
                AppSource::Sandboxed => tr!("Signed, sandboxed"),
            },
        );
        r.description = a.dir.as_str().into();
        rows.info(tr!("Id"), a.id.as_str());
        if let Some(x) = appd {
            let r = rows.info(
                tr!("Permissions"),
                if x.permissions.is_empty() {
                    tr!("None")
                } else {
                    x.permissions.len().to_string()
                },
            );
            r.description = if x.permissions.is_empty() {
                tr!("It reaches nothing outside its own folders.").into()
            } else {
                x.permissions
                    .iter()
                    .map(|p| permission_label(p))
                    .collect::<Vec<_>>()
                    .join(" · ")
                    .into()
            };
            if let Some(src) = &x.source {
                rows.info(tr!("From"), src.as_str());
            }
        }
        if !a.launcher {
            rows.info(tr!("Icon on Home"), tr!("Icon" => "None"));
        }
        if !a.uris.is_empty() {
            let opens: Vec<String> = a
                .uris
                .iter()
                .map(|h| {
                    if a.default_for.contains(h) {
                        tr!("{} (chosen in apps.toml)", h)
                    } else {
                        h.clone()
                    }
                })
                .collect();
            rows.info(tr!("Opens links"), opens.join(", "));
        }
        if a.channels > 0 {
            rows.info(tr!("Rows on Home"), a.channels.to_string());
        }
        if a.running {
            let r = rows.info(tr!("Status"), tr!("Open now"));
            r.tone = tone::SUCCESS;
        }
    }

    /// What the app takes on the disk, once measured.
    fn app_storage_rows(&self, rows: &mut Rows, id: &str) {
        let usage = self
            .app_usage
            .as_ref()
            .filter(|(u, _)| u == id)
            .map(|(_, u)| *u);
        let size = |f: fn(&Usage) -> u64| {
            usage.map_or(tr!("Measuring…"), |u| {
                matte_settings::labels::size(f(&u))
            })
        };
        let r = rows.info(tr!("App"), size(|u| u.program));
        r.busy = usage.is_none();
        r.header = tr!("STORAGE").into();
        r.description = tr!("The app itself.").into();
        let r = rows.info(tr!("Local storage"), size(|u| u.local));
        r.busy = usage.is_none();
        r.description = tr!("Sign-ins, settings, where you stopped.").into();
        let r = rows.info(tr!("Cache"), size(|u| u.cache));
        r.busy = usage.is_none();
        r.description = tr!("Emptied by itself when space runs short.").into();
        rows.info(tr!("Total"), size(Usage::total));
    }

    /// Uninstall, Go back, Clear cache and Clear local storage (or why
    /// they wait).
    fn app_action_rows(&self, rows: &mut Rows, a: &AppInfo, id: &str, appd: Option<&matte_api::appd::App>) {
        use matte_app::AppSource;
        // Any sandboxed app, open or not (appd stops it first); never
        // one that comes with Matte.
        if a.source == AppSource::Sandboxed {
            let armed = self.armed.as_ref() == Some(&(RowId::AppUninstall, id.to_string()));
            let r = rows.push(
                RowId::AppUninstall,
                if armed {
                    tr!("Press OK again to uninstall")
                } else {
                    tr!("Uninstall")
                },
                "",
            );
            r.header = tr!("UNINSTALL").into();
            r.kind = kind::ACTION;
            r.tone = tone::DANGER;
            r.description =
                tr!("Removes {} from the box, with everything it kept.", a.name).into();
        }

        // An open app would find its files gone under it.
        let close_first = |rows: &mut Rows, label: String| {
            let r = rows.info(label, tr!("Close it first"));
            r.tone = tone::WARNING;
            r.description =
                tr!("{} is open. Leave it (Home) to clear its data.", a.name).into();
        };
        if a.running {
            close_first(rows, tr!("Clear cache"));
            close_first(rows, tr!("Clear local storage"));
            return;
        }
        let previous = appd.and_then(|x| {
            let current = x.current.as_deref().unwrap_or(&x.version);
            x.versions.iter().find(|v| v.as_str() != current).cloned()
        });
        if let Some(v) = previous {
            let r = rows.push(RowId::AppRollBack, tr!("Go back to version {}", v), "");
            r.header = tr!("VERSION").into();
            r.kind = kind::ACTION;
            r.description = tr!("If this version of {} misbehaves. Its data stays as it is.", a.name)
            .into();
        }
        let r = rows.push(RowId::AppClearCache, tr!("Clear cache"), "");
        r.kind = kind::ACTION;
        r.description = tr!("{} fetches or makes again what it needs, the next time it is opened.", a.name)
        .into();
        let armed = self.armed.as_ref() == Some(&(RowId::AppClearLocal, id.to_string()));
        let r = rows.push(
            RowId::AppClearLocal,
            if armed {
                tr!("Press OK again to clear local storage")
            } else {
                tr!("Clear local storage")
            },
            "",
        );
        r.kind = kind::ACTION;
        r.tone = tone::DANGER;
        r.description = tr!("Removes everything {} kept. It starts as new.", a.name).into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_apps_stores_are_measured_and_cleared_apart() {
        let data = std::env::temp_dir().join(format!("matte-settings-app-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        let id = "org.example.a";
        let (local_dir, cache_dir) = folders(&data, id);
        let local = matte_storage::LocalStorage::new(matte_storage::local_dir(&local_dir));
        let cache = matte_storage::CacheStorage::new(&cache_dir);
        local.set("token", vec![0u8; 40_000]).unwrap();
        cache.set("poster", vec![0u8; 200_000]).unwrap();
        let program = data.join("apps/a");
        std::fs::create_dir_all(&program).unwrap();
        std::fs::write(program.join("a"), vec![0u8; 10_000]).unwrap();

        let u = measure(&data, id, &program, false);
        assert!(u.local >= 40_000 && u.local < 100_000, "{u:?}");
        assert!(u.cache >= 200_000 && u.cache < 300_000, "{u:?}");
        assert!(u.program >= 10_000, "{u:?}");
        assert_eq!(u.total(), u.program + u.local + u.cache);

        clear(&data, id, Clear::Cache).unwrap();
        assert!(!cache.contains("poster") && local.contains("token"));
        clear(&data, id, Clear::Local).unwrap();
        assert!(!local.contains("token"));
        assert!(local_dir.is_dir() && cache_dir.is_dir(), "the folders stay");
        // An app that never stored anything.
        assert_eq!(
            measure(&data, "org.example.none", &data.join("nope"), false),
            Usage::default()
        );
        clear(&data, "org.example.none", Clear::Local).unwrap();
        let _ = std::fs::remove_dir_all(&data);
    }

    /// A sandboxed app: appd's folder holds its versions, data and cache.
    #[test]
    fn a_sandboxed_apps_folders_are_appds() {
        let dir = std::env::temp_dir().join(format!("matte-settings-sbx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (sub, n) in [
            ("versions/1.0.0", 30_000),
            ("data", 20_000),
            ("cache", 10_000),
        ] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
            std::fs::write(dir.join(sub).join("f"), vec![0u8; n]).unwrap();
        }
        let u = measure(Path::new("/nonexistent"), "org.example.s", &dir, true);
        assert!(u.program >= 30_000 && u.program < 50_000, "{u:?}");
        assert!(u.local >= 20_000 && u.local < 30_000, "{u:?}");
        assert!(u.cache >= 10_000 && u.cache < 20_000, "{u:?}");
        assert_eq!(permission_label("network"), "The internet and your network");
        assert_eq!(
            permission_label("apps.install"),
            "Installs and uninstalls apps"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
