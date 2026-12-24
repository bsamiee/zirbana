use core::fmt;
use core::pin::Pin;
use core::task::{Context, Poll};
use core::time::Duration;
use std::io;
#[cfg(feature = "ssh")]
use std::sync::Arc;
use std::sync::{Mutex, PoisonError};

use bollard::errors::Error;
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::future::BoxFuture;
use http::Uri;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::UnixStream;
use tokio::time::timeout;
use tower_service::Service;

#[cfg(feature = "ssh")]
use crate::client::ssh::Channels;
use crate::client::{AUTHORITY, Host};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Duplex for S {}

pub(super) struct Stream {
    io: Box<dyn Duplex>,
    reusable: bool,
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, task: &mut Context<'_>, output: &mut ReadBuf<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_read(task, output) }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, task: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> { Pin::new(&mut *self.io).poll_write(task, bytes) }

    fn poll_flush(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_flush(task) }

    fn poll_shutdown(mut self: Pin<&mut Self>, task: &mut Context<'_>) -> Poll<io::Result<()>> { Pin::new(&mut *self.io).poll_shutdown(task) }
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
    #[cfg(feature = "ssh")]
    pub(super) channels: Channels,
}

impl Dialer {
    pub(super) async fn dial(&self) -> Result<Stream, DockerError> {
        match &self.host {
            Host::Socket(path) | Host::VirtualMachine(path) => {
                let stream = UnixStream::connect(path).await.map_err(|source| DockerError::Unreachable { socket: path.to_path_buf(), source })?;
                Ok(Stream { io: Box::new(stream), reusable: true })
            }
            #[cfg(feature = "ssh")]
            Host::Ssh(client) => {
                let (stream, reusable) = self.channels.dial(client).await?;
                Ok(Stream { io: Box::new(stream), reusable })
            }
        }
    }
}

impl Service<Uri> for Dialer {
    type Response = TokioIo<Stream>;
    type Error = DialError;
    type Future = BoxFuture<'static, Result<Self::Response, Self::Error>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<Result<(), DialError>> { Poll::Ready(Ok(())) }

    fn call(&mut self, _: Uri) -> Self::Future {
        let dialer = self.clone();
        Box::pin(async move { dialer.dial().await.map(TokioIo::new).map_err(DialError::new) })
    }
}

#[derive(Debug)]
pub(super) struct DialError {
    description: String,
    cause: Mutex<Option<DockerError>>,
}

impl DialError {
    pub(super) fn new(cause: DockerError) -> Self { Self { description: cause.to_string(), cause: Mutex::new(Some(cause)) } }

    fn take(&self) -> Option<DockerError> { self.cause.lock().unwrap_or_else(PoisonError::into_inner).take() }
}

impl fmt::Display for DialError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.description.fmt(out) }
}

impl core::error::Error for DialError {}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn connect(dialer: &Dialer) -> Result<bollard::Docker, Error> {
    #[cfg(feature = "ssh")]
    const SSH_IDLE: usize = 8;
    let build = |idle| Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).pool_max_idle_per_host(idle).build(dialer.clone());
    #[cfg(feature = "ssh")]
    let (client, direct) = match dialer.host {
        Host::Ssh(_) => {
            let pooled = Arc::new(Mutex::new(Some(build(SSH_IDLE))));
            let held = Arc::downgrade(&pooled);
            dialer.channels.on_command(move || {
                if let Some(slot) = held.upgrade() {
                    slot.lock().unwrap_or_else(PoisonError::into_inner).take();
                }
            });
            (build(0), Some(pooled))
        }
        Host::Socket(_) | Host::VirtualMachine(_) => (build(usize::MAX), None),
    };
    #[cfg(not(feature = "ssh"))]
    let client = build(usize::MAX);
    let send = move |request: BollardRequest| {
        #[cfg(feature = "ssh")]
        let client = direct.as_ref().and_then(|slot| slot.lock().unwrap_or_else(PoisonError::into_inner).clone()).unwrap_or_else(|| client.clone());
        #[cfg(not(feature = "ssh"))]
        let client = client.clone();
        async move {
            let uri = request.uri().clone();
            let response = match request.extensions().get::<Duration>().copied() {
                Some(limit) => timeout(limit, client.request(request)).await.map_err(|source| io::Error::other(DockerError::TimedOut { subject: uri.path().to_owned(), source }))?,
                None => client.request(request).await,
            };
            response.map_err(|error| Error::from(carried(&error).map_or_else(|| io::Error::other(error), io::Error::other)))
        }
    };
    bollard::Docker::connect_with_custom_transport(send, Some(format!("http://{AUTHORITY}")), u64::MAX, API_DEFAULT_VERSION)
}

pub(crate) fn carried(error: &(dyn core::error::Error + 'static)) -> Option<DockerError> {
    core::iter::successors(Some(error), |cause| cause.source()).find_map(|cause| {
        let cause = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref).map_or(cause, |inner| inner);
        cause.downcast_ref::<DialError>().and_then(DialError::take)
    })
}
