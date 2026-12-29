//! Installing a version: the checks, the download into `tmp/`, the move
//! into place and the database's record of it.

use super::{
    sanitize, Converter, Installed, Store, BANNER, ICON, MANIFEST, OCI_MANIFEST, PAYLOAD, SIGNATURE,
};
use crate::db::{self, AppRecord, VersionRecord};
use crate::head::{self, Head};
use crate::{fsx, Error};
use std::path::Path;
use matte_app_manifest as am;
use matte_app_trust::{self as trust, PublicKey};
use matte_oci::Source;

impl Store {
    /// Install or update from `src` for `installer` (the app that asked),
    /// checked with `keys` (the repository's keys for an id). An app
    /// another installer installed is refused (decision 0060). `progress`
    /// gets (downloaded, total).
    pub fn install(
        &mut self,
        installer: &str,
        src: &mut dyn Source,
        keys: &dyn Fn(&str) -> Result<Vec<PublicKey>, trust::Error>,
        converter: &dyn Converter,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Installed, Error> {
        let head = head::fetch(src, keys)?;
        let m = &head.manifest;
        let id = sanitize(&m.id)?.to_string();
        self.check_installable(installer, &id, m)?;
        let from = self.db.apps.get(&id).map(|a| a.current.clone());
        if let Some(unchanged) = self.check_version(&id, from.as_ref(), &head)? {
            return Ok(unchanged);
        }

        // Download and convert in a folder of its own under tmp/.
        let work = self.root.join("tmp").join(format!("{id}-{}", m.version));
        if work.exists() {
            std::fs::remove_dir_all(&work)?;
        }
        std::fs::create_dir_all(&work)?;
        let r = self.build_version(src, &head, converter, &work, progress);
        let verity = match r {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_dir_all(&work);
                return Err(e);
            }
        };

        // Into place.
        let app = self.app_dir(&id);
        std::fs::create_dir_all(app.join("versions"))?;
        let vdir = self.version_dir(&id, &m.version);
        if vdir.exists() {
            // A version left by an earlier attempt, not current.
            std::fs::remove_dir_all(&vdir)?;
        }
        std::fs::rename(&work, &vdir)?;
        db::sync_dir(&app.join("versions"))?;
        let uid = self.db.uid(&id)?;
        self.prepare_private_dirs(&id, uid)?;
        self.swap_current(&id, &m.version)?;

        self.record_install(installer, &*src, &id, &head, verity, from.as_ref())?;
        Ok(match from {
            Some(f) => Installed::Updated {
                id,
                from: f,
                to: m.version.clone(),
            },
            None => Installed::New {
                id,
                version: m.version.clone(),
            },
        })
    }

    /// What refuses an app whatever its version: a system app's id,
    /// another architecture, another installer's app.
    fn check_installable(&self, installer: &str, id: &str, m: &am::Manifest) -> Result<(), Error> {
        if self.policy.reserved_ids.iter().any(|r| r == id) {
            return Err(Error::State(format!("{id} is a system app's id")));
        }
        head::check_arch(m)?;
        if let Some(rec) = self.db.apps.get(id) {
            if rec.installer() != installer {
                return Err(Error::Owner(id.to_string(), rec.installer().to_string()));
            }
        }
        Ok(())
    }

    /// An installed version: the same one again is `Unchanged` (if it is
    /// the same artifact), an older one is refused.
    fn check_version(
        &self,
        id: &str,
        from: Option<&String>,
        head: &Head,
    ) -> Result<Option<Installed>, Error> {
        let m = &head.manifest;
        if let (Some(f), Some(rec)) = (from, self.db.apps.get(id)) {
            let cur = am::parse_version(f).unwrap_or_default();
            let new = m.version_numbers();
            if new == cur {
                let same = rec
                    .versions
                    .get(f)
                    .is_some_and(|v| trust::digest_eq(&v.digest, &head.oci_manifest.digest));
                return if same {
                    Ok(Some(Installed::Unchanged {
                        id: id.to_string(),
                        version: m.version.clone(),
                    }))
                } else {
                    Err(Error::State(format!(
                        "{id} {} is installed with other content: a release must change its version",
                        m.version
                    )))
                };
            }
            if new < cur {
                return Err(Error::State(format!(
                    "{id} {} is older than the installed {f}",
                    m.version
                )));
            }
        }
        Ok(None)
    }

    /// The new version in the database, the one before it kept to go back
    /// to.
    fn record_install(
        &mut self,
        installer: &str,
        src: &dyn Source,
        id: &str,
        head: &Head,
        verity: Option<String>,
        from: Option<&String>,
    ) -> Result<(), Error> {
        let m = &head.manifest;
        let rec = self.db.apps.entry(id.to_string()).or_insert_with(|| AppRecord {
            source: String::new(),
            repository: None,
            installed_by: None,
            versions: Default::default(),
            current: m.version.clone(),
            previous: None,
            unproven: false,
        });
        rec.source = src.describe();
        rec.installed_by = Some(installer.to_string());
        rec.versions.insert(
            m.version.clone(),
            VersionRecord {
                digest: head.oci_manifest.digest.clone(),
                verity,
                installed_at: db::now(),
            },
        );
        // An update keeps one version to go back to; an older previous
        // (an update of an update not yet launched) goes.
        if let Some(old_prev) = rec.previous.take() {
            if Some(&old_prev) != from {
                rec.versions.remove(&old_prev);
                let _ = std::fs::remove_dir_all(
                    self.root
                        .join("apps")
                        .join(id)
                        .join("versions")
                        .join(&old_prev),
                );
            }
        }
        rec.previous = from.cloned();
        rec.current = m.version.clone();
        rec.unproven = from.is_some();
        self.save()?;
        Ok(())
    }

    /// Download, convert, enable fs-verity and write the head files into
    /// `work`. Returns the fs-verity digest.
    fn build_version(
        &self,
        src: &mut dyn Source,
        head: &Head,
        converter: &dyn Converter,
        work: &Path,
        progress: &mut dyn FnMut(u64, u64),
    ) -> Result<Option<String>, Error> {
        // 5. The payload, its digest checked as it streams, on disk (not in
        // memory, unlike the old App Store).
        let blob_path = work.join("payload.blob");
        {
            let f = std::fs::File::create(&blob_path)?;
            let mut w = Progress {
                inner: std::io::BufWriter::new(f),
                done: 0,
                total: head.payload.size,
                cb: progress,
            };
            src.blob_to(&head.payload.digest, head.payload.size, &mut w)
                .map_err(Error::Oci)?;
            use std::io::Write;
            w.inner.flush()?;
        }
        // Its pictures: signed like the rest, PNGs, kept as they are (the
        // shell and Settings decode them, bounded).
        type Check = fn(&[u8]) -> Result<(), String>;
        for (layer, name, check) in [
            (&head.icon, ICON, am::check_icon as Check),
            (&head.banner, BANNER, am::check_banner),
        ] {
            let Some(l) = layer else { continue };
            let bytes = src
                .blob(&l.digest, l.size, am::MAX_PICTURE_BYTES)
                .map_err(Error::Oci)?;
            check(&bytes).map_err(Error::Artifact)?;
            let p = work.join(name);
            std::fs::write(&p, &bytes)?;
            std::fs::File::open(&p)?.sync_all()?;
        }
        let image = work.join(PAYLOAD);
        converter.convert(&blob_path, &image)?;
        std::fs::remove_file(&blob_path)?;
        std::fs::File::open(&image)?.sync_all()?;
        let verity = match fsx::enable_verity(&image).and_then(|_| fsx::measure_verity(&image)) {
            Ok(d) => Some(d),
            Err(e) if self.policy.require_verity => {
                return Err(Error::Io(format!(
                    "fs-verity can't be turned on for the app ({e}): the data partition needs the ext4 verity feature (decision 0038)"
                )))
            }
            Err(e) => {
                log::warn!("no fs-verity ({e}); allowed by policy");
                None
            }
        };
        let sig =
            serde_json::to_vec_pretty(&head.signature).map_err(|e| Error::Io(e.to_string()))?;
        for (name, bytes) in [
            (OCI_MANIFEST, &head.oci_manifest.bytes[..]),
            (SIGNATURE, &sig[..]),
            (MANIFEST, &head.config[..]),
        ] {
            let p = work.join(name);
            std::fs::write(&p, bytes)?;
            std::fs::File::open(&p)?.sync_all()?;
        }
        db::sync_dir(work)?;
        Ok(verity)
    }

    fn prepare_private_dirs(&self, id: &str, uid: u32) -> Result<(), Error> {
        use std::os::unix::fs::PermissionsExt;
        for (name, quota) in [
            ("data", self.policy.data_quota),
            ("cache", self.policy.cache_quota),
        ] {
            let d = self.app_dir(id).join(name);
            if !d.exists() {
                std::fs::create_dir(&d)?;
            }
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
            if self.policy.as_root {
                std::os::unix::fs::chown(&d, Some(uid), Some(uid))?;
                // Without the ext4 features the app runs without a limit.
                if let Err(e) =
                    fsx::set_project(&d, uid).and_then(|_| fsx::set_project_limit(&d, uid, quota))
                {
                    log::warn!("{id}: no quota on {name} ({e})");
                }
            }
        }
        Ok(())
    }
}

struct Progress<'a, W> {
    inner: W,
    done: u64,
    total: u64,
    cb: &'a mut dyn FnMut(u64, u64),
}

impl<W: std::io::Write> std::io::Write for Progress<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        let before = self.done * 20 / self.total.max(1);
        self.done += n as u64;
        // Every 5 %.
        if self.done * 20 / self.total.max(1) != before || self.done == self.total {
            (self.cb)(self.done, self.total);
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
