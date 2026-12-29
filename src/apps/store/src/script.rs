//! The store's own steps for headless runs (screenshots and tests).

use crate::{repo, Do, Found, Job, Lookup, Store};
use matte_app::{AppInfo, AppSource};

/// An installed app, as the shell would describe it (headless runs).
fn info(id: &str, version: &str) -> AppInfo {
    AppInfo {
        id: id.into(),
        name: id.into(),
        version: version.into(),
        source: AppSource::Sandboxed,
        dir: format!("{}/{id}", matte_api::appd::APPS_DIR),
        icon: None,
        launcher: true,
        uris: vec![],
        default_for: vec![],
        running: false,
        channels: 0,
        live_tv: false,
        live_channels: 0,
        error: None,
    }
}

impl Store {
    /// Steps of its own for headless runs (screenshots and tests, without a
    /// shell or the network): `index:<file>` (the first repository's file),
    /// `installed:<id>@<version>`, `release:<id>@<version>` (its latest
    /// release, from the first repository), `oci-release:<id>@<version>`
    /// (the same, a signed OCI artifact), `other-box:<id>` (published for
    /// other boxes only), `busy:<id>@<percent>`,
    /// `typed:<text>` (a repository typed in), `search:<text>` (typed in
    /// the search bar, `+` for a space).
    pub(super) fn script_step(&mut self, step: &str) -> bool {
        let (kind, arg) = step.split_once(':').unwrap_or((step, ""));
        let at = |arg: &str| -> (String, String) {
            let (a, b) = arg.split_once('@').unwrap_or((arg, "1"));
            (a.into(), b.into())
        };
        match kind {
            "index" => {
                let Ok(text) = std::fs::read_to_string(arg) else {
                    return false;
                };
                let Some(r) = self.repos.first_mut() else {
                    return false;
                };
                let url = r.url.clone().unwrap_or_default();
                match repo::parse(&url, &text, &self.system) {
                    Ok(i) => r.index = Some(i),
                    Err(e) => r.error = Some(e),
                }
            }
            "installed" => {
                let (id, version) = at(arg);
                let mut apps = self.installed.clone().unwrap_or_default();
                apps.push(info(&id, &version));
                self.installed = Some(apps);
            }
            "release" | "oci-release" => {
                let (id, version) = at(arg);
                let Some(loc) = self.repos.first().map(|r| r.location.clone()) else {
                    return false;
                };
                let found = Found {
                    version,
                    size: 1_840_000,
                    reference: format!("ghcr.io/o/{id}@sha256:{}", "0".repeat(64)),
                    permissions: vec!["network".into()],
                };
                let key = (loc, id);
                self.releases.insert(key.clone(), Lookup::Found(found));
                self.release_known(&key);
            }
            "other-box" => {
                let Some(loc) = self.repos.first().map(|r| r.location.clone()) else {
                    return false;
                };
                let key = (loc, arg.to_string());
                self.releases.insert(key.clone(), Lookup::OtherBox);
                self.release_known(&key);
            }
            "busy" => {
                let (id, pct) = at(arg);
                self.job = Some(Job {
                    id: id.clone(),
                    what: Do::Install,
                    done: pct.parse().unwrap_or(0),
                    total: 100,
                    number: None,
                    converting: false,
                    waiting: false,
                    location: None,
                    name: id,
                });
            }
            "typed" => self.add_repo(arg),
            "search" => self.search(&arg.replace('+', " ")),
            // The repositories being read for the first time.
            "loading" => {
                for r in &mut self.repos {
                    r.loading = true;
                }
            }
            _ => return false,
        }
        true
    }
}
