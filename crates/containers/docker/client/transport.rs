use core::time::Duration;
use std::io;
use std::sync::{Arc, OnceLock};

use bollard::errors::Error;
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::TryFutureExt;
use futures::future::OptionFuture;
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
#[cfg(feature = "ssh")]
use tokio_util::either::Either;
use tower::service_fn;
#[cfg(feature = "ssh")]
use zirbana_ssh::{SshError, forwarding::Target};

#[cfg(feature = "ssh")]
use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::{AUTHORITY, Host, within};
use crate::errors::{ConnectionError, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {
    fn connected(&self) -> Connected { Connected::new() }
}

impl Duplex for UnixStream {}

#[cfg(feature = "ssh")]
impl<Channel, Process> Duplex for Either<Channel, Process>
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

impl Connection for Box<dyn Duplex> {
    fn connected(&self) -> Connected { Duplex::connected(&**self) }
}

#[derive(Debug, Clone)]
pub(super) struct Dialer {
    pub(super) host: Host,
    is_direct: Arc<OnceLock<bool>>,
}

impl Dialer {
    pub(super) fn new(host: Host) -> Self { Self { host, is_direct: Arc::default() } }

    pub(super) fn allows_idle(&self) -> bool { self.is_direct.get() == Some(&true) }

    pub(super) async fn dial(&self) -> Result<Box<dyn Duplex>, ConnectionError> {
        match &self.host {
            Host::Socket(socket) | Host::VirtualMachine(socket) => {
                let stream = UnixStream::connect(socket).await.map_err(|source| ConnectionError::Socket { socket: socket.to_path_buf(), source: Arc::new(source) })?;
                self.is_direct.get_or_init(|| true);
                Ok(Box::new(stream))
            }
            #[cfg(feature = "ssh")]
            Host::Ssh(client) => Ok(Box::new(match self.channel(client).await? {
                Some(channel) => Either::Left(channel),
                None => {
                    let process = client.process(["docker", "system", "dial-stdio"]).await?;
                    Either::Right(process.fail_on_exit_status().map_err(ConnectionError::from))
                }
            })),
        }
    }

    #[cfg(feature = "ssh")]
    async fn channel(&self, client: &zirbana_ssh::Client) -> Result<Option<impl AsyncRead + AsyncWrite + Send + Unpin + use<>>, SshError> {
        let known = self.is_direct.get().copied();
        if known == Some(false) {
            return Ok(None);
        }
        match client.direct(Target::Unix(SYSTEM_SOCKET.into())).await {
            Ok(channel) => {
                self.is_direct.get_or_init(|| true);
                Ok(Some(channel))
            }
            Err(refusal @ SshError::ChannelOpen { .. }) if known.is_none() && !refusal.is_resource_shortage() => {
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

pub(super) fn connect<F>(dialer: Dialer, fence: impl Fn() -> F + Send + Sync + 'static) -> Result<bollard::Docker, Error>
where F: Future<Output = Result<(), Box<dyn core::error::Error + Send + Sync>>> + Send + 'static {
    let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).build(service_fn(move |_: Uri| {
        let dialer = dialer.clone();
        Box::pin(async move { dialer.dial().await.map(TokioIo::new) })
    }));
    let send = move |request: BollardRequest| {
        let limited = request.extensions().get::<Duration>().map(|&limit| (limit, request.uri().path().to_owned()));
        let passing = (!matches!(*request.method(), Method::GET | Method::HEAD)).then(&fence);
        let sending = client.request(request).map_err(|error| Error::from(io::Error::other(error)));
        let sent = async move {
            OptionFuture::from(passing).await.transpose().map_err(|refused| io::Error::other(DockerError::Fenced(refused)))?;
            sending.await
        };
        async move {
            match limited {
                Some((limit, path)) => within(limit, &path, sent).await.map_err(|failure| io::Error::other(failure).into()),
                None => sent.await,
            }
        }
    };
    bollard::Docker::connect_with_custom_transport(send, Some(format!("http://{AUTHORITY}")), u64::MAX, API_DEFAULT_VERSION)
}
