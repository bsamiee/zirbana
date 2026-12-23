use core::fmt;
use core::task::{Context, Poll};
use core::time::Duration;
use std::io;
use std::sync::{Mutex, PoisonError};

use bollard::errors::Error;
use bollard::{API_DEFAULT_VERSION, BollardRequest};
use futures::future::BoxFuture;
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::time::timeout;
use tower_service::Service;

use crate::client::{AUTHORITY, Host};
use crate::errors::DockerError;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Duplex for S {}

impl Connection for Box<dyn Duplex> {
    fn connected(&self) -> Connected { Connected::new() }
}

#[derive(Debug, Clone)]
pub(super) struct Dialer {
    pub(super) host: Host,
    #[cfg(feature = "ssh")]
    pub(super) channels: crate::client::ssh::Channels,
}

impl Dialer {
    pub(super) async fn dial(&self) -> Result<Box<dyn Duplex>, DockerError> {
        match &self.host {
            Host::Socket(path) | Host::VirtualMachine(path) => {
                let stream = UnixStream::connect(path).await.map_err(|source| DockerError::Unreachable { socket: path.to_path_buf(), source })?;
                Ok(Box::new(stream))
            }
            #[cfg(feature = "ssh")]
            Host::Ssh(client) => Ok(Box::new(self.channels.dial(client).await?)),
        }
    }
}

impl Service<Uri> for Dialer {
    type Response = TokioIo<Box<dyn Duplex>>;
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

pub(super) fn connect(dialer: Dialer) -> Result<bollard::Docker, Error> {
    let idle = if matches!(dialer.host, Host::Socket(_) | Host::VirtualMachine(_)) { usize::MAX } else { 0 };
    let client = Client::builder(TokioExecutor::new()).pool_timer(TokioTimer::new()).pool_max_idle_per_host(idle).build(dialer);
    let send = move |request: BollardRequest| {
        let client = client.clone();
        async move {
            let uri = request.uri().clone();
            let limit = request.extensions().get::<Duration>().copied().or_else(|| {
                let operation = uri.path().rsplit('/').next();
                let upload = request.method() == Method::PUT && operation == Some("archive");
                (!upload && !matches!(operation, Some("wait" | "events" | "stop" | "load" | "build"))).then_some(Duration::from_mins(2))
            });
            let response = match limit {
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
