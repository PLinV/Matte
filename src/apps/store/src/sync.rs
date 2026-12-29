//! The state pushed into the window: the grid, the settings and an
//! app's page.

use crate::repo::{Source, StoreApp};
use crate::{
    repo, too_old, ButtonData, CardData, Do, Head, Icons, Item, Lookup, PermissionRow, RepoRow,
    Screen, Store, StoreWindow, GRID_TILE, OS_VERSION, PAGE_TILE, SHOT,
};
use slint::{ComponentHandle, SharedString};
use matte_app::{update_model, AppInfo, AppSource};

/// A sandboxed app's permission, as the viewer reads it.
/// A permission as its page lists it: what it allows, said plainly.
fn permission(p: &str, icons: &Icons) -> PermissionRow {
    let (title, detail, icon) = match p {
        "network" => (
            tr!("Uses the internet"),
            tr!("Reaches servers on the internet and on your network"),
            icons.get_wifi(),
        ),
        "storage.shared.media:ro" => (
            tr!("Reads your drives"),
            tr!("Sees the files of the USB drives and disks plugged in"),
            icons.get_drive(),
        ),
        "storage.shared.media:rw" => (
            tr!("Reads and changes your drives"),
            tr!("Adds, changes and deletes files on the drives plugged in"),
            icons.get_drive(),
        ),
        "apps.install" => (
            tr!("Installs and uninstalls apps"),
            tr!("Asks the system for apps, and removes the ones it installed"),
            icons.get_download(),
        ),
        p => (p.to_string(), String::new(), icons.get_lock()),
    };
    PermissionRow {
        title: title.into(),
        detail: detail.into(),
        icon,
    }
}

/// "5.2 MB".
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else {
        format!("{mb:.1} MB")
    }
}

impl Store {
    /// How an app is, in a word, and its tone (0 neutral, 1 success,
    /// 2 warning, 3 accent).
    fn badge(&self, loc: &str, a: &StoreApp) -> (String, i32) {
        if let Some(j) = self.job.as_ref().filter(|j| j.id == a.id) {
            let pct = j.done * 100 / j.total.max(1);
            return match j.what {
                Do::Remove => (tr!("Removing…"), 3),
                Do::Update => (tr!("Updating · {}%", pct), 3),
                _ => (tr!("Installing · {}%", pct), 3),
            };
        }
        if self.installed.is_none() {
            return (String::new(), 0);
        }
        let release = self.found(loc, &a.id);
        match self.installed(&a.id) {
            Some(i) if i.source == AppSource::System => (tr!("Part of the system"), 1),
            Some(_) if !self.from(&a.id, loc) => {
                let other = self
                    .origin
                    .get(&a.id)
                    .and_then(|o| self.repo(o))
                    .map(|r| r.name())
                    .unwrap_or_default();
                (tr!("Installed from {}", other), 0)
            }
            Some(i) if release.is_some_and(|r| repo::older(&i.version, &r.version)) => {
                (tr!("Update available"), 2)
            }
            Some(_) => (tr!("Installed"), 1),
            // Not installed: nothing to say, unless it can't be.
            None => match &a.min_os {
                Some(m) if too_old(m) => (tr!("Needs Matte {}", m), 2),
                _ if matches!(self.release(loc, &a.id), Some(Lookup::OtherBox)) => {
                    (tr!("Not for this box"), 0)
                }
                _ => (String::new(), 0),
            },
        }
    }

    fn progress(&self, id: &str) -> f32 {
        match self.job.as_ref().filter(|j| j.id == id) {
            Some(j) if j.what != Do::Remove => j.done as f32 / j.total.max(1) as f32,
            _ => -1.0,
        }
    }

    /// Push the state to the window.
    pub(super) fn sync(&mut self) {
        if self.scale() != self.pictures_scale {
            self.rescale_pictures();
        }
        let Some(ui) = self.ui.upgrade() else { return };
        self.sync_grid(&ui);
        self.sync_settings(&ui);

        ui.set_screen(match self.screen {
            Screen::Grid => 0,
            Screen::App(..) | Screen::Unlisted(_) => 1,
            Screen::Settings => 2,
        });
        ui.set_button(self.button as i32);

        self.sync_page(&ui);
    }

    /// The grid's cards, for `items`.
    fn cards(&self, items: &[Item]) -> Vec<CardData> {
        // The same app in two repositories: say which is which.
        let twice = |id: &str| {
            items
                .iter()
                .filter(|i| matches!(i, Item::App(_, a) if a.id == id))
                .count()
                > 1
        };
        items
            .iter()
            .map(|item| match item {
                Item::App(loc, a) => {
                    let (badge, badge_tone) = self.badge(loc, a);
                    let repo_name = self.repo(loc).map(|r| r.name()).unwrap_or_default();
                    CardData {
                        name: a.name.as_str().into(),
                        summary: if twice(&a.id) {
                            format!("{} · {repo_name}", a.summary)
                        } else {
                            a.summary.clone()
                        }
                        .into(),
                        badge: badge.into(),
                        badge_tone,
                        progress: self.progress(&a.id),
                        ..self.tile(a, GRID_TILE)
                    }
                }
                Item::Unlisted(id) => {
                    let i = self.installed(id);
                    CardData {
                        name: i.map(|i| i.name.clone()).unwrap_or(id.clone()).into(),
                        summary: tr!("Its repository doesn't list it any more").into(),
                        badge: tr!("Installed").into(),
                        badge_tone: 1,
                        progress: -1.0,
                        ..i.and_then(|i| self.installed_tile(i, GRID_TILE))
                            .unwrap_or_default()
                    }
                }
            })
            .collect()
    }

    /// The grid: its cards, the header above them, and what it says
    /// without a card.
    fn sync_grid(&self, ui: &StoreWindow) {
        let why = |e: &str| matte_settings::why(e);
        let items = self.items();
        let cards = self.cards(&items);
        update_model(&self.m_cards, cards.clone());
        ui.set_focused(if self.head.is_some() {
            -1
        } else {
            self.focus as i32
        });
        ui.set_search_focused(self.head == Some(Head::Search));
        ui.set_settings_focused(self.head == Some(Head::Settings));
        ui.set_query(self.query.as_str().into());
        let searching = !self.query.is_empty();
        let n_apps = items.iter().filter(|i| matches!(i, Item::App(..))).count();
        let n_installed = self
            .installed
            .iter()
            .flatten()
            .filter(|a| a.source != AppSource::System)
            .count();
        // Nothing read yet: no count rather than "0 apps".
        let loading = n_apps == 0 && self.repos.iter().any(|r| r.loading);
        ui.set_subtitle(
            if loading {
                String::new()
            } else if searching {
                let n = self.repos.iter().filter(|r| r.index.is_some()).count();
                tr!("{} for “{}”  ·  in {}", match n_apps {
                        1 => "1 app".to_string(),
                        n => format!("{n} apps"),
                    }, self.query, match n {
                        1 => "1 repository".to_string(),
                        n => format!("{n} repositories"),
                    })
            } else {
                tr!("{}  ·  {} installed", match n_apps {
                        1 => "1 app".to_string(),
                        n => format!("{n} apps"),
                    }, n_installed)
            }
            .into(),
        );
        ui.set_loading(loading);
        ui.set_empty_text(
            if n_apps > 0 {
                String::new()
            } else if searching && !loading {
                tr!("No app matches “{}”. Back shows every app again.", self.query)
            } else if self.repos.iter().any(|r| r.loading) {
                tr!("Reading the repositories…")
            } else if let Some(r) = self.repos.iter().find(|r| r.error.is_some()) {
                tr!("{} can't be read{}. Try again later.", r.name(), why(r.error.as_deref().unwrap_or_default()))
            } else {
                tr!("No repository lists an app yet. Add one in Settings, at the top right.")
            }
            .into(),
        );
    }

    /// The store's settings: its repositories, the sign-ins, then Add a
    /// repository and Sign in.
    fn sync_settings(&self, ui: &StoreWindow) {
        let why = |e: &str| matte_settings::why(e);
        let rows: Vec<RepoRow> = self
            .repos
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let (detail, tone) = match (&r.index, &r.error) {
                    _ if r.loading && r.index.is_none() => (tr!("Reading…"), 0),
                    (None, Some(e)) => (tr!("Can't be read{}", why(e)), 2),
                    (Some(_), Some(e)) => (
                        tr!("Couldn't refresh{}: showing the copy kept", why(e)),
                        2,
                    ),
                    (Some(ix), None) => {
                        let n = match ix.apps.len() {
                            1 => "1 app".to_string(),
                            n => trn!("{n} app" | "{n} apps" % n),
                        };
                        match ix.skipped.first() {
                            Some(s) => (tr!("{} · {} skipped{}", n, ix.skipped.len(), why(s)), 2),
                            None => (n, 0),
                        }
                    }
                    (None, None) => (String::new(), 0),
                };
                let who = if r.builtin {
                    tr!("comes with Matte")
                } else {
                    tr!("added by you")
                };
                let title = if self.confirm && self.row == i && !r.builtin {
                    tr!("Remove {}? OK again", r.name())
                } else {
                    format!("{}  ·  {}  ·  {who}", r.name(), r.location)
                };
                RepoRow {
                    title: title.into(),
                    detail: detail.into(),
                    tone,
                    add: false,
                    busy: r.loading,
                }
            })
            .chain(self.accounts.iter().enumerate().map(|(i, (host, user))| {
                let row = self.repos.len() + i;
                RepoRow {
                    title: if self.confirm && self.row == row {
                        tr!("Sign out of {}? OK again", host)
                    } else {
                        tr!("{}  ·  signed in", host)
                    }
                    .into(),
                    detail: if user.is_empty() {
                        tr!("With a token")
                    } else {
                        tr!("As {}", user)
                    }
                    .into(),
                    tone: 0,
                    add: false,
                    busy: false,
                }
            }))
            .chain(std::iter::once(RepoRow {
                title: tr!("Add a repository").into(),
                detail: "owner/repository on GitHub, or an https link to a matte-repo.toml".into(),
                tone: 0,
                add: true,
                busy: false,
            }))
            .chain(std::iter::once(RepoRow {
                title: tr!("Sign in").into(),
                detail: tr!("For private repositories and registries").into(),
                tone: 0,
                add: true,
                busy: false,
            }))
            .collect();
        update_model(&self.m_repos, rows);
        ui.set_repo_row(self.row as i32);
    }

    /// An app's page, installed or not, listed or not.
    fn sync_page(&mut self, ui: &StoreWindow) {
        let icons = ui.global::<Icons>();
        let mut facts: Vec<String> = Vec::new();
        let (mut status, mut tone) = (String::new(), 0);
        let mut warning = String::new();
        let mut shots = Vec::new();
        let mut permissions: Option<Vec<PermissionRow>> = None;
        let mut official = false;
        let (name, summary, description, source, tile, id, offered) = match self.screen.clone() {
            Screen::App(loc, id) => {
                let Some(a) = self.store_app(&loc, &id) else {
                    self.screen = Screen::Grid;
                    return self.sync();
                };
                let repo_name = self.repo(&loc).map(|r| r.name()).unwrap_or_default();
                let release = self.release(&loc, &id).cloned();
                let i = self.installed(&id).cloned();
                if let Some(Lookup::Found(r)) = &release {
                    facts.push(tr!("Version {}", r.version));
                    // Its size is on Install and Update.
                    if matches!(a.source, Source::Oci(_)) {
                        permissions = Some(
                            r.permissions
                                .iter()
                                .map(|p| permission(p, &icons))
                                .collect(),
                        );
                    }
                }
                facts.extend(a.categories.iter().map(|c| {
                    let mut c = c.chars();
                    c.next()
                        .map(|f| f.to_uppercase().chain(c).collect())
                        .unwrap_or_default()
                }));
                // Matte's own repositories show as a blue seal by the name.
                if self.repo(&loc).is_some_and(|r| r.builtin) {
                    official = true;
                } else {
                    facts.push(tr!("From {}", repo_name));
                }
                (status, tone) = self.page_status(&a, &loc, &id, i.as_ref(), release.as_ref());
                // The repositories that come with Matte are its own: no
                // warning for their apps.
                let official = self.repo(&loc).is_some_and(|r| r.builtin);
                if i.is_none() && !official {
                    warning = match &a.source {
                        Source::Oci(_) => format!(
                            "Matte doesn't review the apps of repositories. This one is signed by {}, as {repo_name} says, \
                             and runs in its own sandbox: it reaches only what its permissions below allow.",
                            a.source.maker()
                        ),
                        Source::Unavailable(_) => String::new(),
                    };
                }
                shots = a
                    .screenshots
                    .iter()
                    .take(2)
                    .filter_map(|u| self.picture(Some(u), SHOT))
                    .collect();
                let offered = self.found(&loc, &id).map_or(0, |r| r.size);
                (
                    a.name.clone(),
                    a.summary.clone(),
                    a.description.clone(),
                    a.source.place(),
                    self.tile(&a, PAGE_TILE),
                    id,
                    offered,
                )
            }
            Screen::Unlisted(id) => {
                let i = self.installed(&id).cloned();
                let loc = self.origin.get(&id).cloned().unwrap_or_default();
                if let Some(i) = &i {
                    facts.push(tr!("Version {}", i.version));
                    status =
                        tr!("Installed  ·  no updates: its repository doesn't list it any more");
                }
                let tile = i
                    .as_ref()
                    .and_then(|i| self.installed_tile(i, PAGE_TILE))
                    .unwrap_or_default();
                (
                    i.map(|i| i.name).unwrap_or(id.clone()),
                    tr!("Installed from {}", loc),
                    String::new(),
                    String::new(),
                    tile,
                    id,
                    0,
                )
            }
            Screen::Grid | Screen::Settings => return,
        };
        let (mut progress, mut busy) = (-1.0, false);
        if let Some((job_status, job_progress, job_busy)) = self.job_status(&id) {
            status = job_status;
            tone = 0;
            progress = job_progress;
            busy = job_busy;
        }
        ui.set_name(name.into());
        ui.set_official(official);
        ui.set_summary(summary.into());
        update_model(
            &self.m_facts,
            facts.into_iter().map(SharedString::from).collect(),
        );
        ui.set_description(description.into());
        ui.set_source(source.into());
        ui.set_warning(warning.into());
        ui.set_tile(tile);
        ui.set_status(status.into());
        ui.set_status_tone(tone);
        ui.set_progress(progress);
        ui.set_busy(busy);
        update_model(&self.m_shots, shots);
        ui.set_permissions_known(permissions.is_some());
        update_model(&self.m_perms, permissions.unwrap_or_default());
        let buttons = self.buttons(&icons, offered);
        update_model(&self.m_buttons, buttons);
        ui.set_dialog(self.dialog.is_some());
        ui.set_dialog_focus(self.dialog.unwrap_or(0) as i32);
        ui.set_dialog_title(tr!("Uninstall {}?", ui.get_name()).into());
    }

    /// What an app's page says of it, and the tone (as `badge`'s).
    fn page_status(
        &self,
        a: &StoreApp,
        loc: &str,
        id: &str,
        i: Option<&AppInfo>,
        release: Option<&Lookup>,
    ) -> (String, i32) {
        let why = |e: &str| matte_settings::why(e);
        match (i, release) {
            (Some(i), _) if i.source == AppSource::System => {
                (tr!("Part of the system"), 1)
            }
            (Some(_), _) if !self.from(id, loc) => (
                tr!("Installed from another repository: its updates come from there"),
                0,
            ),
            (Some(i), Some(Lookup::Found(r))) if repo::older(&i.version, &r.version) => (
                tr!("Version {} is out  ·  {} is installed", r.version, i.version),
                2,
            ),
            (Some(i), Some(Lookup::Failed(e))) => (
                tr!("Version {} is installed  ·  couldn't look for updates{}", i.version, why(e)),
                2,
            ),
            (Some(i), Some(Lookup::OtherBox)) => (
                tr!(
                    "Version {} is installed, but the latest isn't made for this box",
                    i.version
                ),
                2,
            ),
            (Some(i), Some(Lookup::Looking)) => (
                tr!("Version {} is installed  ·  looking for updates…", i.version),
                0,
            ),
            (Some(i), _) => (
                tr!("Version {} is installed and up to date", i.version),
                1,
            ),
            (None, _) if matches!(a.source, Source::Unavailable(_)) => {
                let Source::Unavailable(why) = &a.source else {
                    unreachable!()
                };
                (tr!("Can't be installed. {}", why), 2)
            }
            (None, _)
                if a.min_os
                    .as_deref()
                    .is_some_and(too_old) =>
            {
                (
                    tr!("Needs Matte {} or later: this is {}", a.min_os.clone().unwrap_or_default(), OS_VERSION),
                    2,
                )
            }
            (None, Some(Lookup::Looking) | None) => {
                (tr!("Looking for its latest release…"), 0)
            }
            (None, Some(Lookup::Failed(e))) => (tr!("Can't install it{}", why(e)), 2),
            (None, Some(Lookup::OtherBox)) => (
                tr!("Not made for this box: it needs another kind of processor"),
                2,
            ),
            (None, Some(Lookup::Found(_))) => (tr!("Works on this box"), 1),
        }
    }

    /// What a page says while a job is under way: its status, its
    /// progress, and whether the bar sweeps.
    fn job_status(&self, id: &str) -> Option<(String, f32, bool)> {
        let j = self.job.clone()?;
        if j.id == id {
            // Under way with nothing to measure: the bar sweeps.
            let busy = j.what == Do::Remove || j.converting || j.number.is_none();
            let status = match j.what {
                Do::Remove => tr!("Removing…"),
                _ if j.waiting => tr!("Looking for its latest release…"),
                _ if j.converting => tr!("Installing…"),
                _ if j.number.is_none() => tr!("Asking the system…"),
                _ => tr!("Downloading  ·  {} of {}", size(j.done), size(j.total)),
            };
            let progress = if j.what == Do::Remove {
                -1.0
            } else {
                self.progress(id)
            };
            Some((status, progress, busy))
        } else {
            Some((tr!("Wait until the other app is installed"), -1.0, false))
        }
    }

    /// A page's buttons; `offered` is the size of the release, in bytes.
    fn buttons(&self, icons: &Icons, offered: u64) -> Vec<ButtonData> {
        self
            .actions()
            .iter()
            .map(|d| match d {
                Do::Install => ButtonData {
                    label: tr!("Install").into(),
                    value: size(offered).into(),
                    icon: icons.get_download(),
                    danger: false,
                },
                Do::Update => ButtonData {
                    label: tr!("Update").into(),
                    value: size(offered).into(),
                    icon: icons.get_restart(),
                    danger: false,
                },
                Do::Open => ButtonData {
                    label: tr!("Open").into(),
                    icon: icons.get_play(),
                    ..Default::default()
                },
                // An icon alone, in red: it asks before uninstalling.
                Do::Uninstall => ButtonData {
                    icon: icons.get_trash(),
                    danger: true,
                    ..Default::default()
                },
                Do::Remove => ButtonData::default(),
            })
            .collect()
    }
}
