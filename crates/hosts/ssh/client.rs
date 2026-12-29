use core::{cmp::Reverse, fmt, iter, num::NonZero, time::Duration};
use std::sync::{Arc, Weak, nonpoison};
use std::{borrow::Cow, io, path::PathBuf};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::join_all;
use itertools::Itertools;
use russh::client::{self, Handle};
use russh::kex::{EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT, EXTENSION_SUPPORT_AS_CLIENT};
use russh::{AlgorithmKind, Disconnect, Preferred, keys::PublicKey};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Mutex, Semaphore};
use tokio::time::{sleep, timeout};
use tokio_io_timeout::TimeoutStream;
use tokio_util::{either::Either, task::TaskTracker};

use crate::authentication::Auth;
use crate::connection::{CancellableStream, ConnectionState, Handler};
use crate::errors::SshError;
use crate::forwarding::Target;
use crate::host_keys::Trust;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONFIGURATION]

#[derive(Clone, Debug)]
pub struct ClientConfig {
    pub host: Arc<str>,
    pub port: NonZero<u16> = const { NonZero::new(22).unwrap() },
    pub user: Arc<str>,
    pub auth: Auth,
    pub trust: Trust = Trust::Known,
    pub known_hosts: Vec<PathBuf> = Vec::new(),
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

    fn unreached(&self, source: io::Error) -> SshError { SshError::Unreached { host: self.host.to_string(), port: self.port, source } }

    async fn within<T>(&self, connecting: impl Future<Output = Result<T, SshError>>) -> Result<T, SshError> {
        timeout(self.timeout, connecting).await.map_err(|elapsed| self.unreached(elapsed.into()))?
    }

    async fn sign_in(&self, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<(Handle<Handler>, Arc<ConnectionState>), SshError> {
        let host_keys = self.trust.resolve(self.known_hosts.iter().cloned(), self.host.clone(), self.port).await?;
        let extensions = [EXTENSION_SUPPORT_AS_CLIENT, EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT].into_iter().filter(|name| !self.preferred.kex.contains(name));
        let kex = iter::chain(self.preferred.kex.iter().copied(), extensions).collect();
        let mut protocol = client::Config::default();
        protocol.preferred = host_keys.preferred(Preferred { kex, ..self.preferred.clone() });
        protocol.keepalive_interval = self.keepalive;
        protocol.keepalive_max = self.unanswered.get() as usize;
        let mut stream = TimeoutStream::new(stream);
        stream.set_write_timeout(self.keepalive.and_then(|interval| interval.checked_mul(self.unanswered.get())));
        let state = Arc::new(ConnectionState::new(self.host.clone(), self.trust.clone(), host_keys));
        let abandoned = state.ended.clone().drop_guard();
        let connected = client::connect_stream(Arc::new(protocol), CancellableStream::new(stream, state.clone()), Handler::new(state.clone())).await;
        let mut handle = connected.map_err(|error| state.handshake_failure(error))?;
        self.auth.login(&mut handle, &self.user, &state).await?;
        drop(abandoned.disarm());
        Ok((handle, state))
    }
}

// --- [CLIENTS]

#[derive(Clone, derive_more::Debug)]
#[debug("Client({}@{}:{})", _0.config.user, _0.config.host, _0.config.port)]
pub struct Client(pub(crate) Arc<Connection>);

impl Client {
    pub async fn open(config: ClientConfig) -> Result<Self, SshError> { ConnectionGroup::default().open(config).await }

    pub async fn open_stream(config: ClientConfig, stream: impl AsyncRead + AsyncWrite + Send + 'static) -> Result<Self, SshError> {
        let (handle, state) = config.within(Box::pin(config.sign_in(stream))).await?;
        Self::new(ClientConfig { jump: None, ..config }, handle, state, ConnectionGroup::default(), None)
    }

    pub async fn reconnect(&self) -> Result<Self, SshError> { Self::dial(self.0.config.clone(), self.0.group.clone(), self.replacement()?.clone()).await }

    pub async fn authenticate(&self, auth: Auth) -> Result<Self, SshError> {
        self.replacement()?;
        self.0.group.open(ClientConfig { auth, ..self.0.config.clone() }).await
    }

    async fn replace(&self) -> Result<Self, SshError> {
        let mut replacement = self.replacement()?.lock().await;
        match replacement.upgrade().map(Self).filter(|client| !client.is_closed()) {
            Some(client) => Ok(client),
            None => self.reconnect().await.inspect(|client| *replacement = Arc::downgrade(&client.0)),
        }
    }

    fn replacement(&self) -> Result<&Arc<Mutex<Weak<Connection>>>, SshError> { self.0.replacement.as_ref().ok_or_else(|| SshError::CallerStream { host: self.host().to_owned() }) }

    async fn dial(config: ClientConfig, group: ConnectionGroup, replacement: Arc<Mutex<Weak<Connection>>>) -> Result<Self, SshError> {
        let target = Target::Tcp { host: config.host.clone(), port: config.port.get() };
        let connecting = async {
            let (stream, jump) = match &config.jump {
                None => (Either::Left(target.connect().await.map_err(|source| config.unreached(source))?), None),
                Some(jump) => match jump.direct(target.clone()).await {
                    Err(_) if jump.is_closed() => {
                        let jump = jump.replace().await?;
                        (Either::Right(jump.direct(target).await?), Some(jump))
                    }
                    opened => (Either::Right(opened?), Some(jump.clone())),
                },
            };
            config.sign_in(stream).await.map(|(handle, state)| (handle, state, jump))
        };
        let (handle, state, jump) = config.within(Box::pin(connecting)).await?;
        Self::new(ClientConfig { jump, ..config }, handle, state, group, Some(replacement))
    }

    fn new(config: ClientConfig, handle: Handle<Handler>, state: Arc<ConnectionState>, group: ConnectionGroup, replacement: Option<Arc<Mutex<Weak<Connection>>>>) -> Result<Self, SshError> {
        let key = state.host_key()?;
        let trust = if config.trust.accepts_any(&state.host_keys) { Trust::Recorded(key.clone()) } else { config.trust };
        let session_slots = Arc::new(Semaphore::new(config.max_sessions.get().min(Semaphore::MAX_PERMITS)));
        let connection = Arc::new(Connection { config: ClientConfig { trust, ..config }, key, handle, state, session_slots, session_cleanup: TaskTracker::new(), group, replacement });
        connection.group.add(&connection);
        Ok(Self(connection))
    }

    #[must_use]
    pub fn host(&self) -> &str { &self.0.config.host }

    #[must_use]
    pub fn port(&self) -> NonZero<u16> { self.0.config.port }

    #[must_use]
    pub fn user(&self) -> &str { &self.0.config.user }

    #[must_use]
    pub fn auth(&self) -> &Auth { &self.0.config.auth }

    #[must_use]
    pub fn host_key(&self) -> &PublicKey { &self.0.key }

    #[must_use]
    pub fn is_closed(&self) -> bool { self.0.state.ended.is_cancelled() || self.0.handle.is_closed() }

    fn jump_count(&self) -> usize { iter::successors(self.0.config.jump.as_ref(), |jump| jump.0.config.jump.as_ref()).count() }

    pub async fn disconnect(&self) {
        let Connection { config, handle, state, session_slots, session_cleanup, .. } = self.0.as_ref();
        let _ending = state.ended.drop_guard_ref();
        let leaving = async {
            session_slots.close();
            session_cleanup.close();
            session_cleanup.wait().await;
            drop(handle.disconnect(Disconnect::ByApplication, "", "").await);
            state.ended.cancelled().await;
            state.forwards.close();
            state.forwards.wait().await;
        };
        drop(timeout(config.timeout, leaving).await);
    }
}

#[derive(Clone, Debug, Default)]
pub struct ConnectionGroup(Arc<nonpoison::Mutex<Vec<Weak<Connection>>>>);

impl ConnectionGroup {
    pub async fn open(&self, config: ClientConfig) -> Result<Client, SshError> { Client::dial(config, self.clone(), Arc::default()).await }

    fn add(&self, connection: &Arc<Connection>) {
        let mut members = self.0.lock();
        members.retain(|member| member.strong_count() > 0);
        members.push(Arc::downgrade(connection));
    }

    pub async fn disconnect(&self) {
        let clients = self.0.lock().iter().filter_map(Weak::upgrade).map(Client).sorted_by_key(|client| Reverse(client.jump_count())).collect::<Vec<_>>();
        for level in clients.chunk_by(|left, right| left.jump_count() == right.jump_count()) {
            join_all(level.iter().map(Client::disconnect)).await;
        }
    }
}

pub(crate) struct Connection {
    config: ClientConfig,
    key: PublicKey,
    pub(crate) handle: Handle<Handler>,
    pub(crate) state: Arc<ConnectionState>,
    pub(crate) session_slots: Arc<Semaphore>,
    pub(crate) session_cleanup: TaskTracker,
    group: ConnectionGroup,
    replacement: Option<Arc<Mutex<Weak<Self>>>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn wait_for_login<Attempt, Failure>(limit: Duration, attempt: impl Fn() -> Attempt, is_early: impl Fn(&Failure) -> bool) -> Result<Client, Failure>
where
    Attempt: Future<Output = Result<Client, Failure>>,
    Failure: From<SshError> + fmt::Display,
{
    const LONGEST_PAUSE: Duration = Duration::from_secs(15);
    let mut refusal = None;
    let waiting = async {
        let mut pauses = ExponentialBuilder::default().with_max_delay(LONGEST_PAUSE).with_jitter().without_max_times().build();
        loop {
            match attempt().await {
                Err(error) if is_early(&error) => {
                    tracing::debug!(%error, "the host does not accept the login yet");
                    refusal = Some(error);
                }
                settled => break settled,
            }
            sleep(pauses.next().unwrap_or(LONGEST_PAUSE)).await;
        }
    };
    timeout(limit, waiting).await.unwrap_or_else(|_| Err(refusal.unwrap_or_else(|| SshError::LoginTimeout { limit }.into())))
}
