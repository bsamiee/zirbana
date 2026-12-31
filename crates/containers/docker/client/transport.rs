use core::time::Duration;
use std::{io, sync::Arc, sync::OnceLock};

use bollard::{API_DEFAULT_VERSION, BollardRequest, errors::Error};
use futures::future::{BoxFuture, OptionFuture};
use futures::{FutureExt, TryFutureExt};
use http::{Method, Uri};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use tokio::sync::Notify;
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
    pub(super) accepted: Option<Arc<Notify>>,
    #[debug(skip)]
    pub(super) fence: Option<Arc<dyn Fn() -> BoxFuture<'static, io::Result<()>> + Send + Sync>>,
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
