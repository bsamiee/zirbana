use core::iter;
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{lock::Mutex, stream::BoxStream};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::{
    Comparison, Condition, Guarantees, Idempotency, Kind, Lookup, Mutations, Natives, Observation, Operation, Owner, Ownership, Provider, ProviderError, Refusal, Resource, Scope, Submission,
};
use zirbana_accounts::{cloudflare::Account, http::Client};

use self::routes::{Configuration, Route, Routes};
use crate::PROVIDER;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod connectors;
pub(crate) mod routes;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACCOUNTS]

#[derive(Debug, Clone)]
pub struct Tunnels {
    api: Client,
    account: String,
}

impl Tunnels {
    pub async fn open(account: Account) -> Result<Self, ProviderError> { Ok(Self { api: account.at(["cfd_tunnel"]).await?, account: account.id().await? }) }

    async fn configuration(&self, id: &str) -> Result<ConfigurationVersion, ProviderError> { self.api.get([id, "configurations"], &[]).await }
}

#[async_trait]
impl Scope for Tunnels {
    fn provider(&self) -> Provider { PROVIDER }

    async fn account(&self) -> Result<Option<String>, ProviderError> { Ok(Some(self.account.clone())) }
}

#[async_trait]
impl Natives<NativeTunnel> for Tunnels {
    type Endpoint = ();

    fn rows(&self, (): (), lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<NativeTunnel, ProviderError>> {
        let name = lookup.and_then(|lookup| if let Lookup::Owner(owner) = lookup { Some(Owner::name(Tunnel::KIND, owner)) } else { None });
        self.api.rows([], iter::chain([("is_deleted", "false")], name.as_deref().map(|name| ("name", name))))
    }

    async fn fetch(&self, (): (), id: &str) -> Result<Option<NativeTunnel>, ProviderError> { Ok(self.api.find::<NativeTunnel>([id]).await?.filter(|tunnel| tunnel.deleted_at.is_none())) }

    async fn erase<T: Sync>(&self, (): (), found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = found.identity.id.as_str();
        Mutations::new().then([self.api.delete([id, "connections"])]).then([self.api.delete([id])]).await
    }
}

// --- [TUNNELS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunnel {
    pub routes: Option<BTreeSet<Route>>,
}

impl Tunnel {
    pub fn hostname(id: &str) -> String { format!("{id}.cfargotunnel.com") }

    pub fn origin(&self, hostname: &str) -> Option<&str> { self.routes.iter().flatten().find(|route| route.path.is_none() && route.hostname == hostname).map(|route| route.origin.as_str()) }
}

impl Resource for Tunnel {
    type Change<'input> = Routes;
    type Request<'input> = ();

    const KIND: &'static str = "tunnel";

    fn compare(tunnel: &Observation<Self>, change: &Routes, (): ()) -> Comparison {
        match &tunnel.observed.routes {
            Some(routes) => Comparison { differences: change.differences(routes), ..Comparison::default() },
            None => Comparison { refusal: Some(Refusal::State("its routes are configured where its connector runs")), ..Comparison::default() },
        }
    }
}

#[async_trait]
impl Kind<Tunnels> for Tunnel {
    type Native = NativeTunnel;

    const ENDPOINT: () = ();
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name };

    async fn complete(tunnels: &Tunnels, tunnel: NativeTunnel) -> Result<NativeTunnel, ProviderError> {
        let configuration = match tunnel.config_src {
            ConfigurationSource::Local => None,
            ConfigurationSource::Cloudflare => Some(tunnels.configuration(&tunnel.id).await?),
        };
        Ok(NativeTunnel { configuration, ..tunnel })
    }

    fn observe(_: &Tunnels, NativeTunnel { id, name, configuration, .. }: NativeTunnel, (): &()) -> Result<Observation<Self>, ProviderError> {
        let owner = Owner::named(Self::KIND, &name);
        let revision = configuration.as_ref().map(|configuration| configuration.version.to_string());
        let routes = configuration.map(|configuration| configuration.config.as_ref().map_or_default(Configuration::routes));
        Ok(Observation { name: Some(name), revision, ..Observation::new(id.clone(), id, owner, Condition::Ready, Self { routes }) })
    }

    async fn create(tunnels: &Tunnels, (): <Self as Resource>::Request<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        let body = json!({ "name": Owner::name(Self::KIND, owner), "config_src": ConfigurationSource::Cloudflare });
        tunnels.api.write::<NativeTunnel>(Method::POST, [], &body).await.map(|tunnel| Submission::new(tunnel.id, ()))
    }

    async fn apply(tunnels: &Tunnels, tunnel: &Observation<Self>, routes: &<Self as Resource>::Change<'_>, _: Uuid) -> Result<Operation, ProviderError> {
        let id = tunnel.identity.id.as_str();
        let Ok(writer) = tunnels.api.cache.get(id, async || Ok::<_, !>(Arc::<Mutex<()>>::default())).await;
        let _writing = writer.lock().await;
        let ConfigurationVersion { version, config } = tunnels.configuration(id).await?;
        let current = config.unwrap_or_default();
        if routes.differences(&current.routes()).is_empty() {
            return Ok(Operation::default());
        }
        let written = tunnels.api.write::<ConfigurationVersion>(Method::PUT, [id, "configurations"], &json!({ "config": current.with(routes) })).await?.version;
        let replaced = "it has these routes now, and they replaced a change somebody else made at the same moment. Make that change again";
        (written <= version.saturating_add(1)).then(Operation::default).ok_or_else(|| PROVIDER.refuse(id, Refusal::State(replaced)).unconfirmed())
    }
}

// --- [RESPONSES]

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ConfigurationSource {
    Cloudflare,
    #[default]
    #[serde(other)]
    Local,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NativeTunnel {
    id: String,
    name: String,
    #[serde(default)]
    config_src: ConfigurationSource,
    deleted_at: Option<String>,
    #[serde(skip)]
    configuration: Option<ConfigurationVersion>,
}

#[derive(Debug, Clone, Deserialize)]
struct ConfigurationVersion {
    version: i64,
    config: Option<Configuration>,
}
