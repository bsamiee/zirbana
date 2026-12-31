use core::{cmp::Reverse, iter, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, Weak, nonpoison::Mutex};

use futures::future::{BoxFuture, OptionFuture, join_all};
use itertools::Itertools;
use tokio::sync::OnceCell;
use tokio::time::timeout;
use tokio_util::either::Either;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};

use crate::client::{Client, ClientConfig, Connection};
use crate::endpoint::Endpoint;
use crate::errors::SshError;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

pub(crate) struct Host {
    latest: Mutex<Option<Latest>>,
    opening: Mutex<Weak<OnceCell<Result<Client, Arc<SshError>>>>>,
    pub(crate) connections: Arc<Connections>,
}

struct Latest {
    config: ClientConfig,
    connection: Weak<Connection>,
}

impl Host {
    pub(crate) fn new(connections: Arc<Connections>) -> Arc<Self> { Arc::new(Self { latest: Mutex::default(), opening: Mutex::default(), connections }) }

    fn client(&self) -> Option<Client> { self.latest.lock().as_ref().and_then(|latest| latest.connection.upgrade()).map(Client).filter(|client| !client.is_closed()) }

    async fn share<Failure: From<Arc<SshError>>>(self: &Arc<Self>, resolving: impl Future<Output = Result<ClientConfig, Failure>>) -> Result<Client, Failure> {
        let current = self.client();
        if let Some(client) = &current
            && client.answers().await
        {
            return Ok(client.clone());
        }
        let is_other = |client: &Client| current.as_ref().is_none_or(|silent| !Arc::ptr_eq(&silent.0, &client.0));
        let opening = {
            let mut latest = self.opening.lock();
            latest.upgrade().filter(|opening| !opening.initialized()).unwrap_or_else(|| {
                let opening = Arc::default();
                *latest = Arc::downgrade(&opening);
                opening
            })
        };
        let opened = opening.get_or_try_init(async || match self.client().filter(is_other) {
            Some(client) => Ok(Ok(client)),
            None => {
                let config = resolving.await?;
                Ok::<_, Failure>(self.open(config).await.map_err(Arc::new))
            }
        });
        Ok(opened.await?.clone()?)
    }

    pub(crate) async fn open(self: &Arc<Self>, config: ClientConfig) -> Result<Client, SshError> {
        let former = self.latest.lock().as_ref().map_or_default(|latest| latest.config.trust.clone());
        let client = self.sign_in(ClientConfig { trust: config.trust.succeeding(former), ..config }).await?;
        *self.latest.lock() = Some(Latest { config: ClientConfig { jump: None, ..client.config().clone() }, connection: Arc::downgrade(&client.0) });
        Ok(client)
    }

    async fn sign_in(self: &Arc<Self>, config: ClientConfig) -> Result<Client, SshError> {
        let limit = config.jump.iter().flat_map(Client::way).map(|hop| hop.config().timeout).fold(config.timeout, Duration::saturating_add);
        let passing = config.jump.as_ref().map(async |jump| {
            let passed = timeout(limit, jump.successor()).await.map_err(|elapsed| config.unreached(elapsed.into()))?;
            passed.map_err(|source| SshError::Jump { host: config.host.to_string(), jump: jump.config().host.to_string(), source })
        });
        let jump = OptionFuture::from(passing).await.transpose()?;
        let config = ClientConfig { jump, ..config };
        let address = Endpoint::Tcp { host: config.host.clone(), port: config.port.get() };
        let reaching = async {
            match &config.jump {
                None => address.connect().await.map(Either::Left).map_err(|source| config.unreached(source)),
                Some(jump) => jump.direct(address).await.map(Either::Right),
            }
        };
        let client = Client::establish(self, &config, reaching).await?;
        let mut opened = self.connections.opened.lock();
        opened.retain(|connection| connection.strong_count() > 0);
        opened.push(Arc::downgrade(&client.0));
        drop(opened);
        Ok(client)
    }
}

// --- [POOLS]

#[derive(Clone, derive_more::Debug)]
#[debug("Pool")]
pub struct Pool<Key> {
    hosts: Arc<Mutex<BTreeMap<Key, Arc<Host>>>>,
    connections: Arc<Connections>,
}

#[derive(Default)]
pub(crate) struct Connections {
    opened: Mutex<Vec<Weak<Connection>>>,
    background: TaskTracker,
}

impl<Key> Default for Pool<Key> {
    fn default() -> Self { Self { hosts: Arc::default(), connections: Arc::default() } }
}

impl<Key: Ord> Pool<Key> {
    pub async fn open<Failure: From<Arc<SshError>>>(&self, host: Key, resolving: impl Future<Output = Result<ClientConfig, Failure>>) -> Result<Client, Failure> {
        let host = self.hosts.lock().entry(host).or_insert_with(|| Host::new(self.connections.clone())).clone();
        host.share(resolving).await
    }

    pub async fn disconnect(&self) {
        let Connections { opened, background } = &*self.connections;
        background.close();
        background.wait().await;
        let distance = |client: &Client| Reverse(client.way().count());
        let opened = opened.lock().iter().filter_map(Weak::upgrade).map(Client).sorted_by_key(distance).collect::<Vec<_>>();
        for level in opened.chunk_by(|client, next| distance(client) == distance(next)) {
            join_all(level.iter().map(Client::disconnect)).await;
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Client {
    pub async fn current(&self) -> Result<Self, Arc<SshError>> { if self.is_closed() { self.successor().await } else { Ok(self.clone()) } }

    pub async fn reconnect(&self) -> Result<Self, SshError> { self.0.host.open(self.destination()).await }

    pub(crate) async fn duplicate(&self) -> Result<Self, SshError> { self.0.host.sign_in(self.destination()).await }

    pub fn background_task(&self) -> TaskTrackerToken { self.0.host.connections.background.token() }

    fn destination(&self) -> ClientConfig {
        let latest = self.0.host.latest.lock().as_ref().map_or_else(|| self.config().clone(), |latest| latest.config.clone());
        ClientConfig { jump: self.config().jump.clone(), ..latest }
    }

    fn successor(&self) -> BoxFuture<'_, Result<Self, Arc<SshError>>> { Box::pin(self.0.host.share(async { Ok(self.destination()) })) }

    fn way(&self) -> impl Iterator<Item = &Self> { iter::successors(Some(self), |client| client.config().jump.as_ref()) }
}
