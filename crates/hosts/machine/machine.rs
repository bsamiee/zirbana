use core::{error::Error, net::SocketAddr, time::Duration};
use std::borrow::Cow;
use std::error::Report;
use std::io::{self, ErrorKind};

use backon::{BackoffBuilder, ExponentialBuilder};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
#[cfg(feature = "ssh")]
use tokio_util::either::Either;

use crate::errors::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privilege {
    User,
    Root,
}

#[derive(Debug, Clone)]
pub struct Machine {
    pub(crate) transport: Transport,
    pub(crate) privilege: Privilege,
}

#[derive(Debug, Clone)]
pub(crate) enum Transport {
    Local,
    #[cfg(feature = "ssh")]
    Ssh(zirbana_ssh::Client),
}

#[cfg(feature = "ssh")]
impl From<zirbana_ssh::Client> for Machine {
    fn from(client: zirbana_ssh::Client) -> Self { Self { transport: Transport::Ssh(client), privilege: Privilege::User } }
}

impl Machine {
    pub const LOCAL: Self = Self { transport: Transport::Local, privilege: Privilege::User };

    // --- [PRIVILEGE]

    #[must_use]
    pub fn root(&self) -> Self { self.with_privilege(Privilege::Root) }

    #[must_use]
    pub fn with_privilege(&self, privilege: Privilege) -> Self {
        let is_root = match &self.transport {
            Transport::Local => rustix::process::geteuid().is_root(),
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => client.user() == "root",
        };
        let privilege = if is_root { Privilege::User } else { privilege };
        Self { transport: self.transport.clone(), privilege }
    }

    pub(crate) const fn is_this_process(&self) -> bool { self.is_local() && matches!(self.privilege, Privilege::User) }

    // --- [CONNECTION]

    #[must_use]
    pub const fn is_local(&self) -> bool { matches!(self.transport, Transport::Local) }

    #[cfg(feature = "ssh")]
    #[must_use]
    pub const fn client(&self) -> Option<&zirbana_ssh::Client> {
        match &self.transport {
            Transport::Local => None,
            Transport::Ssh(client) => Some(client),
        }
    }

    #[must_use]
    pub fn host(&self) -> Cow<'_, str> {
        match &self.transport {
            Transport::Local => rustix::system::uname().nodename().to_string_lossy().into_owned().into(),
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => client.host().into(),
        }
    }

    pub async fn current(&self) -> Result<Self, MachineError> {
        match &self.transport {
            Transport::Local => Ok(self.clone()),
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => Ok(Self { transport: Transport::Ssh(client.current().await.map_err(MachineError::Ssh)?), ..*self }),
        }
    }

    pub async fn reconnect(&self) -> Result<Self, MachineError> {
        match &self.transport {
            Transport::Local => Ok(self.clone()),
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => Ok(Self { transport: Transport::Ssh(client.reconnect().await?), ..*self }),
        }
    }

    #[must_use]
    pub fn is_disconnected(&self) -> bool {
        match &self.transport {
            Transport::Local => false,
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => client.is_closed(),
        }
    }

    pub async fn connect(&self, address: SocketAddr) -> Result<impl AsyncRead + AsyncWrite + Send + Unpin + use<>, MachineError> {
        match &self.transport {
            Transport::Local => {
                let failed = |source: io::Error| self.failed(format!("connect to {address}"), Some(source.into()));
                let connected = Some(TcpStream::connect(address).await.map_err(failed)?).filter(|stream| stream.local_addr().ok() != Some(address));
                let stream = connected.ok_or_else(|| failed(ErrorKind::ConnectionRefused.into()))?;
                cfg_select! {
                    feature = "ssh" => Ok(Either::Left(stream)),
                    _ => Ok(stream),
                }
            }
            #[cfg(feature = "ssh")]
            Transport::Ssh(client) => Ok(Either::Right(client.direct(address.into()).await?)),
        }
    }

    // --- [ERRORS]

    #[must_use]
    pub fn malformed(&self, subject: impl Into<String>, source: Option<Box<dyn Error + Send + Sync>>) -> MachineError {
        MachineError::Malformed { host: self.host().into_owned(), subject: subject.into(), source }
    }

    #[must_use]
    pub fn failed(&self, operation: impl Into<String>, source: Option<Box<dyn Error + Send + Sync>>) -> MachineError {
        MachineError::Failed { host: self.host().into_owned(), operation: operation.into(), source }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn poll<T, Attempt: Future<Output = Result<T, MachineError>>>(
    host: String,
    operation: &str,
    within: Duration,
    mut attempt: impl FnMut() -> Attempt,
    is_pending: impl Fn(&MachineError) -> bool,
) -> Result<T, MachineError> {
    const LONGEST_PAUSE: Duration = Duration::from_secs(10);
    let mut pending = None;
    let polling = async {
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(250)).with_max_delay(LONGEST_PAUSE).with_jitter().without_max_times().build();
        loop {
            match attempt().await {
                Err(failure) if is_pending(&failure) => pending = Some(Report::new(failure).to_string()),
                settled => break settled,
            }
            sleep(pauses.next().unwrap_or(LONGEST_PAUSE)).await;
        }
    };
    let settled = timeout(within, polling).await;
    settled.unwrap_or_else(|_| {
        let operation = pending.map_or_else(|| operation.to_owned(), |pending| format!("{operation}, last with {pending}"));
        Err(MachineError::Timeout { host, operation })
    })
}
