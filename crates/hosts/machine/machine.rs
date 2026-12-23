use std::borrow::Cow;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

use crate::commands::Privilege;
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
    #[must_use]
    pub fn into_client(self) -> Option<zirbana_ssh::Client> {
        match self {
            Self::Local => None,
            Self::Ssh(client) => Some(client),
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
            Self::Local => self.text(["id", "-un"], "login user").await,
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(client.user().to_owned()),
        }
    }

    pub async fn home(&self) -> Result<PathBuf, MachineError> {
        let home = PathBuf::from(OsString::from_vec(self.exec(["sh", "-c", r#"printf '%s' "$HOME""#], &[], Privilege::User).await?));
        home.is_absolute().then_some(home).ok_or_else(|| self.malformed("absolute login home", None))
    }

    #[cfg_attr(not(feature = "ssh"), expect(clippy::unused_async, reason = "The `ssh` feature awaits a connection here"))]
    pub async fn reconnect(&self) -> Result<Self, MachineError> {
        match self {
            Self::Local => Ok(Self::Local),
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => Ok(Self::Ssh(client.reconnect().await?)),
        }
    }

    #[must_use]
    #[cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, reason = "The `ssh` feature reads a connection here"))]
    pub fn is_disconnected(&self) -> bool {
        match self {
            Self::Local => false,
            #[cfg(feature = "ssh")]
            Self::Ssh(client) => client.is_closed(),
        }
    }

    async fn text(&self, command: [&str; 2], subject: &str) -> Result<String, MachineError> {
        let output = self.exec(command, &[], Privilege::User).await?;
        str::from_utf8(&output).map(|text| text.trim_ascii().to_owned()).map_err(|source| self.malformed(subject, Some(Box::new(source))))
    }

    pub(crate) fn malformed(&self, subject: impl Into<String>, source: Option<Box<dyn core::error::Error + Send + Sync>>) -> MachineError {
        MachineError::Malformed { host: self.host().into_owned(), subject: subject.into(), source }
    }

    pub(crate) fn failed(&self, operation: impl Into<String>, source: Option<Box<dyn core::error::Error + Send + Sync>>) -> MachineError {
        MachineError::Failed { host: self.host().into_owned(), operation: operation.into(), source }
    }
}
