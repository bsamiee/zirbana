use core::num::NonZero;

use async_trait::async_trait;
use bytesize::GIB;
use serde::Deserialize;
use zirbana_accounts::azure::{Client, Resource, identified_url};
use zirbana_accounts::{Provider, ProviderError};

use super::{Engine, Role, Server, ServerProvider, mismatch, postgres_endpoint};
use crate::offers::azure::API_VERSION;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Servers {
    pub client: Client,
    pub subscription: String,
    pub region: String,
}

#[async_trait(?Send)]
impl ServerProvider for Servers {
    async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> {
        let endpoint = identified_url(&self.subscription, id, "Microsoft.DBforPostgreSQL", "flexibleServers", API_VERSION)?;
        let Some(found) = self.client.find::<Resource<FlexibleServer>>(&endpoint).await? else { return Ok(None) };
        let provider = Provider::Azure;
        let refused = || mismatch(provider, id, &self.region);
        let region = found.location.filter(|actual| actual.eq_ignore_ascii_case(&self.region)).ok_or_else(refused)?;
        let resource = found.id.filter(|actual| actual.eq_ignore_ascii_case(id)).ok_or_else(refused)?;
        let properties = found.properties.ok_or_else(refused)?;
        let high_availability = properties.high_availability.as_ref().and_then(|availability| match availability.mode.as_deref() {
            Some("SameZone" | "ZoneRedundant") => Some(true),
            Some("Disabled") => Some(false),
            _ => None,
        });
        let private = properties.network.as_ref().and_then(|network| match network.public_network_access.as_deref() {
            Some("Disabled") => Some(true),
            Some("Enabled") => Some(false),
            _ => None,
        });
        let role_name = properties.replication_role.as_deref().filter(|role| !role.is_empty()).or_else(|| properties.replica.as_ref()?.role.as_deref());
        let role = match role_name {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica" | "Replica") => Role::Replica,
            _ => Role::Unknown,
        };
        let name = found.name.unwrap_or_else(|| resource.rsplit('/').next().unwrap_or(id).to_owned());
        Ok(Some(Server {
            provider,
            id: resource,
            immutable_id: None,
            name,
            engine: Engine::Postgres,
            version: properties.version,
            size: found.sku.and_then(|sku| sku.name),
            nodes: None,
            storage_bytes: properties.storage.and_then(|storage| storage.storage_size_gb?.checked_mul(GIB)).and_then(NonZero::new),
            region,
            zone: properties.availability_zone,
            ready: properties.state.as_deref() == Some("Ready"),
            state: properties.state,
            role,
            high_availability,
            endpoints: properties.fully_qualified_domain_name.filter(|host| !host.is_empty()).map(|host| postgres_endpoint(host, role, private)).into_iter().collect(),
            connection_name: None,
        }))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FlexibleServer {
    fully_qualified_domain_name: Option<String>,
    version: Option<String>,
    state: Option<String>,
    availability_zone: Option<String>,
    replication_role: Option<String>,
    replica: Option<Replica>,
    network: Option<Network>,
    high_availability: Option<HighAvailability>,
    storage: Option<Storage>,
}

#[derive(Deserialize)]
struct Replica {
    role: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Network {
    public_network_access: Option<String>,
}

#[derive(Deserialize)]
struct HighAvailability {
    mode: Option<String>,
}

#[derive(Deserialize)]
struct Storage {
    #[serde(rename = "storageSizeGB")]
    storage_size_gb: Option<u64>,
}
