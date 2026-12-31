use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::{ops::ControlFlow, time::Duration};
use std::collections::BTreeMap;

use base64::{Engine, prelude::BASE64_STANDARD};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use reqwest::Method;
use secrecy::SecretString;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use serde_with::{DefaultOnNull, serde_as};
use uuid::Uuid;
use zirbana_accounts::cloudflare::PROVIDER;
use zirbana_accounts::{Deadline, ObjectReference, Pending, ProviderError, Refusal, Supplier, SyncStatus, http::parse, present};

use super::routes::Routes;
use super::{Tunnel, Tunnels};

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
    pub fn healthcheck(&self) -> [String; 5] { [self.program, "tunnel", "--metrics", &self.metrics.to_string(), "ready"].map(str::to_owned) }
}

// --- [OBSERVATIONS]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Replica {
    pub id: Uuid,
    #[serde_as(as = "DefaultOnNull")]
    #[serde(default, rename = "conns")]
    pub connections: Vec<Connection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Connection {
    pub origin_ip: Option<IpAddr>,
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
        const METRICS_SHUTDOWN: Duration = Duration::from_secs(15);
        (self as &dyn Supplier<Tunnel>).require(tunnel).await?;
        let token = self.api.get::<String>([tunnel.identity.id.as_str(), "token"], &[]).await?;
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
        const SILENT: &str = "it does not answer yet";
        let waiting = |reason| PROVIDER.refuse(format_args!("the connector of tunnel {}", tunnel.identity.id), Refusal::State(reason));
        let observe = async || -> Result<ControlFlow<Uuid, Pending<E>>, E> {
            let joined = if let Some(before) = ask("/ready").await?
                && let Some(applied) = ask("/config").await?
                && let Some(after) = ask("/ready").await?
            {
                self.joined(tunnel, routes, &applied, [&before, &after]).await
            } else {
                Ok(ControlFlow::Continue(SILENT))
            };
            match joined {
                Ok(joined) => Ok(joined.map_continue(|reason| Pending { after: None, reason: waiting(reason).into() })),
                Err(error) if error.retry_after().is_some() => Ok(ControlFlow::Continue(Pending { after: error.retry_after(), reason: error.into() })),
                Err(error) => Err(error.into()),
            }
        };
        Deadline::after(within).poll(observe, |last| last.unwrap_or_else(|| waiting(SILENT).into())).await
    }

    async fn joined(&self, tunnel: &ObjectReference, routes: &Routes, applied: &[u8], [before, after]: [&[u8]; 2]) -> Result<ControlFlow<Uuid, &'static str>, ProviderError> {
        let (supplier, id): (&dyn Supplier<Tunnel>, _) = (self, tunnel.identity.id.as_str());
        let (Applied { version }, Readiness { connector_id, ready_connections }) = (read(applied)?, read(after)?);
        let waiting = |reason| Ok(ControlFlow::Continue(reason));
        if read::<Readiness>(before)?.connector_id != connector_id {
            return waiting("it restarted between two answers");
        }
        let 1.. = ready_connections else { return waiting("it has no connection to Cloudflare yet") };
        let current = supplier.require(tunnel).await?;
        match supplier.compare(&current, routes).status() {
            SyncStatus::Refused(reason) => Err(PROVIDER.refuse(id, reason)),
            SyncStatus::OutOfSync | SyncStatus::Progressing => Err(PROVIDER.refuse(id, Refusal::State("it does not have these routes. Publish them again"))),
            SyncStatus::Synced if current.revision != Some(version.to_string()) => waiting("it does not run the current routes yet"),
            SyncStatus::Synced => match self.api.find::<Replica>([id, "connectors", &connector_id.to_string()]).await? {
                Some(replica) if !replica.connections.is_empty() => Ok(ControlFlow::Break(connector_id)),
                Some(_) | None => waiting("Cloudflare does not count it as connected. If that lasts, start it again with the present token"),
            },
        }
    }

    pub async fn replicas(&self, tunnel: &ObjectReference) -> Result<Vec<Replica>, ProviderError> { Ok(self.api.find([tunnel.identity.id.as_str(), "connections"]).await?.unwrap_or_default()) }

    pub async fn disconnect(&self, tunnel: &ObjectReference, connector: Uuid) -> Result<(), ProviderError> {
        let Some(found) = (self as &dyn Supplier<Tunnel>).recorded(tunnel).await? else { return Ok(()) };
        let request = self.api.request(Method::DELETE, [found.identity.id.as_str(), "connections"])?.query(&[("client_id", connector)]);
        present(self.api.send(request).await).map(drop)
    }

    pub async fn rotate_token(&self, tunnel: &ObjectReference) -> Result<(), ProviderError> {
        let found = (self as &dyn Supplier<Tunnel>).require(tunnel).await?;
        let secret = BASE64_STANDARD.encode(UnwrapErr(SysRng).random::<[u8; 32]>());
        self.api.submit(Method::PATCH, [found.identity.id.as_str()], Some(&json!({ "tunnel_secret": secret }))).await.map(drop)
    }
}

fn read<T: DeserializeOwned>(answer: &[u8]) -> Result<T, ProviderError> { parse(answer).map_err(ProviderError::sdk(PROVIDER, "describe its connector")) }
