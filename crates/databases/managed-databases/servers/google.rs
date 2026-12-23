use core::num::NonZero;

use async_trait::async_trait;
use bytesize::GIB;
use google_cloud_sql_v1::client::SqlInstancesService;
use google_cloud_sql_v1::model::database_instance::SqlInstanceState;
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::{SqlAvailabilityType, SqlInstanceType, SqlIpAddressType};
use zirbana_accounts::google::{Client, optional};
use zirbana_accounts::{Provider, ProviderError};

use super::{Engine, Role, Server, ServerProvider, mismatch, postgres_endpoint};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Servers {
    pub client: Client,
    pub project: String,
    pub region: String,
}

#[async_trait(?Send)]
impl ServerProvider for Servers {
    async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> {
        let instances = self.client.open(async |credentials| SqlInstancesService::builder().with_credentials(credentials).build().await).await?;
        let Some(found) = optional(instances.get().set_project(&self.project).set_instance(id).send().await, "read the Cloud SQL instance")? else { return Ok(None) };
        let version = found.database_version.name().and_then(|version| version.strip_prefix("POSTGRES_")).map(str::to_owned);
        (found.name == id && found.project == self.project && found.region == self.region && version.is_some())
            .ok_or_else(|| mismatch(Provider::Google, id, &format!("{}/{}", self.project, self.region)))?;
        let present = |text: String| (!text.is_empty()).then_some(text);
        let role = match (found.master_instance_name.is_empty(), found.instance_type) {
            (false, _) | (_, SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance) => Role::Replica,
            (true, SqlInstanceType::CloudSqlInstance) => Role::Primary,
            (true, _) => Role::Unknown,
        };
        let addresses = found.ip_addresses.into_iter().filter_map(|mapping| {
            let private = match mapping.r#type {
                SqlIpAddressType::Primary => false,
                SqlIpAddressType::Private => true,
                _ => return None,
            };
            present(mapping.ip_address).map(|host| postgres_endpoint(host, role, Some(private)))
        });
        let names = found.dns_names.into_iter().filter_map(|mapping| {
            let private = match (mapping.dns_scope, mapping.connection_type) {
                (DnsScope::Instance, ConnectionType::Public) => false,
                (DnsScope::Instance, ConnectionType::PrivateServicesAccess | ConnectionType::PrivateServiceConnect) => true,
                _ => return None,
            };
            present(mapping.name).map(|host| postgres_endpoint(host, role, Some(private)))
        });
        let (size, storage_bytes, high_availability) = found.settings.map_or_default(|settings| {
            let high_availability = match settings.availability_type {
                SqlAvailabilityType::Regional => Some(true),
                SqlAvailabilityType::Zonal => Some(false),
                _ => None,
            };
            let storage_bytes = settings.data_disk_size_gb.and_then(|size| u64::try_from(size).ok()?.checked_mul(GIB)).and_then(NonZero::new);
            (present(settings.tier), storage_bytes, high_availability)
        });
        let endpoints = addresses.chain(names).collect();
        Ok(Some(Server {
            provider: Provider::Google,
            id: present(found.self_link).unwrap_or_else(|| found.name.clone()),
            immutable_id: found.create_time.map(|at| format!("{id}@{}.{:09}", at.seconds(), at.nanos())),
            name: found.name,
            engine: Engine::Postgres,
            version,
            size,
            nodes: None,
            storage_bytes,
            region: found.region,
            zone: present(found.gce_zone),
            ready: found.state == SqlInstanceState::Runnable,
            state: match found.state {
                SqlInstanceState::Unspecified => None,
                state => state.name().map(str::to_owned),
            },
            role,
            high_availability,
            endpoints,
            connection_name: present(found.connection_name),
        }))
    }
}
