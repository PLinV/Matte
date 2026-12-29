//! Fetching OCI artifacts (decision 0035), from a registry ([`Registry`])
//! or an OCI image layout on disk ([`Layout`]: tests, and apps carried on a
//! USB stick).
//!
//! Every byte that comes out has been checked against the digest asked
//! for; the digest of a manifest is computed here from the bytes, never
//! taken from the server. Sizes are bounded before anything is kept in
//! memory.

mod layout;
mod registry;
/// A registry for tests (other crates' tests use it too).
#[doc(hidden)]
pub mod testing;

pub use layout::Layout;
pub use registry::{for_this_box, Registry};

/// The annotation of an index entry that names the board a system image
/// is for (decision 0054).
pub const BOARD_ANNOTATION: &str = "dev.mattetv.board";

use sha2::{Digest, Sha256};
use std::fmt;
use std::io::Write;

pub const OCI_MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
pub const OCI_INDEX: &str = "application/vnd.oci.image.index.v1+json";

/// The largest manifest read (the OCI spec suggests 4 MiB; an app's is a
/// few hundred bytes).
pub const MAX_MANIFEST_BYTES: usize = 256 * 1024;

#[derive(Debug)]
pub enum Error {
    /// The reference can't be read.
    Reference(String),
    /// Not there (404, or not in the layout).
    NotFound(String),
    /// There, but only for other boxes (another architecture or board).
    OtherBox(String),
    /// Bytes that aren't the digest or size they should be.
    Digest(String),
    TooLarge(String),
    /// The registry, the network or the disk.
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Reference(e) => write!(f, "bad reference: {e}"),
            Error::NotFound(e) => write!(f, "not found: {e}"),
            Error::OtherBox(e) => write!(f, "{e}"),
            Error::Digest(e) => write!(f, "content doesn't match its digest: {e}"),
            Error::TooLarge(e) => write!(f, "too large: {e}"),
            Error::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

/// `sha256:<hex>`.
pub fn digest(bytes: &[u8]) -> String {
    format!("sha256:{}", hex(&Sha256::digest(bytes)))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Only `sha256:` and 64 lowercase hex digits: digests go into paths and
/// tags.
pub fn valid_digest(d: &str) -> bool {
    d.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
}

/// The cosign fallback tag of a signature: `sha256-<hex>.sig`.
pub fn signature_tag(manifest_digest: &str) -> String {
    format!("{}.sig", manifest_digest.replacen(':', "-", 1))
}

/// A manifest as fetched: its exact bytes and their digest.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub bytes: Vec<u8>,
    pub digest: String,
}

/// Where an app comes from. Each call checks what it returns.
pub trait Source {
    /// The artifact's OCI manifest. If the reference pins a digest, the
    /// bytes must have it.
    fn manifest(&mut self) -> Result<Fetched, Error>;
    /// Another manifest of the same repository, by digest.
    fn manifest_by_digest(&mut self, digest: &str) -> Result<Fetched, Error>;
    /// A manifest of the same repository by tag, `None` if there's none.
    fn manifest_by_tag(&mut self, tag: &str) -> Result<Option<Fetched>, Error>;
    /// Digests of manifests whose `subject` is `digest`, of this artifact
    /// type. `None` or empty when the source has no referrers API: callers
    /// then try the cosign tag (`signature_tag`) as well.
    fn referrers(
        &mut self,
        digest: &str,
        artifact_type: &str,
    ) -> Result<Option<Vec<String>>, Error>;
    /// A blob of known size, into `out`, checked as it streams. `out` must
    /// be thrown away on error.
    fn blob_to(&mut self, digest: &str, size: u64, out: &mut dyn Write) -> Result<(), Error>;
    /// A small blob into memory.
    fn blob(&mut self, digest: &str, size: u64, max: u64) -> Result<Vec<u8>, Error> {
        if size > max {
            return Err(Error::TooLarge(format!("{digest}: {size} bytes")));
        }
        let mut v = Vec::with_capacity(size as usize);
        self.blob_to(digest, size, &mut v)?;
        Ok(v)
    }
    /// Take an index's manifest for this board too, not only for this
    /// architecture (system images, decision 0054).
    fn set_board(&mut self, _board: &str) {}
    /// The repository's tags.
    fn tags(&mut self) -> Result<Vec<String>, Error> {
        Err(Error::NotFound(format!("tags of {}", self.describe())))
    }
    /// Where it comes from, for messages.
    fn describe(&self) -> String;
}

/// Open a source: `oci:<dir>[:<tag>]` is an OCI image layout, anything else
/// a registry reference (`ghcr.io/owner/app:1.0`, `...@sha256:...`).
/// `insecure` allows plain HTTP for these registry hosts (local test
/// registries).
pub fn open(reference: &str, insecure: &[String]) -> Result<Box<dyn Source>, Error> {
    open_with(reference, insecure, None)
}

/// A user name and a password or token for a registry (issue #103).
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub username: String,
    pub secret: String,
}

impl std::fmt::Debug for Login {
    // Never the secret, in logs or panics.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Login({}, ***)", self.username)
    }
}

/// The registry host a reference points to ("ghcr.io"), or None for a
/// layout on disk.
pub fn registry_host(reference: &str) -> Option<String> {
    if reference.starts_with("oci:") {
        return None;
    }
    reference
        .parse::<oci_client::Reference>()
        .ok()
        .map(|r| r.registry().to_string())
}

/// [`open`], signed in to the registry with `login` when given.
pub fn open_with(
    reference: &str,
    insecure: &[String],
    login: Option<&Login>,
) -> Result<Box<dyn Source>, Error> {
    if let Some(rest) = reference.strip_prefix("oci:") {
        let (dir, tag) = match rest.rsplit_once(':') {
            Some((d, t)) if !t.contains('/') => (d, t),
            _ => (rest, "latest"),
        };
        return Ok(Box::new(Layout::open(dir.as_ref(), tag)?));
    }
    Ok(Box::new(Registry::with_login(reference, insecure, login)?))
}

/// Writes into `out` while hashing and counting, then checks both.
pub(crate) struct Checked<'a> {
    out: &'a mut dyn Write,
    hasher: Sha256,
    written: u64,
    size: u64,
    digest: &'a str,
}

impl<'a> Checked<'a> {
    pub fn new(out: &'a mut dyn Write, digest: &'a str, size: u64) -> Result<Self, Error> {
        if !valid_digest(digest) {
            return Err(Error::Digest(format!("unsupported digest {digest:?}")));
        }
        Ok(Self {
            out,
            hasher: Sha256::new(),
            written: 0,
            size,
            digest,
        })
    }

    pub fn write(&mut self, chunk: &[u8]) -> Result<(), Error> {
        self.written += chunk.len() as u64;
        if self.written > self.size {
            return Err(Error::Digest(format!(
                "{}: more than {} bytes",
                self.digest, self.size
            )));
        }
        self.hasher.update(chunk);
        self.out.write_all(chunk)?;
        Ok(())
    }

    pub fn finish(self) -> Result<(), Error> {
        if self.written != self.size {
            return Err(Error::Digest(format!(
                "{}: {} bytes, not {}",
                self.digest, self.written, self.size
            )));
        }
        let got = format!("sha256:{}", hex(&self.hasher.finalize()));
        if got != self.digest {
            return Err(Error::Digest(format!("{} is {got}", self.digest)));
        }
        Ok(())
    }
}

/// Check a manifest's bytes against an expected digest, if one is pinned.
pub(crate) fn fetched(bytes: Vec<u8>, expect: Option<&str>) -> Result<Fetched, Error> {
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(Error::TooLarge(format!(
            "a manifest of {} bytes",
            bytes.len()
        )));
    }
    let d = digest(&bytes);
    if let Some(e) = expect {
        if e != d {
            return Err(Error::Digest(format!("manifest {e} is {d}")));
        }
    }
    Ok(Fetched { bytes, digest: d })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_writes() {
        let data = b"hello";
        let d = digest(data);
        let mut out = Vec::new();
        let mut c = Checked::new(&mut out, &d, 5).unwrap();
        c.write(data).unwrap();
        c.finish().unwrap();
        assert_eq!(out, data);

        let mut out = Vec::new();
        let mut c = Checked::new(&mut out, &d, 4).unwrap();
        assert!(c.write(data).is_err());

        let mut out = Vec::new();
        let mut c = Checked::new(&mut out, &d, 6).unwrap();
        c.write(data).unwrap();
        assert!(c.finish().is_err());

        let mut out = Vec::new();
        let other = digest(b"other");
        let mut c = Checked::new(&mut out, &other, 5).unwrap();
        c.write(data).unwrap();
        assert!(c.finish().is_err());
        assert!(Checked::new(&mut out, "sha512:00", 1).is_err());
        assert!(Checked::new(&mut out, "sha256:../../x", 1).is_err());
    }

    #[test]
    fn tags() {
        assert_eq!(signature_tag("sha256:ab"), "sha256-ab.sig");
    }
}
