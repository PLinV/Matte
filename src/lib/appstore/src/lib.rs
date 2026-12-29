//! appd's store (decision 0038): verifying OCI apps (decision 0036),
//! installing, updating, rolling back and removing them.

pub mod db;
pub mod fsx;
pub mod head;
#[cfg(any(test, feature = "signing"))]
pub mod pack;
pub mod store;
pub mod unpack;

use std::fmt;

#[derive(Debug)]
pub enum Error {
    Oci(matte_oci::Error),
    /// Not a Matte app artifact.
    Artifact(String),
    Manifest(matte_app_manifest::Error),
    Trust(matte_app_trust::Error),
    /// The payload's content.
    Payload(String),
    Io(String),
    /// Refused by the state of the box (already installed, running...).
    State(String),
    /// Built for another architecture.
    Arch(String),
    /// (app, its installer): another app installed it (decision 0060).
    Owner(String, String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Oci(e) => write!(f, "{e}"),
            Error::Artifact(e) => write!(f, "the artifact is wrong: {e}"),
            Error::Manifest(e) => write!(f, "{e}"),
            Error::Trust(e) => write!(f, "{e}"),
            Error::Payload(e) => write!(f, "the payload is wrong: {e}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::State(e) | Error::Arch(e) => write!(f, "{e}"),
            Error::Owner(id, by) => write!(f, "{id} was installed by {by}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.to_string())
    }
}

#[cfg(test)]
mod store_tests;
#[cfg(test)]
mod tests;
