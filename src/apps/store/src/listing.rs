//! What the store lists: the installed apps, the grid's cards and an
//! app's buttons.

use crate::repo::{Source, StoreApp};
use crate::{repo, search, too_old, Do, Item, Lookup, Repository, Screen, Store};
use matte_app::{AppInfo, AppSource};

impl Store {
    /// An app as the system has it, if it does.
    pub(super) fn installed(&self, id: &str) -> Option<&AppInfo> {
        self.installed
            .as_ref()?
            .iter()
            .find(|a| a.id == id && a.error.is_none())
    }

    /// The installed app `id` is the one of repository `location`: it came
    /// from there, or the store doesn't know (installed with
    /// `matte-appctl`) and that repository adopts it.
    pub(super) fn from(&self, id: &str, location: &str) -> bool {
        self.origin.get(id).is_none_or(|o| o == location)
    }

    pub(super) fn repo(&self, location: &str) -> Option<&Repository> {
        self.repos.iter().find(|r| r.location == location)
    }

    pub(super) fn store_app(&self, location: &str, id: &str) -> Option<StoreApp> {
        self.repo(location)?
            .index
            .as_ref()?
            .apps
            .iter()
            .find(|a| a.id == id)
            .cloned()
    }

    /// The cards, in order. Searching: the apps of every repository that
    /// match, the best first, and nothing else.
    pub(super) fn items(&self) -> Vec<Item> {
        let terms = search::terms(&self.query);
        if !terms.is_empty() {
            let mut found: Vec<(u8, Item)> = self
                .repos
                .iter()
                .flat_map(|r| {
                    let name = r.name();
                    let terms = &terms;
                    r.index.iter().flat_map(|i| &i.apps).filter_map(move |a| {
                        search::rank(a, &name, terms)
                            .map(|n| (n, Item::App(r.location.clone(), a.clone())))
                    })
                })
                .collect();
            // Stable: repositories and their apps keep their order.
            found.sort_by_key(|(n, _)| *n);
            return found.into_iter().map(|(_, i)| i).collect();
        }
        let mut items = Vec::new();
        for r in &self.repos {
            for a in r.index.iter().flat_map(|i| &i.apps) {
                items.push(Item::App(r.location.clone(), a.clone()));
            }
        }
        // Installed from a repository that doesn't list it (any more).
        let mut unlisted: Vec<&String> = self
            .origin
            .iter()
            .filter(|(id, loc)| {
                self.installed(id).is_some()
                    && self.store_app(loc, id).is_none()
                    && self.repo(loc).is_none_or(|r| r.index.is_some())
            })
            .map(|(id, _)| id)
            .collect();
        unlisted.sort();
        items.extend(unlisted.into_iter().cloned().map(Item::Unlisted));
        items
    }

    /// What a page's buttons do, in order.
    /// An app without an icon isn't opened from here either.
    pub(super) fn actions(&self) -> Vec<Do> {
        let mut actions = self.page_actions();
        if let Screen::App(_, id) | Screen::Unlisted(id) = &self.screen {
            if self.installed(id).is_some_and(|i| !i.launcher) {
                actions.retain(|a| !matches!(a, Do::Open));
            }
        }
        actions
    }

    fn page_actions(&self) -> Vec<Do> {
        if self.installed.is_none() || self.job.is_some() {
            return vec![];
        }
        match &self.screen {
            Screen::App(loc, id) => {
                let Some(a) = self.store_app(loc, id) else {
                    return vec![];
                };
                let release = self.found(loc, id);
                match self.installed(id) {
                    Some(i) if i.source == AppSource::System => vec![Do::Open],
                    Some(_) if !self.from(id, loc) => vec![Do::Open],
                    Some(i) if release.is_some_and(|r| repo::older(&i.version, &r.version)) => {
                        vec![Do::Open, Do::Update, Do::Uninstall]
                    }
                    Some(_) => vec![Do::Open, Do::Uninstall],
                    None if a
                        .min_os
                        .as_deref()
                        .is_some_and(too_old) =>
                    {
                        vec![]
                    }
                    // Its page says why instead.
                    None if matches!(a.source, Source::Unavailable(_)) => vec![],
                    None if matches!(self.release(loc, id), Some(Lookup::OtherBox)) => vec![],
                    // Its release not known yet: Install looks it up first.
                    None => vec![Do::Install],
                }
            }
            Screen::Unlisted(id) if self.installed(id).is_some() => vec![Do::Open, Do::Uninstall],
            _ => vec![],
        }
    }

    pub(super) fn clamp(&mut self) {
        self.focus = self.focus.min(self.items().len().saturating_sub(1));
        self.button = self.button.min(self.actions().len().saturating_sub(1));
        self.row = self.row.min(self.repos.len() + self.accounts.len() + 1);
    }
}
