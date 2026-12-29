//! `dev.mattetv.apps.v1` (api/dev.mattetv.apps.v1.varlink, decision 0060):
//! installing apps, for app stores.

use serde::{Deserialize, Serialize};

pub const INTERFACE: &str = "dev.mattetv.apps.v1";
pub const INSPECT: &str = "dev.mattetv.apps.v1.Inspect";
pub const INSTALL: &str = "dev.mattetv.apps.v1.Install";
pub const UNINSTALL: &str = "dev.mattetv.apps.v1.Uninstall";
pub const LIST: &str = "dev.mattetv.apps.v1.List";
pub const JOBS: &str = "dev.mattetv.apps.v1.Jobs";
pub const SET_REPOSITORY_KEYS: &str = "dev.mattetv.apps.v1.SetRepositoryKeys";

pub const ERROR_NO_SUCH_APP: &str = "dev.mattetv.apps.v1.NoSuchApp";
pub const ERROR_NOT_YOURS: &str = "dev.mattetv.apps.v1.NotYours";
pub const ERROR_NOT_PINNED: &str = "dev.mattetv.apps.v1.NotPinned";
pub const ERROR_NOT_VERIFIED: &str = "dev.mattetv.apps.v1.NotVerified";
pub const ERROR_NOT_FOR_THIS_BOX: &str = "dev.mattetv.apps.v1.NotForThisBox";
pub const ERROR_FAILED: &str = "dev.mattetv.apps.v1.Failed";

/// Where a sandboxed app finds the socket, inside its container.
pub const SOCKET: &str = "/run/matte/apps.sock";

/// Where a system app (run by the shell, not in a container) finds its own.
pub fn system_socket(id: &str) -> String {
    format!("/run/appd/system/{id}/apps.sock")
}

/// The caller's socket: `MATTE_APPS_SOCKET` if set (development), the
/// container's, else the system app's (by `MATTE_APP_ID`, which the shell
/// sets).
pub fn connect() -> Result<crate::Connection, crate::CallError> {
    let path = if let Ok(p) = std::env::var("MATTE_APPS_SOCKET") {
        p
    } else if std::path::Path::new(SOCKET).exists() {
        SOCKET.to_string()
    } else {
        let id = std::env::var("MATTE_APP_ID").unwrap_or_default();
        system_socket(&id)
    };
    Ok(crate::Connection::connect(std::path::Path::new(&path))?)
}

/// One call on its own connection.
pub fn call<P: Serialize, R: serde::de::DeserializeOwned>(
    method: &str,
    parameters: &P,
) -> Result<R, crate::CallError> {
    let mut c = connect()?;
    crate::rpc::call(&mut c, method, parameters, &[]).map(|r| r.parameters)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Queued,
    Downloading,
    Installing,
    Done,
    Failed,
}

impl State {
    pub fn ended(self) -> bool {
        matches!(self, State::Done | State::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    pub name: String,
    pub version: String,
    pub mine: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub job: i64,
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub state: State,
    pub downloaded: i64,
    pub total: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reference {
    pub reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InspectReply {
    pub manifest: String,
    pub digest: String,
    pub payload_size: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallReply {
    pub job: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Id {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListReply {
    pub apps: Vec<App>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobsReply {
    pub jobs: Vec<Job>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRepositoryKeys {
    pub repository: String,
    pub text: String,
}

/// What an error says, for a viewer.
pub fn reason(e: &crate::CallError) -> String {
    match e {
        crate::CallError::Remote(f) if f.error == ERROR_NOT_YOURS => {
            "another app store installed it".into()
        }
        crate::CallError::Remote(f) if f.error == ERROR_NOT_PINNED => {
            "the release isn't pinned by digest".into()
        }
        crate::CallError::Wire(_) => "the app service isn't running".into(),
        e => crate::appd::reason(e),
    }
}
