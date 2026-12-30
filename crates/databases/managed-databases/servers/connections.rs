use core::future::ready;
use core::{ops::RangeInclusive, time::Duration};
use std::collections::BTreeMap;
#[cfg(feature = "aws")]
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, future::join};
#[cfg(feature = "aws")]
use futures::{TryStreamExt, future::join_all};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
#[cfg(feature = "aws")]
use tokio::net::lookup_host;
use uuid::Uuid;
use zirbana_accounts::{Deadline, Discovery, ObjectReference, Observation, ProviderError, Refusal, Supplier};

use super::copying::{Backup, Copying};
use super::orders::{AdministratorSource, Change, Login, Point, Request};
use super::{AdministratorLogin, Endpoint, Route, Server};

// --- [VALUES] --------------------------------------------------------------------------

const UNNAMED: &str = "its supplier names no administrator. The credential in use needs the right to read the connection of the server";

pub(super) const UNRECORDED: &str = "its supplier never returns the password of its administrator, and none is recorded";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[async_trait]
pub trait Access: Supplier<Server> {
    fn encodes(&self, _: &Request<'_>) -> Result<(), ProviderError> { Ok(()) }

    // --- [CONNECTIONS]

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> { find_endpoint(self.list(), name).await }

    async fn connection(&self, server: &Observation<Server>, route: Route<'_>, principal: Option<Principal<'_>>) -> Result<Connection, ProviderError> {
        let endpoint = server.observed.endpoint(route).ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))?;
        let signing = async {
            match principal {
                Some(principal) => self.login(server, endpoint, principal).await,
                None => Ok(None),
            }
        };
        let (login, trust) = join(signing, self.trust(server)).await;
        Ok(Connection { endpoint: endpoint.clone(), login: login?, trust: trust? })
    }

    async fn login(&self, server: &Observation<Server>, endpoint: &Endpoint, principal: Principal<'_>) -> Result<Option<Login>, ProviderError>;

    async fn trust(&self, server: &Observation<Server>) -> Result<Trust, ProviderError>;

    async fn reset_administrator(&self, server: &Observation<Server>, _: &str, _: Option<&SecretString>, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&server.identity.id, Refusal::Unsupported("administrator password reset")))
    }

    // --- [COPIES]

    fn copying(&self, server: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError>;

    async fn backups(&self, server: &str) -> Result<Vec<Backup>, ProviderError>;

    async fn latest(&self, server: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError>;

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError>;

    async fn parameters(&self, _: &Observation<Server>) -> Result<BTreeMap<String, String>, ProviderError> { Ok(BTreeMap::new()) }

    async fn configure(&self, server: &Observation<Server>, parameters: &BTreeMap<String, String>, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        parameters.is_empty().ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::Unsupported("server parameters are set nowhere but at the supplier")))
    }
}

impl dyn Access + '_ {
    pub fn supports(&self, request: &Request<'_>) -> Result<(), ProviderError> {
        let refusal = request.refusal(self.capabilities());
        refusal.map_or(Ok(()), |refusal| Err(self.provider().refuse(request.name, refusal)))?;
        self.encodes(request)
    }

    pub async fn administrator(&self, server: &Observation<Server>, route: Route<'_>, password: Option<&SecretString>) -> Result<Administrator, ProviderError> {
        let refuse = |reason| self.provider().refuse(&server.identity.id, Refusal::State(reason));
        let AdministratorLogin { user, database, password: source } = server.observed.administrator.as_ref().ok_or_else(|| refuse(UNNAMED))?;
        let connection = self.connection(server, route, Some(Principal::Administrator)).await?;
        let recorded = || password.map(|password| Login { user: user.clone(), password: password.clone() });
        let login = connection.login.clone().or_else(recorded).ok_or_else(|| {
            refuse(match source {
                AdministratorSource::Caller => UNRECORDED,
                AdministratorSource::SecretStore | AdministratorSource::Supplier => "its supplier returned no password. The credential in use needs the right to read the credentials of databases",
            })
        })?;
        Ok(Administrator { connection, login, database: database.clone() })
    }

    pub async fn issue_administrator(&self, reference: &ObjectReference, route: Route<'_>, password: Option<&SecretString>, request: Uuid, within: Duration) -> Result<Administrator, ProviderError> {
        let (servers, deadline, source) = (self as &dyn Supplier<Server>, Deadline::after(within), self.capabilities().administrator);
        let change = Change { managed_administrator: source == AdministratorSource::SecretStore, .. };
        let server = servers.settle(reference, &change, request, deadline.left()).await?;
        match source {
            AdministratorSource::SecretStore => (),
            AdministratorSource::Caller | AdministratorSource::Supplier => {
                let administrator = server.observed.administrator.as_ref().ok_or_else(|| self.provider().refuse(&reference.identity.id, Refusal::State(UNNAMED)))?;
                self.reset_administrator(&server, &administrator.user, password, request, deadline.left()).await?;
            }
        }
        self.administrator(&server, route, password).await
    }
}

// --- [LOGINS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal<'input> {
    Administrator,
    Identity(&'input str),
}

#[derive(Debug)]
pub struct Connection {
    pub endpoint: Endpoint,
    pub login: Option<Login>,
    pub trust: Trust,
}

#[derive(Debug)]
pub struct Administrator {
    pub connection: Connection,
    pub login: Login,
    pub database: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trust {
    Authority(String),
    Server(String),
    PublicRoots,
    Unknown,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn find_endpoint(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let reports = |server: &Server| server.endpoint(Route::Host(name)).or_else(|| server.pooler(Route::Host(name))).is_some();
    let answers = discovery.filter(|answer| ready(answer.as_ref().map_or(true, |server| reports(&server.observed))));
    let (servers, failures): (Vec<_>, Vec<_>) = answers.collect::<Vec<_>>().await.into_iter().partition_result();
    servers.into_iter().next().map(Ok).or_else(|| failures.into_iter().next().map(Err)).transpose()
}

#[cfg(feature = "aws")]
pub(super) async fn find_alias(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let addresses = async |host: String| lookup_host((host, 0)).await.map_or_else(|_| BTreeSet::new(), |addresses| addresses.map(|address| address.ip()).collect::<BTreeSet<_>>());
    let named = &addresses(name.to_owned()).await;
    let leads_here = async |server: &Observation<Server>| {
        let hosts = server.observed.endpoints.iter().map(|endpoint| addresses(endpoint.host.to_string()));
        join_all(hosts).await.iter().any(|host| !host.is_disjoint(named))
    };
    let servers = if named.is_empty() { Vec::new() } else { discovery.try_collect::<Vec<_>>().await? };
    let answers = join_all(servers.iter().map(leads_here)).await;
    Ok(servers.into_iter().zip(answers).find(|(_, is_named)| *is_named).map(|(server, _)| server))
}
