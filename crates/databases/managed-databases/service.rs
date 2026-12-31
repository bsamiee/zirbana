use core::future::ready;
use core::{ops::RangeInclusive, time::Duration};
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, future::join};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use uuid::Uuid;
use zirbana_accounts::{Discovery, Observation, Operation, ProviderError, Refusal, Supplier};

use crate::offers::{Offer, Terms};
use crate::pools::Pool;
use crate::servers::{AdministratorLogin, AdministratorSource, Backup, Copying, Endpoint, Login, Point, Route, Server};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod azure;
#[cfg(feature = "digitalocean")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
mod instances;
#[cfg(feature = "neon")]
#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod neon;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SUPPLIERS]

#[async_trait]
pub trait DatabaseService: Supplier<Server> {
    // --- [CONNECTIONS]

    async fn find_host(&self, name: &str) -> Result<Option<Observation<Server>>, ProviderError> { find_endpoint(self.list(), name).await }

    async fn trust(&self, _: &Observation<Server>) -> Result<Trust, ProviderError> { Ok(Trust::PublicRoots) }

    async fn administrator_login(&self, _: &Observation<Server>, _: &Endpoint) -> Result<Option<Login>, ProviderError> { Ok(None) }

    async fn identity_login(&self, server: &Observation<Server>, _: &Endpoint, _: &str) -> Result<Login, ProviderError> {
        Err(self.provider().refuse(&server.identity.id, Refusal::Unsupported("its roles sign in with passwords alone")))
    }

    async fn reset_administrator(&self, server: &Observation<Server>, user: &str, password: Option<&SecretString>, request: Uuid) -> Result<Operation, ProviderError>;

    // --- [POOLS]

    fn pools(&self) -> Option<&dyn Supplier<Pool>> { None }

    async fn pools_of(&self, _: &str) -> Result<Vec<Observation<Pool>>, ProviderError> { Ok(Vec::new()) }

    // --- [COPIES]

    fn copying(&self, server: &Observation<Server>, point: &Point) -> Result<Copying, ProviderError>;

    async fn backups(&self, _: &str) -> Result<Vec<Backup>, ProviderError> { Ok(Vec::new()) }

    async fn latest(&self, _: &Observation<Server>) -> Result<(Point, Timestamp), ProviderError> { Ok((Point::Latest, Timestamp::now())) }

    async fn window(&self, server: &Observation<Server>) -> Result<RangeInclusive<Timestamp>, ProviderError> {
        let (now, retention) = (Timestamp::now(), server.observed.retention.ok_or_else(|| ProviderError::incomplete(self.provider(), &server.identity.id))?);
        Ok(server.observed.created_at.map_or(now - retention, |created| created.max(now - retention))..=now)
    }

    async fn parameters(&self, _: &Observation<Server>) -> Result<BTreeMap<String, String>, ProviderError> { Ok(BTreeMap::new()) }

    async fn configure(&self, server: &Observation<Server>, parameters: &BTreeMap<String, String>, _: Uuid, _: Duration) -> Result<(), ProviderError> {
        parameters.is_empty().ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::Unsupported("server parameters are set nowhere but at the supplier")))
    }

    // --- [OFFERS]

    async fn find_offer(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError>;
}

impl dyn DatabaseService + '_ {
    pub async fn offer(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let unavailable = || {
            let region = self.location().region.as_deref().unwrap_or("the account");
            self.provider().refuse(format_args!("{} {} in {region}", terms.engine, terms.size), Refusal::Unsupported("the provider lists no offer of this size there"))
        };
        self.capabilities().engines.contains(&terms.engine).ok_or_else(unavailable)?;
        Ok(self.find_offer(terms).await?.ok_or_else(unavailable)?.reviewed(terms))
    }

    pub async fn administrator(&self, server: &Observation<Server>, route: Route<'_>, password: Option<&SecretString>) -> Result<Administrator, ProviderError> {
        let AdministratorLogin { user, database, password: source } = self.named_administrator(server)?;
        let endpoint = server.observed.endpoint(route).ok_or_else(|| self.provider().refuse(&server.identity.id, Refusal::State("it has no endpoint on the selected network")))?;
        let (login, trust) = join(self.administrator_login(server, endpoint), self.trust(server)).await;
        let login = login?.or_else(|| Some(Login { user: user.clone(), password: password?.clone() })).ok_or_else(|| self.unsigned(server, *source))?;
        Ok(Administrator { endpoint: endpoint.clone(), trust: trust?, login, database: database.clone() })
    }

    pub(crate) fn unsigned(&self, server: &Observation<Server>, source: AdministratorSource) -> ProviderError {
        let reason = match source {
            AdministratorSource::Caller => "its supplier never returns the password of its administrator, and none is recorded",
            AdministratorSource::SecretStore | AdministratorSource::Supplier => "its supplier returned no password. The credential in use needs the right to read the credentials of databases",
        };
        self.provider().refuse(&server.identity.id, Refusal::State(reason))
    }

    pub(crate) fn named_administrator<'server>(&self, server: &'server Observation<Server>) -> Result<&'server AdministratorLogin, ProviderError> {
        let unnamed = Refusal::State("its supplier names no administrator. The credential in use needs the right to read the connection of the server");
        server.observed.administrator.as_ref().ok_or_else(|| self.provider().refuse(&server.identity.id, unnamed))
    }
}

// --- [LOGINS]

#[derive(Debug)]
pub struct Administrator {
    pub endpoint: Endpoint,
    pub trust: Trust,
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

#[cfg(any(feature = "azure", feature = "digitalocean"))]
fn nonempty<'wire, D: serde::Deserializer<'wire>>(field: D) -> Result<Option<String>, D::Error> {
    serde::Deserialize::deserialize(field).map(|text: Option<String>| text.filter(|text| !text.is_empty()))
}

async fn find_endpoint(discovery: Discovery<'_, Server>, name: &str) -> Result<Option<Observation<Server>>, ProviderError> {
    let reports = |server: &Server| server.endpoint(Route::Host(name)).or_else(|| server.pooler(Route::Host(name))).is_some();
    let answers = discovery.filter(|answer| ready(answer.as_ref().map_or(true, |server| reports(&server.observed))));
    let (servers, failures): (Vec<_>, Vec<_>) = answers.collect::<Vec<_>>().await.into_iter().partition_result();
    servers.into_iter().next().map(Ok).or_else(|| failures.into_iter().next().map(Err)).transpose()
}
