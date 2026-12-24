use core::fmt;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::io;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use bollard::errors::Error;
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::TryFutureExt;
use http::Uri;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tower::service_fn;
#[cfg(feature = "ssh")]
use zirbana_ssh::{SshError, forwarding::Target};

#[cfg(feature = "ssh")]
use crate::client::hosts::SYSTEM_SOCKET;
use crate::client::{AUTHORITY, Host, within};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Duplex for S {}

pub(super) struct Stream {
    io: Box<dyn Duplex>,
    reusable: bool,
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_read(task, output).map_err(ended) }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut *self.io).poll_write(task, bytes).map_err(ended) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_flush(task).map_err(ended) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_shutdown(task).map_err(ended) }
}

impl Connection for Stream {
    fn connected(&self) -> Connected {
        let connected = Connected::new();
        if !self.reusable {
            connected.poison();
        }
        connected
    }
}

#[derive(Debug, Clone)]
pub(super) struct Dialer {
    pub(super) host: Host,
    is_direct: Arc<OnceLock<bool>>,
}

impl Dialer {
    pub(super) fn new(host: Host) -> Self { Self { host, is_direct: Arc::default() } }

    pub(super) fn allows_idle(&self) -> bool { self.is_direct.get() != Some(&false) }

    pub(super) async fn dial(&self) -> Result<Stream, DockerError> {
        match &self.host {
            Host::Socket(path) | Host::VirtualMachine(path) => {
                let stream = UnixStream::connect(path).await.map_err(|source| DockerError::Unreachable { socket: path.to_path_buf(), source })?;
                Ok(Stream { io: Box::new(stream), reusable: true })
            }
            #[cfg(feature = "ssh")]
            Host::Ssh(client) => {
                if self.allows_idle() {
                    match client.direct(Target::Unix(SYSTEM_SOCKET.into())).await {
                        Err(source @ SshError::ChannelOpen { .. }) if !source.is_resource_shortage() && !self.is_direct.get_or_init(|| false) => (),
                        opened => {
                            let io = Box::new(opened?);
                            self.is_direct.get_or_init(|| true);
                            return Ok(Stream { io, reusable: true });
                        }
                    }
                }
                let process = client.process(["docker", "system", "dial-stdio"]).await?;
                Ok(Stream { io: Box::new(process.fail_on_exit_status()), reusable: false })
            }
        }
    }
}

#[derive(Debug)]
struct DialError(Mutex<Option<DockerError>>);

impl From<DockerError> for DialError {
    fn from(cause: DockerError) -> Self { Self(Mutex::new(Some(cause))) }
}

impl fmt::Display for DialError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(Ok(()), |cause| cause.fmt(out)) }
}

impl core::error::Error for DialError {}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(dialer: Dialer) -> Result<bollard::Docker, Error> {
    const IDLE: usize = 8;
    let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).pool_max_idle_per_host(IDLE).build(service_fn(move |_: Uri| {
        let dialer = dialer.clone();
        Box::pin(async move { dialer.dial().await.map(TokioIo::new).map_err(DialError::from) })
    }));
    let send = move |request: BollardRequest| {
        let client = client.clone();
        async move {
            let (path, limit) = (request.uri().path().to_owned(), request.extensions().get::<Duration>().copied());
            let sent = client.request(request).map_err(|error| carried(&error).unwrap_or_else(|| DockerError::Engine(io::Error::other(error).into())));
            within(limit.unwrap_or(Duration::MAX), &path, sent).await.map_err(|failure| io::Error::other(failure).into())
        }
    };
    bollard::Docker::connect_with_custom_transport(send, Some(format!("http://{AUTHORITY}")), u64::MAX, API_DEFAULT_VERSION)
}

pub(crate) fn carried(error: &(dyn core::error::Error + 'static)) -> Option<DockerError> {
    core::iter::successors(Some(error), |cause| cause.source()).find_map(|cause| {
        let cause = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).map_or(cause, |inner| inner);
        cause.downcast_ref::<DialError>()?.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    })
}

#[cfg_attr(not(feature = "ssh"), expect(clippy::missing_const_for_fn, reason = "The `ssh` feature reads a connection failure here"))]
fn ended(source: io::Error) -> io::Error {
    cfg_select! {
        feature = "ssh" => source.downcast::<SshError>().map_or_else(core::convert::identity, |source| io::Error::other(DialError::from(DockerError::from(source)))),
        _ => source,
    }
}
