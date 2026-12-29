use core::{ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;

use async_trait::async_trait;
use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::{Position, Url};
use uuid::Uuid;
use zirbana_accounts::{Comparison, Deadline, Difference, ObjectReference, Observation, Provider, ProviderError, Refusal, Resource, Supplier, SyncStatus};

use crate::hostnames::hostname;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Inactive,
    Down,
    Degraded,
    Healthy,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub status: Status,
    pub hostname: String,
    pub routes: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub shadowed: BTreeSet<String>,
}

impl Resource for Tunnel {
    type Change<'input> = BTreeMap<String, Option<Url>>;
    type Request<'input> = ();

    fn compare(tunnel: &Observation<Self>, change: &Self::Change<'_>, provider: Provider, (): ()) -> Comparison {
        let Self { routes: Some(routes), shadowed, .. } = &tunnel.observed else {
            return Comparison { refusal: Some(Refusal::State("its routes are configured where its connector runs")), ..Comparison::default() };
        };
        let differences = match normalize_routes(change, provider) {
            Err(error) => return Comparison { refusal: Some(error.refusal().unwrap_or(Refusal::Invalid("the tunnel routes are invalid"))), ..Comparison::default() },
            Ok(desired) => {
                let serving = |host: &String| routes.get(host).filter(|_| !shadowed.contains(host));
                let differing = desired.iter().filter(|(host, service)| shadowed.contains(*host) || routes.get(*host) != service.as_ref());
                differing.map(|(host, service)| Difference::new(format!("routes.{host}"), service, serving(host))).collect()
            }
        };
        Comparison { differences, ..Comparison::default() }
    }
}

// --- [CONNECTORS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Program {
    Cloudflared,
}

impl AsRef<OsStr> for Program {
    fn as_ref(&self) -> &OsStr {
        match self {
            Self::Cloudflared => OsStr::new("cloudflared"),
        }
    }
}

#[derive(Debug)]
pub struct Connector {
    pub program: Program,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, SecretString>,
}

#[async_trait]
pub trait TunnelProvider: Supplier<Tunnel> {
    async fn connector(&self, tunnel: &Observation<Tunnel>) -> Result<Connector, ProviderError>;

    async fn connected_revisions(&self, id: &str) -> Result<BTreeMap<String, Option<String>>, ProviderError>;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve<E>(
    provider: &dyn TunnelProvider,
    reference: &ObjectReference,
    routes: &BTreeMap<String, Option<Url>>,
    within: Duration,
    run: impl AsyncFnOnce(Connector) -> Result<(), E>,
) -> Result<String, E>
where
    E: From<ProviderError>,
{
    let supplier: &dyn Supplier<Tunnel> = provider;
    let (id, deadline) = (reference.identity.id.as_str(), Deadline::after(within));
    let refuse = |reason| provider.provider().refuse(id, Refusal::State(reason));
    let expired = |last: Option<ProviderError>| last.unwrap_or_else(|| refuse("the connector did not confirm its routes in time")).unconfirmed();
    let start = async {
        let tunnel = supplier.require(reference).await?;
        let connector = provider.connector(&tunnel).await?;
        supplier.settle(reference, routes, Uuid::nil(), deadline.left()).await?;
        run(connector).await
    };
    deadline.run(start).await.unwrap_or_else(|| Err(E::from(expired(None))))?;
    let observe = async || {
        let connected = provider.connected_revisions(id).await?;
        let current = supplier.require(reference).await?;
        match supplier.compare(&current, routes).status() {
            SyncStatus::Refused(reason) => Err(provider.provider().refuse(id, reason)),
            SyncStatus::OutOfSync => Err(refuse("the tunnel routes were replaced before its connectors confirmed them")),
            SyncStatus::Progressing => Ok(ControlFlow::Continue(refuse("the routes are still changing").into())),
            SyncStatus::Synced if connected.is_empty() => Ok(ControlFlow::Continue(refuse("no connector is connected to it").into())),
            SyncStatus::Synced => {
                let behind = connected.into_iter().filter(|(_, revision)| *revision != current.revision).map(|(name, _)| name).join(", ");
                if behind.is_empty() {
                    Ok(ControlFlow::Break(current.observed.hostname))
                } else {
                    let reason = provider.provider().refuse(format_args!("tunnel {id} with connector {behind}"), Refusal::State("the connector does not run its current routes"));
                    Ok(ControlFlow::Continue(reason.into()))
                }
            }
        }
    };
    let confirm = async || match observe().await {
        Err(error) if error.refusal().is_none() && error.status().is_none_or(|status| status.is_server_error()) => Ok(ControlFlow::Continue(error.into())),
        result => result,
    };
    deadline.poll(confirm, expired).await.map_err(ProviderError::unconfirmed).map_err(E::from)
}

pub(crate) fn normalize_routes(changes: &BTreeMap<String, Option<Url>>, provider: Provider) -> Result<BTreeMap<String, Option<String>>, ProviderError> {
    let routes =
        changes.iter().map(|(host, origin)| Ok((hostname(host, provider)?, origin.as_ref().map(|url| service(url, provider)).transpose()?))).collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
    (routes.len() == changes.len()).then_some(routes).ok_or_else(|| provider.refuse("the tunnel routes", "each hostname can have only one change"))
}

fn service(origin: &Url, provider: Provider) -> Result<String, ProviderError> {
    let is_connectable = matches!(origin.scheme(), "unix" | "unix+tls") || origin.has_host() && matches!(&origin[Position::BeforePath..], "" | "/");
    is_connectable.then(|| origin.as_str().trim_end_matches('/').to_owned()).ok_or_else(|| provider.refuse(origin, "an origin is a scheme, a host and a port. The path of the request is passed on"))
}
