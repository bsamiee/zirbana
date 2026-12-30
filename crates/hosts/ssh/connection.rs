use core::{future::ready, iter, num::NonZero, time::Duration};
use std::{borrow::Cow, io, sync::Arc};

use russh::client::{self, Handle};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::{AlgorithmKind, Disconnect, Preferred, keys::PublicKey};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Semaphore;
use tokio::time::{Instant, timeout};
use tokio_io_timeout::TimeoutStream;
use tokio_util::task::TaskTracker;

use crate::authentication::Auth;
use crate::errors::SshError;
use crate::host_keys::{HostKeys, Trust};
use crate::transport::{CancellableStream, Handler, Transport};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub host: Arc<str>,
    pub port: NonZero<u16> = const { NonZero::new(22).unwrap() },
    pub user: Arc<str>,
    pub auth: Auth,
    pub trust: Trust,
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

    async fn sign_in(&self, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<(Handle<Handler>, Arc<Transport>), SshError> {
        let extensions = [EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT].into_iter().filter(|name| !self.preferred.kex.contains(name));
        let kex = iter::chain(self.preferred.kex.iter().copied(), extensions).collect();
        let mut protocol = client::Config::default();
        protocol.preferred = self.trust.preferred(Preferred { kex, ..self.preferred.clone() });
        protocol.keepalive_interval = self.keepalive;
        protocol.keepalive_max = self.unanswered.get() as usize;
        let mut stream = TimeoutStream::new(stream);
        stream.set_write_timeout(self.keepalive.and_then(|interval| interval.checked_mul(self.unanswered.get())));
        let transport = Arc::new(Transport::new(self.host.clone(), self.trust.clone()));
        let abandoned = transport.ended.clone().drop_guard();
        let connected = client::connect_stream(Arc::new(protocol), CancellableStream::new(stream, transport.clone()), Handler::new(transport.clone())).await;
        let mut handle = connected.map_err(|error| transport.handshake_failure(error))?;
        self.auth.login(&mut handle, &self.user, &transport).await?;
        drop(abandoned.disarm());
        Ok((handle, transport))
    }
}

// --- [CONNECTIONS]

#[derive(Clone, derive_more::Debug)]
#[debug("Connection({}@{}:{})", _0.config.user, _0.config.host, _0.config.port)]
pub struct Connection(pub(crate) Arc<Established>);

pub(crate) struct Established {
    pub(crate) handle: Handle<Handler>,
    pub(crate) transport: Arc<Transport>,
    pub(crate) session_slots: Arc<Semaphore>,
    pub(crate) session_cleanup: TaskTracker,
    config: ClientConfig,
    host_key: PublicKey,
    login_time: Duration,
}

impl Connection {
    pub async fn open(config: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> { Self::establish(&config, ready(Ok(stream))).await }

    pub(crate) async fn establish<Stream: AsyncRead + AsyncWrite + Send + 'static>(config: &ClientConfig, stream: impl Future<Output = Result<Stream, SshError>>) -> Result<Self, SshError> {
        let signing_in = Box::pin(async {
            let stream = stream.await?;
            let started = Instant::now();
            config.sign_in(stream).await.map(|(handle, transport)| (handle, transport, started.elapsed()))
        });
        let (handle, transport, login_time) = timeout(config.timeout, signing_in).await.map_err(|elapsed| config.unreached(elapsed.into()))??;
        let host_key = transport.host_key()?;
        let trust = config.trust.clone().succeeding(Some(HostKeys { keys: vec![host_key.clone()], .. }.into()));
        let session_slots = Arc::new(Semaphore::new(config.max_sessions.get().min(Semaphore::MAX_PERMITS)));
        let config = ClientConfig { trust, ..config.clone() };
        Ok(Self(Arc::new(Established { handle, transport, session_slots, session_cleanup: TaskTracker::new(), config, host_key, login_time })))
    }

    #[must_use]
    pub fn config(&self) -> &ClientConfig { &self.0.config }

    #[must_use]
    pub fn host(&self) -> &str { &self.0.config.host }

    #[must_use]
    pub fn port(&self) -> NonZero<u16> { self.0.config.port }

    #[must_use]
    pub fn user(&self) -> &str { &self.0.config.user }

    #[must_use]
    pub fn auth(&self) -> &Auth { &self.0.config.auth }

    #[must_use]
    pub fn host_key(&self) -> &PublicKey { &self.0.host_key }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.0.transport.ended.is_cancelled() || self.0.handle.is_closed() }

    pub(crate) async fn answers(&self) -> bool {
        const RETRANSMISSION_TIMEOUT: Duration = Duration::from_secs(1);
        let answered = timeout(self.0.login_time.max(RETRANSMISSION_TIMEOUT), self.0.handle.send_ping()).await;
        answered.is_ok_and(|ping| ping.is_ok()) && !self.is_closed()
    }

    pub async fn disconnect(&self) {
        let Established { config, handle, transport, session_slots, session_cleanup, .. } = self.0.as_ref();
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
