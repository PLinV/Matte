//! An app's latest release: looked up from the system, kept in
//! `releases.json` and looked up ahead of the viewer, one at a time.

use crate::repo::{Source, StoreApp};
use crate::{
    later, repo, spawn, write_json, Found, Item, KeptRelease, Lookup, Store, RELEASES_FRESH,
};
use matte_api::{apps, CallError};

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The latest release of `oci`, from the system: what its `latest` tag
/// points to, signature checked with its repository's keys, payload not
/// downloaded. It must be app `id`'s, for this box.
fn oci_latest(oci: &str, id: &str) -> Lookup {
    let reference = format!("{oci}:{}", repo::OCI_TAG);
    let r: apps::InspectReply = match apps::call(apps::INSPECT, &apps::Reference { reference }) {
        Ok(r) => r,
        Err(CallError::Remote(f)) if f.error == apps::ERROR_NOT_FOR_THIS_BOX => {
            return Lookup::OtherBox
        }
        Err(e) => return Lookup::Failed(apps::reason(&e)),
    };
    let m = match matte_app_manifest::parse(r.manifest.as_bytes()) {
        Ok(m) => m,
        Err(e) => return Lookup::Failed(e.to_string()),
    };
    if m.id != id {
        return Lookup::Failed(tr!("it is {}, not {}", m.id, id));
    }
    Lookup::Found(Found {
        version: m.version.clone(),
        size: r.payload_size.max(0) as u64,
        reference: format!("{oci}@{}", r.digest),
        permissions: m
            .permissions
            .iter()
            .filter(|p| !p.implicit())
            .map(|p| p.name().to_string())
            .collect(),
    })
}

impl Store {
    /// The releases found, for the next time the store opens.
    fn save_releases(&self) {
        let kept: Vec<KeptRelease> = self
            .releases
            .iter()
            .filter_map(|(k, l)| match l {
                Lookup::Found(f) => Some(KeptRelease {
                    location: k.0.clone(),
                    id: k.1.clone(),
                    checked: self.checked.get(k).copied().unwrap_or(0),
                    found: f.clone(),
                }),
                _ => None,
            })
            .collect();
        write_json(&self.data().join("releases.json"), &kept);
    }

    /// A lookup ended: the install waiting for it goes on, or says why it
    /// can't.
    pub(super) fn release_known(&mut self, key: &(String, String)) {
        let Some(job) = self
            .job
            .clone()
            .filter(|j| j.waiting && j.id == key.1 && j.location.as_ref() == Some(&key.0))
        else {
            return;
        };
        match self.releases.get(key).cloned() {
            Some(Lookup::Found(r)) => {
                self.ask_system(job.what, job.id, job.location, job.name, Some(r));
            }
            Some(Lookup::OtherBox) => self.done(&key.1, Err(tr!("it isn't made for this box"))),
            Some(Lookup::Failed(e)) => self.done(&key.1, Err(e)),
            _ => {}
        }
    }

    /// The next release to look up ahead of the viewer, once the last one
    /// is done: one at a time, so the system isn't asked for every app at
    /// once.
    pub(super) fn prefetch_next(&mut self) {
        if self.prefetching.is_some() {
            return;
        }
        while let Some((loc, a)) = self.prefetch.pop_front() {
            let key = (loc.clone(), a.id.clone());
            if self.fresh(&loc, &a.id) || self.looking.contains(&key) {
                continue;
            }
            self.prefetching = Some(key);
            self.look_up(&loc, &a);
            return;
        }
    }

    /// The card focused on the grid: its release first, as it is the one
    /// likely opened next.
    pub(super) fn prefetch_focused(&mut self) {
        if let Some(Item::App(loc, a)) = self.items().get(self.focus).cloned() {
            if !self.fresh(&loc, &a.id) {
                self.look_up(&loc, &a);
            }
        }
    }

    /// Whether `id`'s latest release from `location` was found, or found to
    /// be for other boxes, less than `RELEASES_FRESH` ago.
    pub(super) fn fresh(&self, location: &str, id: &str) -> bool {
        let key = (location.to_string(), id.to_string());
        self.releases.get(&key).is_some_and(Lookup::known)
            && self
                .checked
                .get(&key)
                .is_some_and(|t| now().saturating_sub(*t) < RELEASES_FRESH.as_secs())
    }

    /// Look for app `a`'s latest release.
    pub(super) fn look_up(&mut self, location: &str, a: &StoreApp) {
        if matches!(a.source, Source::Unavailable(_)) {
            return; // nothing to look up: it can't be installed
        }
        let key = (location.to_string(), a.id.clone());
        if !self.looking.insert(key.clone()) {
            return;
        }
        // What was found before stays shown while it is checked again.
        if !self.releases.get(&key).is_some_and(Lookup::known) {
            self.releases.insert(key.clone(), Lookup::Looking);
        }
        log::info!("store: looking up {} from {}", a.id, a.source.place());
        if matte_app::headless() {
            return; // never the network without a shell
        }
        let a = a.clone();
        spawn("lookup", move || {
            let r = match &a.source {
                Source::Oci(oci) => oci_latest(oci, &a.id),
                Source::Unavailable(why) => Lookup::Failed(why.clone()),
            };
            match &r {
                Lookup::Found(r) => log::info!("store: {}: latest release {}", a.id, r.version),
                Lookup::Failed(e) => log::warn!("store: {}: {e}", a.id),
                _ => log::info!("store: {}: not for this box", a.id),
            }
            later(move |s| {
                s.looking.remove(&key);
                match r {
                    // Offline, say: what was found before still holds.
                    Lookup::Failed(_) if s.releases.get(&key).is_some_and(Lookup::known) => {}
                    Lookup::Failed(_) => {
                        s.releases.insert(key.clone(), r);
                    }
                    r => {
                        s.checked.insert(key.clone(), now());
                        s.releases.insert(key.clone(), r);
                        s.save_releases();
                    }
                }
                s.release_known(&key);
                if s.prefetching.as_ref() == Some(&key) {
                    s.prefetching = None;
                    s.prefetch_next();
                }
            });
        });
    }

    pub(super) fn release(&self, location: &str, id: &str) -> Option<&Lookup> {
        self.releases.get(&(location.to_string(), id.to_string()))
    }

    pub(super) fn found(&self, location: &str, id: &str) -> Option<&Found> {
        match self.release(location, id) {
            Some(Lookup::Found(r)) => Some(r),
            _ => None,
        }
    }
}
