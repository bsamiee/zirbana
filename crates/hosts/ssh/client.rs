use core::{cmp::Reverse, fmt, iter, ops::Deref, time::Duration};
use std::sync::{Arc, Weak, nonpoison::Mutex};
use std::{collections::BTreeMap, ffi::OsStr};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::future::{BoxFuture, OptionFuture, join_all};
use tokio::sync::OnceCell;
use tokio::time::{sleep, timeout};
use tokio_util::either::Either;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};
use zirbana_terminal::process::Process;

use crate::authentication::Auth;
use crate::connection::{ClientConfig, Connection, Established};
use crate::endpoint::Endpoint;
use crate::errors::SshError;
use crate::sessions::{Program, launch};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CLIENTS]

#[derive(Clone, derive_more::Debug)]
#[debug("Client({:?})", _0.connection)]
pub struct Client(Arc<Login>);

struct Login {
    connection: Connection,
    jump: Option<Client>,
    host: Arc<Host>,
}

impl Deref for Client {
    type Target = Connection;

    fn deref(&self) -> &Connection { &self.0.connection }
}

impl Client {
    pub async fn open(config: ClientConfig) -> Result<Self, SshError> { Host::new(Arc::default()).open(Destination { config, .. }).await }

    pub async fn jump(&self, config: ClientConfig) -> Result<Self, SshError> { self.neighbor().open(Destination { config, jump: Some(self.clone()) }).await }

    pub async fn current(&self) -> Result<Self, Arc<SshError>> { if self.is_closed() { self.successor().await } else { Ok(self.clone()) } }

    pub async fn reconnect(&self) -> Result<Self, SshError> { self.0.host.open(self.destination()).await }

    pub async fn duplicate(&self) -> Result<Self, SshError> { self.0.host.sign_in(self.destination()).await }

    pub async fn authenticate(&self, auth: Auth) -> Result<Self, SshError> {
        let Destination { config, jump } = self.destination();
        self.neighbor().open(Destination { config: ClientConfig { auth, ..config }, jump }).await
    }

    pub fn background_task(&self) -> TaskTrackerToken { self.0.host.connections.background.token() }

    pub async fn hold(&self, command: impl IntoIterator<Item: AsRef<OsStr>>) -> Result<Process<SshError>, SshError> {
        let program = Program::command(command)?;
        let session = match self.spare_session() {
            Some(slot) => self.open_session(slot).await?,
            None => self.duplicate().await?.session().await?,
        };
        launch(session, program).await
    }

    fn destination(&self) -> Destination {
        let config = self.0.host.latest.lock().as_ref().map_or_else(|| self.config().clone(), |latest| latest.config.clone());
        Destination { config, jump: self.0.jump.clone() }
    }

    fn neighbor(&self) -> Arc<Host> { Host::new(self.0.host.connections.clone()) }

    fn successor(&self) -> BoxFuture<'_, Result<Self, Arc<SshError>>> { Box::pin(self.0.host.share(async { Ok(self.destination()) })) }
}

// --- [HOSTS]

#[derive(Clone, Debug)]
pub struct Destination {
    pub config: ClientConfig,
    pub jump: Option<Client> = None,
}

struct Host {
    latest: Mutex<Option<Latest>>,
    opening: Mutex<Weak<Opening>>,
    connections: Arc<Connections>,
}

struct Latest {
    config: ClientConfig,
    login: Weak<Login>,
}

#[derive(Default)]
struct Opening(OnceCell<Result<Client, Arc<SshError>>>);

impl Host {
    fn new(connections: Arc<Connections>) -> Arc<Self> { Arc::new(Self { latest: Mutex::default(), opening: Mutex::default(), connections }) }

    fn client(&self) -> Option<Client> { self.latest.lock().as_ref().and_then(|latest| latest.login.upgrade()).map(Client).filter(|client| !client.is_closed()) }

    async fn share<Failure: From<Arc<SshError>>>(self: &Arc<Self>, resolving: impl Future<Output = Result<Destination, Failure>>) -> Result<Client, Failure> {
        let current = self.client();
        if let Some(client) = &current
            && client.answers().await
        {
            return Ok(client.clone());
        }
        let is_other = |client: &Client| current.as_ref().is_none_or(|silent| !Arc::ptr_eq(&silent.0, &client.0));
        let opening = self.opening();
        let opened = opening.0.get_or_try_init(async || match self.client().filter(is_other) {
            Some(client) => Ok(Ok(client)),
            None => {
                let destination = resolving.await?;
                Ok::<_, Failure>(self.open(destination).await.map_err(Arc::new))
            }
        });
        Ok(opened.await?.clone()?)
    }

    fn opening(&self) -> Arc<Opening> {
        let mut current = self.opening.lock();
        current.upgrade().filter(|opening| !opening.0.initialized()).unwrap_or_else(|| {
            let opening = Arc::default();
            *current = Arc::downgrade(&opening);
            opening
        })
    }

    async fn open(self: &Arc<Self>, Destination { config, jump }: Destination) -> Result<Client, SshError> {
        let former = self.latest.lock().as_ref().map(|latest| latest.config.trust.clone());
        let client = self.sign_in(Destination { config: ClientConfig { trust: config.trust.succeeding(former), ..config }, jump }).await?;
        *self.latest.lock() = Some(Latest { config: client.config().clone(), login: Arc::downgrade(&client.0) });
        Ok(client)
    }

    async fn sign_in(self: &Arc<Self>, Destination { config, jump }: Destination) -> Result<Client, SshError> {
        let jumps = iter::successors(jump.as_ref(), |jump| jump.0.jump.as_ref());
        let limit = jumps.clone().map(|jump| jump.config().timeout).fold(config.timeout, Duration::saturating_add);
        let (depth, passing) = (jumps.count(), OptionFuture::from(jump.as_ref().map(Client::successor)));
        let passed = timeout(limit, passing).await.map_err(|elapsed| config.unreached(elapsed.into()))?.transpose();
        let jump = passed.map_err(|source| SshError::Jump { host: config.host.to_string(), jump: jump.as_ref().map_or_default(|jump| jump.host().to_owned()), source })?;
        let address = Endpoint::Tcp { host: config.host.clone(), port: config.port.get() };
        let reaching = async {
            match &jump {
                None => address.connect().await.map(Either::Left).map_err(|source| config.unreached(source)),
                Some(jump) => jump.direct(address).await.map(Either::Right),
            }
        };
        let connection = Connection::establish(&config, reaching).await?;
        self.connections.add(depth, &connection);
        Ok(Client(Arc::new(Login { connection, jump, host: self.clone() })))
    }
}

// --- [POOLS]

#[derive(Clone, derive_more::Debug)]
#[debug("Pool")]
pub struct Pool<Key> {
    hosts: Arc<Mutex<BTreeMap<Key, Arc<Host>>>>,
    connections: Arc<Connections>,
}

impl<Key> Default for Pool<Key> {
    fn default() -> Self { Self { hosts: Arc::default(), connections: Arc::default() } }
}

impl<Key: Ord> Pool<Key> {
    pub async fn open<Failure: From<Arc<SshError>>>(&self, host: Key, resolving: impl Future<Output = Result<Destination, Failure>>) -> Result<Client, Failure> {
        let host = self.hosts.lock().entry(host).or_insert_with(|| Host::new(self.connections.clone())).clone();
        host.share(resolving).await
    }

    pub async fn disconnect(&self) {
        self.connections.background.close();
        self.connections.background.wait().await;
        let levels = self.connections.levels.lock().clone();
        for level in levels.into_values() {
            join_all(level.iter().filter_map(Weak::upgrade).map(async |connection| Connection(connection).disconnect().await)).await;
        }
    }
}

#[derive(Default)]
struct Connections {
    levels: Mutex<BTreeMap<Reverse<usize>, Vec<Weak<Established>>>>,
    background: TaskTracker,
}

impl Connections {
    fn add(&self, jumps: usize, connection: &Connection) {
        let mut levels = self.levels.lock();
        let level = levels.entry(Reverse(jumps)).or_default();
        level.retain(|connection| connection.strong_count() > 0);
        level.push(Arc::downgrade(&connection.0));
    }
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
