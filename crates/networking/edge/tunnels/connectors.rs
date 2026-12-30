use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{ops::ControlFlow, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, prelude::BASE64_STANDARD};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, de::DeserializeOwned, de::IgnoredAny};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::http::{Response, parse};
use zirbana_accounts::{Deadline, ObjectReference, Pending, ProviderError, Refusal, Supplier, SyncStatus, present};

use super::routes::Routes;
use super::{Tunnel, Tunnels};
use crate::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

const METRICS_SHUTDOWN: Duration = Duration::from_secs(15);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DESCRIPTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunParameters {
    pub metrics: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 20_241),
    pub grace_period: Duration = Duration::from_secs(30),
}

#[derive(Debug, Clone)]
pub struct Connector {
    pub program: &'static str,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<&'static str, SecretString>,
    pub metrics: SocketAddr,
    pub stop_timeout: Duration,
}

impl Connector {
    #[must_use]
    pub fn healthcheck(&self) -> [String; 5] { [self.program, "tunnel", "--metrics", &self.metrics.to_string(), "ready"].map(str::to_owned) }
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(from = "Native")]
pub struct Replica {
    pub id: Uuid,
    pub connections: usize,
    pub addresses: BTreeSet<IpAddr>,
}

impl From<Native> for Replica {
    fn from(Native { id, conns }: Native) -> Self {
        let connections = conns.unwrap_or_default();
        Self { id, connections: connections.len(), addresses: connections.into_iter().filter_map(|connection| connection.origin_ip).collect() }
    }
}

#[derive(Deserialize)]
struct Native {
    id: Uuid,
    conns: Option<Vec<Connection>>,
}

#[derive(Deserialize)]
struct Connection {
    origin_ip: Option<IpAddr>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Readiness {
    connector_id: Uuid,
    ready_connections: usize,
}

#[derive(Deserialize)]
struct Applied {
    version: i64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Tunnels {
    pub async fn connector(&self, tunnel: &ObjectReference, RunParameters { metrics, grace_period }: RunParameters) -> Result<Connector, ProviderError> {
        (self as &dyn Supplier<Tunnel>).require(tunnel).await?;
        let token = self.api.read::<String>(self.api.request(Method::GET, [tunnel.identity.id.as_str(), "token"])?).await?;
        let (address, period) = (metrics.to_string(), format!("{}ms", grace_period.as_millis()));
        Ok(Connector {
            program: "cloudflared",
            arguments: ["tunnel", "--no-autoupdate", "--metrics", &address, "--grace-period", &period, "run"].map(str::to_owned).into(),
            environment: BTreeMap::from([("TUNNEL_TOKEN", SecretString::from(token))]),
            metrics,
            stop_timeout: grace_period.saturating_add(METRICS_SHUTDOWN),
        })
    }

    pub async fn confirm<E>(&self, tunnel: &ObjectReference, routes: &Routes, ask: impl AsyncFn(&'static str) -> Result<Option<Vec<u8>>, E>, within: Duration) -> Result<Uuid, E>
    where E: From<ProviderError> {
        let silent = || PROVIDER.refuse(&tunnel.identity.id, Refusal::State("its connector does not answer yet, or it restarted between two answers"));
        let describe = async || -> Result<Option<(Readiness, Applied)>, E> {
            let Some(before) = ask("/ready").await? else { return Ok(None) };
            let Some(applied) = ask("/config").await? else { return Ok(None) };
            let Some(after) = ask("/ready").await? else { return Ok(None) };
            let (before, applied, after) = (read::<Readiness>(&before)?, read(&applied)?, read::<Readiness>(&after)?);
            Ok((before.connector_id == after.connector_id).then_some((after, applied)))
        };
        let observe = async || -> Result<ControlFlow<Uuid, Pending<E>>, E> {
            let progress = match describe().await? {
                None => ControlFlow::Continue(silent()),
                Some((readiness, applied)) => match self.joined(tunnel, routes, readiness, applied).await {
                    Err(error) if error.retry_after().is_some() => ControlFlow::Continue(error),
                    progress => progress?,
                },
            };
            Ok(progress.map_continue(|reason| Pending { after: reason.retry_after(), reason: reason.into() }))
        };
        Deadline::after(within).poll(observe, |last| last.unwrap_or_else(|| silent().into())).await
    }

    async fn joined(
        &self,
        tunnel: &ObjectReference,
        routes: &Routes,
        Readiness { connector_id, ready_connections }: Readiness,
        Applied { version }: Applied,
    ) -> Result<ControlFlow<Uuid, ProviderError>, ProviderError> {
        let supplier: &dyn Supplier<Tunnel> = self;
        let id = tunnel.identity.id.as_str();
        let waiting = |reason| Ok(ControlFlow::Continue(PROVIDER.refuse(format_args!("connector {connector_id} of tunnel {id}"), Refusal::State(reason))));
        let 1.. = ready_connections else { return waiting("it has no connection to Cloudflare yet") };
        let current = supplier.require(tunnel).await?;
        match supplier.compare(&current, routes).status() {
            SyncStatus::Refused(reason) => Err(PROVIDER.refuse(id, reason)),
            SyncStatus::OutOfSync | SyncStatus::Progressing => Err(PROVIDER.refuse(id, Refusal::State("it does not have these routes. Publish them again"))),
            SyncStatus::Synced if current.revision != Some(version.to_string()) => waiting("it does not run the current routes yet"),
            SyncStatus::Synced => match self.api.find::<Replica>([id, "connectors", &connector_id.to_string()]).await? {
                Some(Replica { connections: 1.., .. }) => Ok(ControlFlow::Break(connector_id)),
                Some(_) | None => waiting("Cloudflare does not count it as connected. If that lasts, start it again with the present token"),
            },
        }
    }

    pub async fn replicas(&self, tunnel: &ObjectReference) -> Result<Vec<Replica>, ProviderError> { Ok(self.api.find([tunnel.identity.id.as_str(), "connections"]).await?.unwrap_or_default()) }

    pub async fn disconnect(&self, tunnel: &ObjectReference, connector: Uuid) -> Result<(), ProviderError> {
        let Some(found) = (self as &dyn Supplier<Tunnel>).recorded(tunnel).await? else { return Ok(()) };
        let request = self.api.request(Method::DELETE, [found.identity.id.as_str(), "connections"])?.query(&[("client_id", connector)]);
        present(self.api.send(request).await.and_then(Response::accepted).map_err(ProviderError::mutation)).map(drop)
    }

    pub async fn rotate_token(&self, tunnel: &ObjectReference) -> Result<(), ProviderError> {
        let found = (self as &dyn Supplier<Tunnel>).require(tunnel).await?;
        let secret = BASE64_STANDARD.encode(UnwrapErr(SysRng).random::<[u8; 32]>());
        let request = self.api.request(Method::PATCH, [found.identity.id.as_str()])?.json(&json!({ "tunnel_secret": secret }));
        self.api.write::<IgnoredAny>(request).await.map(drop)
    }
}

fn read<T: DeserializeOwned>(answer: &[u8]) -> Result<T, ProviderError> { parse(answer).map_err(ProviderError::sdk(PROVIDER, "describe its connector")) }
