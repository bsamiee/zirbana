use core::net::{Ipv4Addr, SocketAddr};
use core::{any::Any, error::Error, fmt::Debug, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};
use std::{borrow::Cow, error::Report, ffi::OsString, path::PathBuf, sync::Arc};

use async_trait::async_trait;
use backon::{ExponentialBuilder, Retryable};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use tokio::io::{AsyncRead, AsyncWrite, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};
use zirbana_terminal::process::Process;

use crate::errors::MachineError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONNECTIONS]

pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<Stream: AsyncRead + AsyncWrite + Send + Unpin> Duplex for Stream {}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display, derive_more::From)]
pub enum Endpoint {
    Tcp(SocketAddr),
    #[display("{host}:{port}")]
    Named {
        host: String,
        port: u16,
    },
    #[display("{}", _0.display())]
    Unix(PathBuf),
}

impl Endpoint {
    async fn open(&self) -> io::Result<Box<dyn Duplex>> {
        let connected = match self {
            Self::Tcp(address) => TcpStream::connect(address).await?,
            Self::Named { host, port } => TcpStream::connect((host.as_str(), *port)).await?,
            Self::Unix(path) => return Ok(Box::new(UnixStream::connect(path).await?)),
        };
        let connected = Some(connected).filter(|stream| stream.local_addr().ok() != stream.peer_addr().ok());
        Ok(Box::new(connected.ok_or(ErrorKind::ConnectionRefused)?))
    }
}

#[derive(derive_more::Debug)]
#[must_use = "nothing answers at the address once this is dropped"]
pub struct Forward {
    pub address: SocketAddr,
    #[debug(skip)]
    _serving: Box<dyn Send + Sync>,
}

impl Forward {
    pub fn new(address: SocketAddr, serving: impl Send + Sync + 'static) -> Self { Self { address, _serving: Box::new(serving) } }
}

#[async_trait]
pub trait Connection: Any + Debug + Send + Sync {
    fn host(&self) -> &str;

    fn is_root(&self) -> bool;

    fn is_closed(&self) -> bool;

    fn is_same_host(&self, other: &dyn Connection) -> bool;

    fn keepalive(&self) -> Option<(Duration, Duration)>;

    fn keep_open(&self) -> Option<Box<dyn Send + Sync>> { None }

    async fn current(&self) -> Result<Arc<dyn Connection>, MachineError>;

    async fn reconnect(&self) -> Result<Arc<dyn Connection>, MachineError>;

    async fn open(&self, name: String, command: Vec<OsString>) -> Result<Process<MachineError>, MachineError>;

    async fn hold(&self, name: String, command: Vec<OsString>) -> Result<Process<MachineError>, MachineError>;

    async fn connect(&self, endpoint: Endpoint) -> Result<Box<dyn Duplex>, MachineError>;

    async fn expose(&self, target: SocketAddr) -> Result<Forward, MachineError> {
        Err(MachineError::Failed { host: self.host().to_owned(), operation: format!("reach {target} of this computer"), source: None })
    }
}

// --- [MACHINES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privilege {
    User,
    Root,
}

#[derive(Debug, Clone)]
pub struct Machine {
    pub(crate) connection: Option<Arc<dyn Connection>>,
    pub(crate) privilege: Privilege,
}

impl<C: Connection> From<C> for Machine {
    fn from(connection: C) -> Self { Self { connection: Some(Arc::new(connection)), privilege: Privilege::User } }
}

impl Machine {
    pub const LOCAL: Self = Self { connection: None, privilege: Privilege::User };

    // --- [PRIVILEGE]

    pub fn root(&self) -> Self { self.with_privilege(Privilege::Root) }

    pub fn with_privilege(&self, privilege: Privilege) -> Self {
        let is_root = self.connection.as_ref().map_or_else(|| rustix::process::geteuid().is_root(), |connection| connection.is_root());
        Self { connection: self.connection.clone(), privilege: if is_root { Privilege::User } else { privilege } }
    }

    pub(crate) const fn is_this_process(&self) -> bool { self.is_local() && matches!(self.privilege, Privilege::User) }

    // --- [REACH]

    pub const fn is_local(&self) -> bool { self.connection.is_none() }

    pub fn is_beside(&self, other: &Self) -> bool {
        match (&self.connection, &other.connection) {
            (Some(connection), Some(other)) => connection.is_same_host(&**other),
            (connection, other) => connection.is_none() && other.is_none(),
        }
    }

    pub fn host(&self) -> Cow<'_, str> { self.connection.as_ref().map_or_else(|| rustix::system::uname().nodename().to_string_lossy().into_owned().into(), |connection| connection.host().into()) }

    pub fn is_disconnected(&self) -> bool { self.connection.as_ref().is_some_and(|connection| connection.is_closed()) }

    pub async fn current(&self) -> Result<Self, MachineError> {
        let connection = OptionFuture::from(self.connection.as_ref().map(|connection| connection.current())).await.transpose()?;
        Ok(Self { connection, ..*self })
    }

    pub async fn reconnect(&self) -> Result<Self, MachineError> {
        let connection = OptionFuture::from(self.connection.as_ref().map(|connection| connection.reconnect())).await.transpose()?;
        Ok(Self { connection, ..*self })
    }

    pub fn keep_open(&self) -> Option<Box<dyn Send + Sync>> { self.connection.as_ref()?.keep_open() }

    pub async fn connect(&self, endpoint: impl Into<Endpoint>) -> Result<Box<dyn Duplex>, MachineError> {
        let endpoint = endpoint.into();
        match &self.connection {
            Some(connection) => connection.connect(endpoint).await,
            None => endpoint.open().await.map_err(|source| self.failed(format!("connect to {endpoint}"), Some(source.into()))),
        }
    }

    pub async fn unreachable(&self, endpoints: &BTreeSet<SocketAddr>, within: Duration) -> Result<BTreeMap<SocketAddr, MachineError>, MachineError> {
        let dialing = endpoints.iter().map(async |&endpoint| match timeout(within, self.connect(endpoint)).await {
            Ok(Ok(_)) => Ok(None),
            Ok(Err(MachineError::Connection(refusal))) if refusal.is_channel_refused() && refusal.kind() == ErrorKind::PermissionDenied => {
                let operation = format!("dial {endpoint}, as its SSH server forbids forwarding. Allow it with `AllowTcpForwarding` in `sshd_config`");
                Err(self.failed(operation, Some(MachineError::Connection(refusal).into())))
            }
            Ok(Err(error)) if error.is_connection_lost() => Err(error),
            Ok(Err(error)) => Ok(Some((endpoint, error))),
            Err(_) => Ok(Some((endpoint, MachineError::Timeout { host: self.host().into_owned(), operation: format!("a dial of {endpoint}") }))),
        });
        join_all(dialing).await.into_iter().filter_map(Result::transpose).collect()
    }

    pub async fn forward(&self, endpoint: impl Into<Endpoint>) -> Result<Forward, MachineError> {
        let (machine, endpoint) = (self.clone(), endpoint.into());
        if let (None, &Endpoint::Tcp(address)) = (&self.connection, &endpoint) {
            return Ok(Forward::new(address, ()));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let mut serving = JoinSet::new();
        serving.spawn(async move {
            let callers = stream::poll_fn(|cx| listener.poll_accept(cx).map(Some)).filter_map(async |accepted| match accepted {
                Ok((caller, _)) => Some(caller),
                Err(error) if error.kind() == ErrorKind::ConnectionAborted => None,
                Err(error) => {
                    tracing::warn!(%error, "could not accept a connection to forward");
                    sleep(Duration::from_secs(1)).await;
                    None
                }
            });
            let relays = callers.for_each_concurrent(None, |mut caller| {
                let (machine, target) = (machine.clone(), endpoint.clone());
                async move {
                    let relaying = async { Ok::<_, MachineError>(copy_bidirectional(&mut caller, &mut machine.current().await?.connect(target).await?).await?) };
                    relaying.await.map_or_else(|error| tracing::debug!(error = %Report::new(error), "a forwarded connection ended in failure"), drop);
                }
            });
            relays.await;
        });
        Ok(Forward::new(address, serving))
    }

    pub async fn expose(&self, target: SocketAddr) -> Result<Forward, MachineError> {
        match &self.connection {
            Some(connection) => connection.expose(target).await,
            None => Ok(Forward::new(target, ())),
        }
    }

    // --- [ERRORS]

    pub fn malformed(&self, subject: impl Into<String>, source: Option<Box<dyn Error + Send + Sync>>) -> MachineError {
        MachineError::Malformed { host: self.host().into_owned(), subject: subject.into(), source }
    }

    pub fn failed(&self, operation: impl Into<String>, source: Option<Box<dyn Error + Send + Sync>>) -> MachineError {
        MachineError::Failed { host: self.host().into_owned(), operation: operation.into(), source }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn poll<T, Attempt: Future<Output = Result<T, MachineError>>>(
    host: String,
    operation: &str,
    within: Duration,
    attempt: impl FnMut() -> Attempt,
    is_pending: impl Fn(&MachineError) -> bool,
) -> Result<T, MachineError> {
    let mut pending = None;
    let pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(250)).with_max_delay(Duration::from_secs(10)).with_jitter().without_max_times();
    let polling = attempt.retry(pauses).when(is_pending).notify(|failure, _| pending = Some(Report::new(failure).to_string()));
    let settled = timeout(within, polling).await;
    settled.unwrap_or_else(|_| {
        let operation = pending.map_or_else(|| operation.to_owned(), |pending| format!("{operation}, last with {pending}"));
        Err(MachineError::Timeout { host, operation })
    })
}
