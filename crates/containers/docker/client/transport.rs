use core::time::Duration;
#[cfg(feature = "ssh")]
use std::sync::OnceLock;
use std::{io, sync::Arc};

use bollard::{API_DEFAULT_VERSION, BollardRequest, errors::Error};
use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, TryFutureExt};
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::Notify;
#[cfg(feature = "ssh")]
use tokio_util::either::Either;
use tower::service_fn;
#[cfg(feature = "ssh")]
use zirbana_ssh::{Endpoint, SshError};

#[cfg(feature = "ssh")]
use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::{Host, within};
use crate::errors::{ConnectionError, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait EngineStream: AsyncRead + AsyncWrite + Send + Unpin {
    fn connected(&self) -> Connected { Connected::new() }
}

impl EngineStream for UnixStream {}

#[cfg(feature = "ssh")]
impl<Channel, Process> EngineStream for Either<Channel, Process>
where Self: AsyncRead + AsyncWrite + Send + Unpin
{
    fn connected(&self) -> Connected {
        let connected = Connected::new();
        if matches!(self, Self::Right(_)) {
            connected.poison();
        }
        connected
    }
}

#[derive(Clone, Default, derive_more::Debug)]
pub(super) struct RequestPolicy {
    pub(super) timeout: Option<Duration>,
    pub(super) accepted: Option<Arc<Notify>>,
    #[debug(skip)]
    pub(super) fence: Option<Arc<dyn Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync>>,
}

impl Connection for Box<dyn EngineStream> {
    fn connected(&self) -> Connected { EngineStream::connected(&**self) }
}

#[derive(Debug, Clone)]
pub(super) struct Connector {
    pub(super) host: Host,
    #[cfg(feature = "ssh")]
    is_direct: Arc<OnceLock<bool>>,
}

impl Connector {
    pub(super) fn new(host: Host) -> Self {
        Self {
            host,
            #[cfg(feature = "ssh")]
            is_direct: Arc::default(),
        }
    }

    pub(super) async fn open(&self) -> Result<Box<dyn EngineStream>, ConnectionError> {
        match &self.host {
            Host::Socket(socket) | Host::VirtualMachine(socket) => {
                let stream = UnixStream::connect(socket).await.map_err(|source| ConnectionError::Socket { socket: socket.to_path_buf(), source: Arc::new(source) })?;
                Ok(Box::new(stream))
            }
            #[cfg(feature = "ssh")]
            Host::Ssh(client) => {
                let client = client.current().await.map_err(ConnectionError::Ssh)?;
                Ok(Box::new(match self.channel(&client).await? {
                    Some(channel) => Either::Left(channel),
                    None => {
                        let process = client.hold(["docker", "system", "dial-stdio"]).await?;
                        Either::Right(process.fail_on_exit_status().map_err(ConnectionError::from))
                    }
                }))
            }
        }
    }

    #[cfg(feature = "ssh")]
    async fn channel(&self, client: &zirbana_ssh::Client) -> Result<Option<impl AsyncRead + AsyncWrite + Send + Unpin + use<>>, SshError> {
        let known = self.is_direct.get().copied();
        if known == Some(false) {
            return Ok(None);
        }
        match client.direct(Endpoint::Unix(SYSTEM_SOCKET.into())).await {
            Ok(channel) => {
                self.is_direct.get_or_init(|| true);
                Ok(Some(channel))
            }
            Err(refusal @ SshError::ChannelOpen { .. }) if known.is_none() => {
                if !refusal.is_retryable() {
                    self.is_direct.get_or_init(|| false);
                }
                Ok(None)
            }
            Err(failure) => Err(failure),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(connector: Connector) -> Result<bollard::Docker, Error> {
    let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).build(service_fn(move |_: Uri| {
        let connector = connector.clone();
        async move { connector.open().await.map(TokioIo::new) }.boxed()
    }));
    let send = move |mut request: BollardRequest| {
        let policy = request.extensions_mut().remove::<Arc<RequestPolicy>>();
        let writes = !matches!(*request.method(), Method::GET | Method::HEAD);
        let timeout = policy.as_ref().and_then(|policy| policy.timeout).map(|limit| (limit, request.uri().clone()));
        let sent = client.request(request).map_err(|error| Error::from(io::Error::other(error)));
        async move {
            let passing = policy.as_ref().and_then(|policy| policy.fence.as_ref()).filter(|_| writes).map(|fence| fence());
            OptionFuture::from(passing).await.transpose().map_err(|refused| io::Error::other(DockerError::Fenced(refused)))?;
            let response = match timeout {
                Some((limit, uri)) => within(limit, uri.path(), sent).await.map_err(io::Error::other)?,
                None => sent.await?,
            };
            if let Some(accepted) = policy.as_ref().and_then(|policy| policy.accepted.as_ref()).filter(|_| response.status().is_success()) {
                accepted.notify_one();
            }
            Ok::<_, Error>(response)
        }
    };
    bollard::Docker::connect_with_custom_transport(send, Some("http://api.moby.localhost"), u64::MAX, API_DEFAULT_VERSION)
}
