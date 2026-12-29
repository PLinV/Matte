//! Steps 1 to 4 of decision 0036: the OCI manifest, the app manifest (the
//! config blob) and the signature, fetched and checked, without a byte of
//! the payload. What `matte-appctl inspect` shows and what an install
//! starts from.

use crate::Error;
use serde::Deserialize;
use matte_app_manifest as am;
use matte_app_trust::{self as trust, PublicKey, SignatureArtifact, Verified};
use matte_oci::{Fetched, Source};

/// The largest payload accepted, compressed (decision 0029's figure).
pub const MAX_PAYLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// Signature manifests tried, at most.
const MAX_SIGNATURES: usize = 8;

#[derive(Deserialize)]
struct OciManifest {
    #[serde(rename = "schemaVersion")]
    schema_version: u32,
    #[serde(rename = "mediaType", default)]
    media_type: Option<String>,
    #[serde(rename = "artifactType", default)]
    artifact_type: Option<String>,
    config: Descriptor,
    layers: Vec<Descriptor>,
}

#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Descriptor {
    #[serde(rename = "mediaType")]
    pub media_type: String,
    pub digest: String,
    pub size: u64,
}

/// A checked head: everything but the payload.
#[derive(Debug, Clone)]
pub struct Head {
    pub oci_manifest: Fetched,
    pub config: Vec<u8>,
    pub manifest: am::Manifest,
    pub signature: SignatureArtifact,
    pub verified: Verified,
    /// The payload layer, to download next.
    pub payload: Descriptor,
    /// The icon layer: every app's but those of schema version 1.
    pub icon: Option<Descriptor>,
    /// The banner layer: that of every app with a tile (but version 1's).
    pub banner: Option<Descriptor>,
}

/// What an OCI manifest names, checked to be an app artifact's.
struct Artifact {
    config: Descriptor,
    payload: Descriptor,
    icon: Option<Descriptor>,
    banner: Option<Descriptor>,
}

/// Read an OCI manifest and check that it is an app artifact: its config,
/// its payload and its pictures, each once, in any order.
fn artifact(bytes: &[u8]) -> Result<Artifact, Error> {
    let m: OciManifest = serde_json::from_slice(bytes)
        .map_err(|e| Error::Artifact(format!("its manifest can't be read: {e}")))?;
    if m.schema_version != 2 || m.media_type.as_deref() != Some(matte_oci::OCI_MANIFEST) {
        return Err(Error::Artifact("it isn't an OCI image manifest".into()));
    }
    if m.artifact_type.as_deref() != Some(am::ARTIFACT_TYPE) {
        return Err(Error::Artifact(format!(
            "it isn't a Matte app (artifactType {:?})",
            m.artifact_type
        )));
    }
    if m.config.media_type != am::CONFIG_MEDIA_TYPE {
        return Err(Error::Artifact(format!(
            "its config is {}",
            m.config.media_type
        )));
    }
    if m.config.size > am::MAX_BYTES as u64 {
        return Err(Error::Artifact("its app manifest is too large".into()));
    }
    let (mut payload, mut icon, mut banner) = (None, None, None);
    for l in m.layers {
        let (slot, name) = match l.media_type.as_str() {
            am::PAYLOAD_MEDIA_TYPE => (&mut payload, "payload"),
            am::ICON_MEDIA_TYPE => (&mut icon, "icon"),
            am::BANNER_MEDIA_TYPE => (&mut banner, "banner"),
            other => return Err(Error::Artifact(format!("its layer is {other}"))),
        };
        if slot.is_some() {
            return Err(Error::Artifact(format!("it has two {name} layers")));
        }
        *slot = Some(l);
    }
    let payload: Descriptor =
        payload.ok_or_else(|| Error::Artifact("it has no payload layer".into()))?;
    for (name, l) in [("icon", &icon), ("banner", &banner)] {
        let Some(l) = l else { continue };
        if l.size > am::MAX_PICTURE_BYTES || !matte_oci::valid_digest(&l.digest) {
            return Err(Error::Artifact(format!("its {name} is {} bytes", l.size)));
        }
    }
    if payload.size > MAX_PAYLOAD_BYTES {
        return Err(Error::Artifact(format!(
            "its payload is {} bytes",
            payload.size
        )));
    }
    if !matte_oci::valid_digest(&m.config.digest) || !matte_oci::valid_digest(&payload.digest) {
        return Err(Error::Artifact("a digest isn't sha256".into()));
    }
    Ok(Artifact {
        config: m.config,
        payload,
        icon,
        banner,
    })
}

/// The signature manifests that may sign `digest`: its referrers first,
/// then cosign's tag. Not checked yet.
fn signature_candidates(src: &mut dyn Source, digest: &str) -> Result<Vec<Fetched>, Error> {
    let mut out: Vec<Fetched> = Vec::new();
    let referrers = src
        .referrers(digest, trust::SIGNATURE_ARTIFACT_TYPE)
        .map_err(Error::Oci)?
        .unwrap_or_default();
    for d in referrers.into_iter().take(MAX_SIGNATURES) {
        match src.manifest_by_digest(&d) {
            Ok(f) => out.push(f),
            Err(e) => log::warn!("signature {d}: {e}"),
        }
    }
    if let Some(f) = src
        .manifest_by_tag(&matte_oci::signature_tag(digest))
        .map_err(Error::Oci)?
    {
        if !out.iter().any(|o| o.digest == f.digest) {
            out.push(f);
        }
    }
    Ok(out)
}

/// Fetch and check the head of the artifact `src` points to. `keys` gives
/// the repository's usable keys for an app id; only those of the id the
/// config blob names are ever tried.
pub fn fetch(
    src: &mut dyn Source,
    keys: &dyn Fn(&str) -> Result<Vec<PublicKey>, trust::Error>,
) -> Result<Head, Error> {
    // 1. The OCI manifest, its config blob, checked against the manifest.
    let oci_manifest = src.manifest().map_err(Error::Oci)?;
    let Artifact {
        config: config_desc,
        payload,
        icon,
        banner,
    } = artifact(&oci_manifest.bytes)?;
    let config = src
        .blob(&config_desc.digest, config_desc.size, am::MAX_BYTES as u64)
        .map_err(Error::Oci)?;
    // 2. Parsed strictly; the id isn't trusted yet.
    let manifest = am::parse(&config).map_err(Error::Manifest)?;
    // 3. Only this id's keys.
    let keys = keys(&manifest.id).map_err(Error::Trust)?;
    // 4. A signature by one of them, for this exact manifest.
    let mut last = trust::Error::Format("no signature found".into());
    for sig_manifest in signature_candidates(src, &oci_manifest.digest)? {
        let Ok(text) = String::from_utf8(sig_manifest.bytes.clone()) else {
            continue;
        };
        let layers = match trust::payload_descriptors(&sig_manifest.bytes) {
            Ok(l) => l,
            Err(e) => {
                last = e;
                continue;
            }
        };
        for (digest, size) in layers {
            let payload_bytes = match src.blob(&digest, size, trust::MAX_PAYLOAD_BYTES as u64) {
                Ok(b) => b,
                Err(e) => {
                    log::warn!("signature payload {digest}: {e}");
                    continue;
                }
            };
            let Ok(p) = String::from_utf8(payload_bytes) else {
                continue;
            };
            let sig = SignatureArtifact {
                manifest: text.clone(),
                payload: p,
            };
            match trust::verify(&oci_manifest.bytes, &sig, &keys) {
                Ok(verified) => {
                    manifest
                        .check_pictures(icon.is_some(), banner.is_some())
                        .map_err(|e| Error::Artifact(e.into()))?;
                    return Ok(Head {
                        oci_manifest,
                        config,
                        manifest,
                        signature: sig,
                        verified,
                        payload,
                        icon,
                        banner,
                    })
                }
                Err(e) => last = e,
            }
        }
    }
    Err(Error::Trust(last))
}

/// Refuse an app built for another architecture than this box's.
pub fn check_arch(m: &am::Manifest) -> Result<(), Error> {
    if am::Arch::this() == Some(m.arch) {
        return Ok(());
    }
    Err(Error::Arch(format!(
        "{} is built for {:?}, not this box",
        m.id, m.arch
    )))
}

/// Check a stored head again, offline (at launch, decision 0036): the
/// signature with today's keys, the config blob against the manifest.
pub fn recheck(
    oci_manifest: &[u8],
    config: &[u8],
    signature: &SignatureArtifact,
    keys: &[PublicKey],
) -> Result<(am::Manifest, Descriptor), Error> {
    let Artifact {
        config: config_desc,
        payload,
        ..
    } = artifact(oci_manifest)?;
    if !trust::digest_eq(&config_desc.digest, &trust::digest(config)) {
        return Err(Error::Artifact(
            "the stored app manifest was changed".into(),
        ));
    }
    let manifest = am::parse(config).map_err(Error::Manifest)?;
    trust::verify(oci_manifest, signature, keys).map_err(Error::Trust)?;
    Ok((manifest, payload))
}
