use core::num::NonZero;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::error::ProvideErrorMetadata;
use aws_types::SdkConfig;
use bytesize::GIB;
use itertools::Itertools;
use zirbana_accounts::aws::read_error;
use zirbana_accounts::{Provider, ProviderError};

use super::{Endpoint, Engine, Role, Server, ServerProvider, mismatch};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Servers {
    pub config: SdkConfig,
}

#[async_trait(?Send)]
impl ServerProvider for Servers {
    async fn read(&self, id: &str) -> Result<Option<Server>, ProviderError> {
        let response = match Client::new(&self.config).describe_db_instances().db_instance_identifier(id).send().await {
            Err(error) if error.as_service_error().is_some_and(|service| service.is_db_instance_not_found_fault() || service.code() == Some("DBInstanceNotFoundFault")) => return Ok(None),
            response => response.map_err(read_error("read the RDS instance"))?,
        };
        let region = self.config.region().map_or("the configured region", |region| region.as_ref());
        let matches_id = |value: Option<&str>| value.is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
        let found = response
            .db_instances()
            .iter()
            .filter(|instance| instance.engine() == Some("postgres") && (matches_id(instance.db_instance_identifier()) || matches_id(instance.db_instance_arn())))
            .exactly_one()
            .map_err(|_| mismatch(Provider::Aws, id, region))?;
        let is_replica = [found.read_replica_source_db_instance_identifier(), found.read_replica_source_db_cluster_identifier()].into_iter().flatten().any(|source| !source.is_empty());
        let role = if is_replica { Role::Replica } else { Role::Primary };
        let endpoints = found.endpoint().and_then(|endpoint| {
            let host = endpoint.address().filter(|address| !address.is_empty())?.to_owned();
            let port = u16::try_from(endpoint.port()?).ok().filter(|&port| port > 0)?;
            Some(Endpoint { host, port, role, private: found.publicly_accessible().map(|public| !public), tls: None })
        });
        Ok(Some(Server {
            provider: Provider::Aws,
            id: found.db_instance_arn().filter(|arn| !arn.is_empty()).unwrap_or(id).to_owned(),
            immutable_id: found.dbi_resource_id().map(str::to_owned),
            name: found.db_instance_identifier().unwrap_or(id).to_owned(),
            engine: Engine::Postgres,
            version: found.engine_version().map(str::to_owned),
            size: found.db_instance_class().map(str::to_owned),
            nodes: None,
            storage_bytes: found.allocated_storage().and_then(|size| u64::try_from(size).ok()?.checked_mul(GIB)).and_then(NonZero::new),
            region: region.to_owned(),
            zone: found.availability_zone().map(str::to_owned),
            ready: found.db_instance_status() == Some("available"),
            state: found.db_instance_status().map(str::to_owned),
            role,
            high_availability: found.multi_az(),
            endpoints: endpoints.into_iter().collect(),
            connection_name: None,
        }))
    }
}
