use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, future::OptionFuture, lock::Mutex, stream};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::cloudflare::{Account, Client};
use zirbana_accounts::{
    Comparison, Discovery, Guarantees, Idempotency, Lookup, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission, Supplier, observed,
};

use self::routes::{Configuration, PathRoute, Routes};
use crate::PROVIDER;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod connectors;
pub(crate) mod routes;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [TUNNELS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub hostname: String,
    pub routes: Option<BTreeMap<String, String>>,
    pub path_routes: Vec<PathRoute>,
}

impl Tunnel {
    #[must_use]
    pub fn hostname(id: &str) -> String { format!("{id}.cfargotunnel.com") }
}

impl Resource for Tunnel {
    type Change<'input> = Routes;
    type Request<'input> = ();

    const KIND: &'static str = "tunnel";

    fn compare(tunnel: &Observation<Self>, change: &Routes, _: Provider, (): ()) -> Comparison {
        match &tunnel.observed.routes {
            Some(current) => Comparison { differences: change.differences(current), ..Comparison::default() },
            None => Comparison { refusal: Some(Refusal::State("its routes are configured where its connector runs")), ..Comparison::default() },
        }
    }
}

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Tunnels {
    api: Client,
    account: String,
}

impl Tunnels {
    pub async fn open(account: Account) -> Result<Self, ProviderError> {
        let id = account.id().await?;
        Ok(Self { api: account.client.at(["accounts", &id, "cfd_tunnel"])?.into(), account: id })
    }

    async fn active(&self, name: Option<&str>) -> Result<Vec<Native>, ProviderError> {
        self.api.list(|| Ok(self.api.request(Method::GET, [])?.query(&[("is_deleted", Some("false")), ("name", name)]))).await
    }

    async fn configuration(&self, id: &str) -> Result<ConfigurationVersion, ProviderError> { self.api.read(self.api.request(Method::GET, [id, "configurations"])?).await }

    async fn observe(&self, Native { id, name, config_src, .. }: Native) -> Result<Observation<Tunnel>, ProviderError> {
        let (revision, routes, path_routes) = match config_src {
            ConfigurationSource::Local => (None, None, Vec::new()),
            ConfigurationSource::Cloudflare => {
                let ConfigurationVersion { version, config } = self.configuration(&id).await?;
                let config = config.unwrap_or_default();
                (Some(version.to_string()), Some(config.routes()), config.path_routes())
            }
        };
        let tunnel = Tunnel { hostname: Tunnel::hostname(&id), routes, path_routes };
        let owner = Owner::named("tunnel", &name);
        Ok(Observation { name: Some(name), revision, ..Observation::new(&id, &id, owner, true, tunnel) })
    }

    async fn write_routes(&self, id: &str, routes: &Routes) -> Result<(), ProviderError> {
        let Ok(writer) = self.api.cache.get(id, async || Ok::<_, !>(Arc::<Mutex<()>>::default())).await;
        let _writing = writer.lock().await;
        let ConfigurationVersion { version, config } = self.configuration(id).await?;
        match config.unwrap_or_default() {
            current if routes.differences(&current.routes()).is_empty() => Ok(()),
            current => {
                let request = self.api.request(Method::PUT, [id, "configurations"])?.json(&json!({ "config": current.with(routes) }));
                let written = self.api.write::<ConfigurationVersion>(request).await?.version;
                let replaced = "it has these routes now, and they replaced a change somebody else made at the same moment. Make that change again";
                (written <= version.saturating_add(1)).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
            }
        }
    }
}

#[async_trait]
impl Scope for Tunnels {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Supplier<Tunnel> for Tunnels {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Tunnel> {
        let rows = self.active(None).map_ok(|tunnels| stream::iter(tunnels.into_iter().map(Ok))).try_flatten_stream();
        observed(self.limits(), rows.boxed(), |tunnel| self.observe(tunnel))
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Tunnel>>, ProviderError> {
        let tunnel = match lookup {
            Lookup::Id(id) => self.api.find::<Native>([id]).await?.filter(|tunnel| tunnel.deleted_at.is_none()),
            Lookup::Owner(owner) => {
                let name = Owner::name("tunnel", owner);
                PROVIDER.unique(lookup, self.active(Some(&name)).await?.into_iter().filter(|tunnel| tunnel.name == name))?
            }
        };
        OptionFuture::from(tunnel.map(|tunnel| self.observe(tunnel))).await.transpose()
    }

    async fn create(&self, (): <Tunnel as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": Owner::name("tunnel", owner), "config_src": ConfigurationSource::Cloudflare });
        let created = self.api.write::<Native>(self.api.request(Method::POST, [])?.json(&body)).await?;
        Ok(Submission::new(created.id, None))
    }

    async fn apply(&self, tunnel: &Observation<Tunnel>, routes: &<Tunnel as Resource>::Change<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        self.write_routes(&tunnel.identity.id, routes).await.map(|()| None)
    }

    async fn delete(&self, tunnel: &Observation<Tunnel>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let id = tunnel.identity.id.as_str();
        self.api.delete([id, "connections"]).await?;
        self.api.delete([id]).await.map(|()| None).map_err(ProviderError::unconfirmed)
    }
}

// --- [RESPONSES]

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConfigurationSource {
    Cloudflare,
    #[default]
    #[serde(other)]
    Local,
}

#[derive(Deserialize)]
struct Native {
    id: String,
    name: String,
    #[serde(default)]
    config_src: ConfigurationSource,
    deleted_at: Option<String>,
}

#[derive(Deserialize)]
struct ConfigurationVersion {
    version: i64,
    config: Option<Configuration>,
}
