//! A registry, through `oci-client` (the distribution protocol and its
//! token auth): anonymous, or signed in with a [`Login`] for a private
//! registry (issue #103). One current-thread runtime per [`Registry`], so
//! callers stay blocking.

use super::*;
use futures_util::StreamExt;
use oci_client::client::{ClientConfig, ClientProtocol};
use oci_client::secrets::RegistryAuth;
use oci_client::{Client, Reference};
use std::time::Duration;

/// OCI image manifests, and OCI indexes of them (an app built for several
/// architectures): the index's manifest for this box is what is
/// returned. Docker schema 2 is not an artifact.
const ACCEPT: &[&str] = &[OCI_MANIFEST, OCI_INDEX];

pub struct Registry {
    reference: Reference,
    client: Client,
    auth: RegistryAuth,
    rt: tokio::runtime::Runtime,
    /// Take an index's manifest for this board (`dev.mattetv.board`), not
    /// just this architecture: system updates (decision 0054).
    board: Option<String>,
}

impl Registry {
    pub fn new(reference: &str, insecure: &[String]) -> Result<Self, Error> {
        Self::with_login(reference, insecure, None)
    }

    /// The same, signed in to the registry with `login` (its user name and
    /// password or token: HTTP basic, exchanged for the registry's token).
    pub fn with_login(
        reference: &str,
        insecure: &[String],
        login: Option<&Login>,
    ) -> Result<Self, Error> {
        let reference: Reference = reference
            .parse()
            .map_err(|e: oci_client::ParseError| Error::Reference(e.to_string()))?;
        if let Some(d) = reference.digest() {
            if !valid_digest(d) {
                return Err(Error::Reference(format!("unsupported digest {d}")));
            }
        }
        let config = ClientConfig {
            protocol: ClientProtocol::HttpsExcept(insecure.to_vec()),
            connect_timeout: Some(Duration::from_secs(10)),
            read_timeout: Some(Duration::from_secs(30)),
            max_concurrent_download: 1,
            ..Default::default()
        };
        // rustls has no crypto of its own here (Cargo.toml): ring, for the
        // whole process. An error means a provider is already installed.
        // (Deprecated since rustls 0.23.48 for having no post-quantum key
        // exchange, like the system's other TLS client, ureq in matte-http.)
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        // Not Client::new: it falls back to a default client, which panics
        // when it can't be built either. (Roots: the system's CA bundle,
        // ca-certificates in the image.)
        let client =
            Client::try_from(config).map_err(|e| Error::Io(format!("registry client: {e}")))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let auth = match login {
            Some(l) => RegistryAuth::Basic(l.username.clone(), l.secret.clone()),
            None => RegistryAuth::Anonymous,
        };
        Ok(Self {
            reference,
            client,
            auth,
            rt,
            board: None,
        })
    }

    fn at_digest(&self, digest: &str) -> Reference {
        Reference::with_digest(
            self.reference.registry().to_string(),
            self.reference.repository().to_string(),
            digest.to_string(),
        )
    }

    fn at_tag(&self, tag: &str) -> Reference {
        Reference::with_tag(
            self.reference.registry().to_string(),
            self.reference.repository().to_string(),
            tag.to_string(),
        )
    }

    /// The manifest at `r`; if it is an index, its manifest for this box's
    /// architecture, checked against the digest the index gives. The
    /// returned digest is that manifest's: the one signatures are for.
    fn pull(&self, r: &Reference, expect: Option<&str>) -> Result<Fetched, Error> {
        let f = self.pull_raw(r, expect)?;
        let Some(digest) = for_this_box(&f.bytes, std::env::consts::ARCH, self.board.as_deref())?
        else {
            return Ok(f);
        };
        let m = self.pull_raw(&self.at_digest(&digest), Some(&digest))?;
        if is_index(&m.bytes) {
            return Err(Error::NotFound(format!("{digest} is an index in an index")));
        }
        Ok(m)
    }

    fn pull_raw(&self, r: &Reference, expect: Option<&str>) -> Result<Fetched, Error> {
        let (bytes, _server_digest) = self
            .rt
            .block_on(self.client.pull_manifest_raw(r, &self.auth, ACCEPT))
            .map_err(map_err)?;
        fetched(bytes.to_vec(), expect)
    }
}

fn is_index(bytes: &[u8]) -> bool {
    serde_json::from_slice::<serde_json::Value>(bytes).is_ok_and(|v| v["mediaType"] == OCI_INDEX)
}

/// If `bytes` is an OCI index, the digest of its manifest for `arch`
/// (Rust's name: x86_64, aarch64) on Linux, and for `board` when given (its
/// `dev.mattetv.board` annotation: intel, amd and nvidia are all amd64);
/// `None` if it isn't an index.
pub fn for_this_box(bytes: &[u8], arch: &str, board: Option<&str>) -> Result<Option<String>, Error> {
    if !is_index(bytes) {
        return Ok(None);
    }
    // The OCI platform names (GOARCH).
    let platform = match arch {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    let v: serde_json::Value = serde_json::from_slice(bytes).unwrap_or_default();
    v["manifests"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|m| {
            m["mediaType"] == OCI_MANIFEST
                && m["platform"]["architecture"] == platform
                && m["platform"]["os"] == "linux"
                && board.is_none_or(|b| m["annotations"][BOARD_ANNOTATION] == b)
        })
        .and_then(|m| m["digest"].as_str())
        .filter(|d| valid_digest(d))
        .map(|d| Some(d.to_string()))
        .ok_or_else(|| {
            Error::OtherBox(match board {
                Some(b) => format!("no manifest for this box ({b}, {platform}) in the index"),
                None => format!("no manifest for this box ({platform}) in the index"),
            })
        })
}

fn map_err(e: oci_client::errors::OciDistributionError) -> Error {
    use oci_client::errors::OciDistributionError as E;
    match &e {
        E::ImageManifestNotFoundError(_) => Error::NotFound(e.to_string()),
        E::ServerError { code: 404, .. } => Error::NotFound(e.to_string()),
        E::RegistryError { envelope, .. }
            if envelope
                .errors
                .iter()
                .any(|x| format!("{:?}", x.code).contains("Unknown")) =>
        {
            Error::NotFound(e.to_string())
        }
        _ => Error::Io(e.to_string()),
    }
}

impl Source for Registry {
    fn manifest(&mut self) -> Result<Fetched, Error> {
        let r = self.reference.clone();
        self.pull(&r, r.digest())
    }

    fn manifest_by_digest(&mut self, digest: &str) -> Result<Fetched, Error> {
        if !valid_digest(digest) {
            return Err(Error::Digest(format!("unsupported digest {digest:?}")));
        }
        self.pull(&self.at_digest(digest), Some(digest))
    }

    fn manifest_by_tag(&mut self, tag: &str) -> Result<Option<Fetched>, Error> {
        match self.pull(&self.at_tag(tag), None) {
            Ok(f) => Ok(Some(f)),
            Err(Error::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn referrers(
        &mut self,
        digest: &str,
        artifact_type: &str,
    ) -> Result<Option<Vec<String>>, Error> {
        let r = self.at_digest(digest);
        // Signed in before anything else is asked (a manifest pull does it
        // too): referrers and blobs carry the token it got.
        if !matches!(self.auth, RegistryAuth::Anonymous) {
            let _ = self.rt.block_on(
                self.client
                    .store_auth_if_needed(r.resolve_registry(), &self.auth),
            );
        }
        match self
            .rt
            .block_on(self.client.pull_referrers(&r, Some(artifact_type)))
        {
            // The filter is a hint to the registry; the caller checks the
            // artifact type of what it then fetches.
            Ok(index) => Ok(Some(
                index
                    .manifests
                    .into_iter()
                    .map(|m| m.digest)
                    .filter(|d| valid_digest(d))
                    .collect(),
            )),
            // No referrers API (404) or anything else: the tag fallback.
            Err(e) => {
                log::debug!("referrers of {digest}: {e}");
                Ok(None)
            }
        }
    }

    fn blob_to(&mut self, digest: &str, size: u64, out: &mut dyn Write) -> Result<(), Error> {
        let mut c = Checked::new(out, digest, size)?;
        let r = self.at_digest(digest);
        self.rt.block_on(async {
            let mut s = self
                .client
                .pull_blob_stream(&r, digest)
                .await
                .map_err(map_err)?;
            if s.content_length.is_some_and(|l| l != size) {
                return Err(Error::Digest(format!(
                    "{digest}: the registry sends another size"
                )));
            }
            while let Some(chunk) = s.stream.next().await {
                c.write(&chunk?)?;
            }
            Ok::<(), Error>(())
        })?;
        c.finish()
    }

    fn set_board(&mut self, board: &str) {
        self.board = Some(board.to_string());
    }

    fn tags(&mut self) -> Result<Vec<String>, Error> {
        let r = self.reference.clone();
        let mut out: Vec<String> = Vec::new();
        // Pages of 1000, at most 20 of them.
        for _ in 0..20 {
            let last = out.last().cloned();
            let page = self
                .rt
                .block_on(self.client.list_tags(&r, &self.auth, Some(1000), last.as_deref()))
                .map_err(map_err)?;
            let n = page.tags.len();
            let fresh: Vec<String> = page
                .tags
                .into_iter()
                .filter(|t| last.as_deref().is_none_or(|l| t.as_str() > l))
                .collect();
            if fresh.is_empty() {
                break;
            }
            out.extend(fresh);
            if n < 1000 {
                break;
            }
        }
        Ok(out)
    }

    fn describe(&self) -> String {
        self.reference.whole()
    }
}
