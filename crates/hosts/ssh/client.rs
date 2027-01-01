use core::net::Ipv4Addr;
use core::{fmt, future::ready, iter, num::NonZero, time::Duration};
use std::{borrow::Cow, io, sync::Arc};

use backon::{BackoffBuilder, ExponentialBuilder};
use russh::client::{self, Handle, Msg};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::{AlgorithmKind, Channel, Disconnect, Preferred, keys::PublicKey};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep, timeout};
use tokio_io_timeout::TimeoutStream;
use tokio_util::task::TaskTracker;

use crate::authentication::Auth;
use crate::endpoint::Endpoint;
use crate::errors::SshError;
use crate::host_keys::HostKeys;
use crate::pool::Host;
use crate::transport::{CancellableStream, Handler, Transport};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub host: Arc<str>,
    pub port: NonZero<u16> = const { NonZero::new(22).unwrap() },
    pub user: Arc<str>,
    pub auth: Auth,
    pub trust: HostKeys,
    pub jump: Option<Client> = None,
    pub timeout: Duration = Duration::from_secs(30),
    pub keepalive: Option<Duration> = Some(Duration::from_secs(15)),
    pub unanswered: NonZero<u32> = const { NonZero::new(3).unwrap() },
    pub max_sessions: NonZero<usize> = const { NonZero::new(10).unwrap() },
    pub preferred: Preferred = Preferred::DEFAULT,
}

impl ClientConfig {
    pub fn prefer(self, kind: &AlgorithmKind, names: impl IntoIterator<Item: AsRef<str>>) -> Result<Self, SshError> {
        fn select<T: Clone>(names: impl IntoIterator<Item: AsRef<str>>, defaults: Cow<'static, [T]>, find: impl Fn(&str) -> Option<T>) -> Result<Cow<'static, [T]>, SshError> {
            let algorithms = names.into_iter().map(|name| find(name.as_ref()).ok_or_else(|| SshError::Algorithm { name: name.as_ref().to_owned() }));
            let selected = algorithms.collect::<Result<Vec<_>, _>>()?;
            Ok(Some(selected).filter(|selected| !selected.is_empty()).map_or(defaults, Cow::Owned))
        }
        let Self { preferred, .. } = self;
        let preferred = match kind {
            AlgorithmKind::Kex => Preferred { kex: select(names, preferred.kex, |name| name.try_into().ok())?, ..preferred },
            AlgorithmKind::Key => Preferred { key: select(names, preferred.key, |name| Preferred::DEFAULT.key.iter().find(|known| known.as_str() == name).cloned())?, ..preferred },
            AlgorithmKind::Cipher => Preferred { cipher: select(names, preferred.cipher, |name| name.try_into().ok())?, ..preferred },
            AlgorithmKind::Mac => Preferred { mac: select(names, preferred.mac, |name| name.try_into().ok())?, ..preferred },
            AlgorithmKind::Compression => Preferred { compression: select(names, preferred.compression, |name| name.try_into().ok())?, ..preferred },
        };
        Ok(Self { preferred, ..self })
    }

    pub(crate) fn unreached(&self, source: io::Error) -> SshError { SshError::Unreached { host: self.host.to_string(), port: self.port, source } }

    fn protocol(&self) -> client::Config {
        let extensions = [EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT].into_iter().filter(|name| !self.preferred.kex.contains(name));
        let kex = iter::chain(self.preferred.kex.iter().copied(), extensions).collect();
        let mut protocol = client::Config::default();
        protocol.preferred = self.trust.preferred(Preferred { kex, ..self.preferred.clone() });
        protocol.keepalive_interval = self.keepalive;
        protocol.keepalive_max = self.unanswered.get() as usize;
        protocol
    }
}

#[derive(Clone, derive_more::Debug)]
#[debug("Client({}@{}:{})", self.config().user, self.config().host, self.config().port)]
pub struct Client(pub(crate) Arc<Connection>);

impl Client {
    pub async fn open(config: ClientConfig) -> Result<Self, SshError> {
        let connections = config.jump.as_ref().map_or_default(|jump| jump.0.host.connections.clone());
        Host::new(connections).open(config).await
    }

    pub async fn connect_stream(config: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> {
        Self::establish(&Host::new(Arc::default()), &config, ready(Ok(stream))).await
    }

    pub(crate) async fn establish<Stream: AsyncRead + AsyncWrite + Send + 'static>(
        host: &Arc<Host>,
        config: &ClientConfig,
        reaching: impl Future<Output = Result<Stream, SshError>>,
    ) -> Result<Self, SshError> {
        let transport = Arc::new(Transport::new(config));
        let abandoned = transport.ended.clone().drop_guard();
        let signing_in = Box::pin(async {
            let mut stream = TimeoutStream::new(reaching.await?);
            stream.set_write_timeout(config.keepalive.and_then(|interval| interval.checked_mul(config.unanswered.get())));
            let started = Instant::now();
            let connected = client::connect_stream(Arc::new(config.protocol()), CancellableStream::new(stream, transport.clone()), Handler::new(transport.clone())).await;
            let mut handle = connected.map_err(|error| transport.handshake_failure(error))?;
            config.auth.login(&mut handle, &transport, &config.user).await?;
            Ok::<_, SshError>((handle, started.elapsed()))
        });
        let (handle, login_time) = timeout(config.timeout, signing_in).await.map_err(|elapsed| config.unreached(elapsed.into()))??;
        let host_key = transport.host_key.get().cloned().ok_or(russh::Error::UnknownKey)?;
        let session_slots = Arc::new(Semaphore::new(config.max_sessions.get().min(Semaphore::MAX_PERMITS)));
        drop(abandoned.disarm());
        let config = ClientConfig { trust: config.trust.clone().succeeding(host_key.clone().into()), ..config.clone() };
        Ok(Self(Arc::new(Connection { handle, transport, session_slots, session_cleanup: TaskTracker::new(), host: host.clone(), config, host_key, login_time })))
    }

    pub fn config(&self) -> &ClientConfig { &self.0.config }
    pub fn host_key(&self) -> &PublicKey { &self.0.host_key }
    pub fn is_closed(&self) -> bool { self.0.transport.ended.is_cancelled() || self.0.handle.is_closed() }

    pub(crate) async fn answers(&self) -> bool {
        const RETRANSMISSION_TIMEOUT: Duration = Duration::from_secs(1);
        let answered = timeout(self.0.login_time.max(RETRANSMISSION_TIMEOUT), self.0.handle.send_ping()).await;
        answered.is_ok_and(|ping| ping.is_ok()) && !self.is_closed()
    }

    pub(crate) async fn open_channel(&self, target: Option<Endpoint>) -> Result<Channel<Msg>, SshError> {
        let Connection { handle, transport, .. } = &*self.0;
        let opened = match &target {
            None => handle.channel_open_session().await,
            Some(Endpoint::Tcp { host, port }) => handle.channel_open_direct_tcpip(host.as_ref(), u32::from(*port), Ipv4Addr::LOCALHOST.to_string(), 0).await,
            Some(Endpoint::Unix(path)) => handle.channel_open_direct_streamlocal(path.display().to_string()).await,
        };
        match opened {
            Err(russh::Error::ChannelOpenFailure(reason)) => Err(SshError::ChannelOpen { host: transport.host.to_string(), target, reason }),
            opened => transport.check(opened).await,
        }
    }

    pub async fn disconnect(&self) {
        let Connection { handle, transport, session_slots, session_cleanup, config, .. } = &*self.0;
        let _ending = transport.ended.drop_guard_ref();
        let leaving = async {
            session_slots.close();
            session_cleanup.close();
            session_cleanup.wait().await;
            drop(handle.disconnect(Disconnect::ByApplication, "", "").await);
            transport.ended.cancelled().await;
            transport.tasks.close();
            transport.tasks.wait().await;
        };
        drop(timeout(config.timeout, leaving).await);
    }
}

pub(crate) struct Connection {
    pub(crate) handle: Handle<Handler>,
    pub(crate) transport: Arc<Transport>,
    pub(crate) session_slots: Arc<Semaphore>,
    pub(crate) session_cleanup: TaskTracker,
    pub(crate) host: Arc<Host>,
    config: ClientConfig,
    host_key: PublicKey,
    login_time: Duration,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait_for_login<Login, Failure: From<SshError> + fmt::Display>(
    limit: Duration,
    attempt: impl AsyncFn() -> Result<Login, Failure>,
    is_early: impl Fn(&Failure) -> bool,
) -> Result<Login, Failure> {
    let mut refusal = SshError::LoginTimeout { limit }.into();
    let mut pauses = ExponentialBuilder::default().with_max_delay(Duration::from_secs(15)).with_jitter().without_max_times().build();
    let signing_in = async {
        loop {
            refusal = match attempt().await {
                Err(error) if is_early(&error) => error,
                settled => break settled,
            };
            tracing::debug!(error = %refusal, "the host does not accept the login yet");
            sleep(pauses.next().unwrap_or_default()).await;
        }
    };
    let settled = timeout(limit, signing_in).await;
    settled.unwrap_or(Err(refusal))
}
