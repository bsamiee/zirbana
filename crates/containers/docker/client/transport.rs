use core::time::Duration;
use std::io;
use std::sync::{Arc, OnceLock};

use bollard::{API_DEFAULT_VERSION, BollardRequest, errors::Error};
use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, TryFutureExt};
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tower::service_fn;
use zirbana_machine::{Duplex, Machine, MachineError};
use zirbana_terminal::process::Process;

use crate::client::{Host, within};
use crate::errors::{ConnectionError, DockerError};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) trait EngineStream: Duplex {
    fn connected(&self) -> Connected { Connected::new() }
}

impl EngineStream for Box<dyn Duplex> {}

impl EngineStream for Process<ConnectionError> {
    fn connected(&self) -> Connected {
        let connected = Connected::new();
        connected.poison();
        connected
    }
}

impl Connection for Box<dyn EngineStream> {
    fn connected(&self) -> Connected { EngineStream::connected(&**self) }
}

#[derive(Clone, Default, derive_more::Debug)]
pub(super) struct RequestPolicy {
    pub(super) timeout: Option<Duration>,
    #[debug(skip)]
    pub(super) fence: Option<Arc<dyn Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync>>,
}

impl RequestPolicy {
    pub(super) async fn pass(&self) -> Result<(), DockerError> { OptionFuture::from(self.fence.as_ref().map(|fence| fence())).await.unwrap_or(Ok(())).map_err(DockerError::Fenced) }
}

#[derive(Debug, Clone)]
pub(super) struct Connector {
    pub(super) host: Host,
    is_direct: Arc<OnceLock<bool>>,
}

impl Connector {
    pub(super) fn new(host: Host) -> Self { Self { host, is_direct: Arc::default() } }

    pub(super) async fn open(&self) -> Result<Box<dyn EngineStream>, ConnectionError> {
        let socket = Arc::clone(&self.host.socket);
        let unreached = move |source| ConnectionError { socket: Arc::clone(&socket), source: Arc::new(source) };
        let machine = self.host.machine.current().await.map_err(&unreached)?;
        match self.channel(&machine).await.map_err(&unreached)? {
            Some(channel) => Ok(Box::new(channel)),
            None => Ok(Box::new(machine.hold(["docker", "system", "dial-stdio"]).await.map_err(&unreached)?.map_err(unreached))),
        }
    }

    async fn channel(&self, machine: &Machine) -> Result<Option<Box<dyn Duplex>>, MachineError> {
        let known = self.is_direct.get().copied();
        if known == Some(false) {
            return Ok(None);
        }
        match machine.connect(self.host.socket.to_path_buf()).await {
            Ok(channel) => {
                self.is_direct.get_or_init(|| true);
                Ok(Some(channel))
            }
            Err(MachineError::Connection(refusal)) if known.is_none() && refusal.is_channel_refused() => {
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
        let policy = request.extensions_mut().remove::<Arc<RequestPolicy>>().unwrap_or_default();
        let writes = !matches!(*request.method(), Method::GET | Method::HEAD);
        let timeout = policy.timeout.map(|limit| (limit, request.uri().clone()));
        let sent = client.request(request).map_err(|error| {
            let connection = unreached(&error).cloned().map(io::Error::from);
            Error::from(connection.unwrap_or_else(|| io::Error::new(io::ErrorKind::ConnectionAborted, error)))
        });
        async move {
            if writes {
                policy.pass().await.map_err(io::Error::from)?;
            }
            match timeout {
                Some((limit, uri)) => Ok(within(limit, uri.path(), sent).await.map_err(io::Error::from)?),
                None => sent.await,
            }
        }
    };
    bollard::Docker::connect_with_custom_transport(send, Some("http://api.moby.localhost"), u64::MAX, API_DEFAULT_VERSION)
}

fn unreached<'error>(error: &'error (dyn core::error::Error + 'static)) -> Option<&'error ConnectionError> {
    let error = error.downcast_ref::<io::Error>().and_then(io::Error::get_ref).map_or(error, |inner| inner);
    error.downcast_ref().or_else(|| error.source().and_then(unreached))
}
