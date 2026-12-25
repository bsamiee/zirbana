use std::borrow::Cow;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Machine {
    Local,
    #[cfg(feature = "ssh")]
    Ssh(zirbana_ssh::Client),
}

#[cfg(feature = "ssh")]
impl From<zirbana_ssh::Client> for Machine {
    fn from(client: zirbana_ssh::Client) -> Self { Self::Ssh(client) }
}

impl Machine {
    #[cfg(feature = "ssh")]
    pub fn into_client(self) -> Result<zirbana_ssh::Client, MachineError> {
        match self {
            Self::Local => Err(self.failed("offer an SSH connection to itself", None)),
            Self::Ssh(client) => Ok(client),
        }
    }

    #[must_use]
    pub fn host(&self) -> Cow<'_, str> {
        match self {
            Self::Local => rustix::system::uname().nodename().to_string_lossy().into_owned().into(),
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => client.host().into(),
        }
    }

    pub async fn user(&self) -> Result<String, MachineError> {
        match self {
            Self::Local => {
                let name = String::from_utf8(self.exec(["id", "-un"], &[], Privilege::User).await?);
                name.map(|name| name.trim_ascii().to_owned()).map_err(|source| self.malformed("login user", Some(source.into())))
            }
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(client.user().to_owned()),
        }
    }

    pub async fn home(&self) -> Result<PathBuf, MachineError> {
        let home = PathBuf::from(OsString::from_vec(self.exec(shell(r#"printf '%s' "$HOME""#, [""; 0]), &[], Privilege::User).await?));
        home.is_absolute().then_some(home).ok_or_else(|| self.malformed("absolute login home", None))
    }

    pub async fn reconnect(&self) -> Result<Self, MachineError> {
        match self {
            Self::Local => Ok(Self::Local),
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(Self::Ssh(client.reconnect().await?)),
        }
    }

    pub async fn with_sessions(&self, count: usize) -> Result<Self, MachineError> {
        match self {
            #[cfg(feature = "ssh")]
            Self::Ssh(client) if client.max_sessions().is_some_and(|held| held.get() < count) => self.reconnect().await,
            _ => Ok(self.clone()),
        }
    }

    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        match self {
            Self::Local => false,
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => client.is_closed(),
        }
    }

    #[must_use]
    pub fn malformed(&self, subject: impl Into<String>, source: Option<Box<dyn core::error::Error + Send + Sync>>) -> MachineError {
        MachineError::Malformed { host: self.host().into_owned(), subject: subject.into(), source }
    }

    pub(crate) fn failed(&self, operation: impl Into<String>, source: Option<Box<dyn core::error::Error + Send + Sync>>) -> MachineError {
        MachineError::Failed { host: self.host().into_owned(), operation: operation.into(), source }
    }
}
