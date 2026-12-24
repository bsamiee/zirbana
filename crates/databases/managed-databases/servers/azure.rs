use core::num::NonZero;

use async_trait::async_trait;
use bytesize::GIB;
use serde_json::Value;
use zirbana_accounts::azure::{Client, Resource, ResourceId, identified_url};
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
        let Some(found) = self.client.find::<Resource<Value>>(&endpoint).await? else { return Ok(None) };
        let provider = Provider::Azure;
        let refused = || mismatch(provider, id, &self.region);
        let region = found.location.filter(|actual| actual.eq_ignore_ascii_case(&self.region)).ok_or_else(refused)?;
        let resource = found.id.filter(|actual| actual.eq_ignore_ascii_case(id)).ok_or_else(refused)?;
        let properties = found.properties.ok_or_else(refused)?;
        let stated = |pointer: &str| properties.pointer(pointer)?.as_str().filter(|text| !text.is_empty());
        let high_availability = stated("/highAvailability/mode").map(|mode| mode != "Disabled");
        let private = stated("/network/publicNetworkAccess").map(|access| access == "Disabled");
        let role = match stated("/replicationRole").or_else(|| stated("/replica/role")) {
            Some("Primary" | "None") => Role::Primary,
            Some("AsyncReplica" | "GeoAsyncReplica") => Role::Replica,
            _ => Role::Unknown,
        };
        let name = found.name.or_else(|| ResourceId::parse(&resource).map(|server| server.name.to_owned())).ok_or_else(refused)?;
        Ok(Some(Server {
            provider,
            id: resource,
            immutable_id: None,
            name,
            engine: Engine::Postgres,
            version: stated("/version").map(str::to_owned),
            size: found.sku.and_then(|sku| sku.name),
            nodes: None,
            storage_bytes: properties.pointer("/storage/storageSizeGB").and_then(|size| size.as_u64()?.checked_mul(GIB)).and_then(NonZero::new),
            region,
            zone: stated("/availabilityZone").map(str::to_owned),
            ready: stated("/state") == Some("Ready"),
            state: stated("/state").map(str::to_owned),
            role,
            high_availability,
            endpoints: stated("/fullyQualifiedDomainName").map(|host| postgres_endpoint(host.to_owned(), role, private)).into_iter().collect(),
            connection_name: None,
        }))
    }
}
