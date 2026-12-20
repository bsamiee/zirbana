use core::num::NonZero;
use std::sync::Arc;

use google_cloud_sql_v1::model::database_instance::SqlInstanceState;
use google_cloud_sql_v1::model::dns_name_mapping::{ConnectionType, DnsScope};
use google_cloud_sql_v1::model::{SqlAvailabilityType, SqlFlagType, SqlInstanceType, SqlIpAddressType};
use zirbana_document::provider::google::CloudSql;

use super::{Catalog, Endpoint, Instance, Parameter, Role, mismatch};
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(project: &str, region: &str, tier_name: &str, major: Option<NonZero<u16>>, credential: Arc<crate::google::Session>) -> Result<Catalog, VendorsError> {
    let provider = Provider::Google;
    let client = credential.sql_tiers().await?;
    let tiers = async { client.list().set_project(project).send().await.map_err(sdk(provider, "list Cloud SQL tiers")) };
    let flags = async {
        let flags = credential.sql_flags().await?;
        let request = flags.list();
        let request = match major {
            Some(major) => request.set_database_version(format!("POSTGRES_{major}")),
            None => request,
        };
        request.send().await.map_err(sdk(provider, "list Cloud SQL PostgreSQL parameters"))
    };
    let (response, flags) = futures::join!(tiers, flags);
    let response = response?;
    let (tier, regional) = response
        .items
        .iter()
        .filter(|tier| tier.tier == tier_name)
        .filter_map(|tier| {
            let regional = tier.region.iter().any(|listed| listed == region);
            (regional || tier.region.is_empty()).then_some((tier, regional))
        })
        .max_by_key(|(_, regional)| *regional)
        .ok_or_else(|| VendorsError::MissingOffering { provider, sku: tier_name.to_owned(), location: format!("{project}/{region}") })?;
    let mut unresolved: Vec<_> = [
        Some("The Cloud SQL tier catalog omits PostgreSQL release compatibility, zones, storage classes, vCPU count, high availability, and replica support"),
        (!regional).then_some("The Cloud SQL tier catalog omitted the available regions for this tier"),
    ]
    .into_iter()
    .flatten()
    .map(str::to_owned)
    .collect();
    unresolved.extend(flags.as_ref().err().map(ToString::to_string));
    let parameters = flags
        .into_iter()
        .flat_map(|flags| flags.items)
        .filter_map(|flag| {
            let versions = flag.applies_to.iter().filter_map(|code| code.name()?.strip_prefix("POSTGRES_").map(str::to_owned)).collect::<std::collections::BTreeSet<_>>();
            (!versions.is_empty()).then(|| {
                (
                    flag.name,
                    Parameter {
                        kind: match flag.r#type {
                            SqlFlagType::Unspecified => None,
                            kind => kind.name().map(str::to_owned),
                        },
                        versions,
                        allowed_strings: flag.allowed_string_values.into_iter().collect(),
                        allowed_integers: flag.allowed_int_values.into_iter().collect(),
                        minimum: flag.min_value,
                        maximum: flag.max_value,
                        restart_required: flag.requires_restart,
                    },
                )
            })
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let versions = parameters.values().flat_map(|parameter: &Parameter| parameter.versions.iter().cloned()).collect();
    Ok(Catalog { versions, memory_bytes: u64::try_from(tier.ram).ok().filter(|bytes| *bytes > 0), parameters, unresolved, ..Catalog::default() })
}

pub(super) async fn instance(spec: &CloudSql, id: &str, credential: &crate::google::Session) -> Result<Option<Instance>, VendorsError> {
    let client = credential.sql_instances().await?;
    let observed = match client.get().set_project(&spec.project).set_instance(id).send().await.map_err(sdk(Provider::Google, "observe the Cloud SQL instance")) {
        Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => return Ok(None),
        result => result?,
    };
    let version = observed.database_version.name().and_then(|version| version.strip_prefix("POSTGRES_"));
    let valid = observed.name == id && observed.project == spec.project && observed.region == spec.region && version.is_some();
    valid.then_some(()).ok_or_else(|| mismatch(Provider::Google, id, &format!("{}/{}", spec.project, spec.region)))?;
    let present = |text: String| (!text.is_empty()).then_some(text);
    let ip_endpoints = observed.ip_addresses.into_iter().filter_map(|mapping| {
        let private = match mapping.r#type {
            SqlIpAddressType::Primary => false,
            SqlIpAddressType::Private => true,
            _ => return None,
        };
        (!mapping.ip_address.is_empty()).then_some(Endpoint { host: mapping.ip_address, port: 5432, private: Some(private) })
    });
    let dns_endpoints = observed.dns_names.into_iter().filter_map(|mapping| {
        let private = match (mapping.dns_scope, mapping.connection_type) {
            (DnsScope::Instance, ConnectionType::Public) => false,
            (DnsScope::Instance, ConnectionType::PrivateServicesAccess | ConnectionType::PrivateServiceConnect) => true,
            _ => return None,
        };
        (!mapping.name.is_empty()).then_some(Endpoint { host: mapping.name, port: 5432, private: Some(private) })
    });
    let endpoints = ip_endpoints.chain(dns_endpoints).collect();
    let connector = present(observed.connection_name);
    let resource = present(observed.self_link).unwrap_or(observed.name);
    let (size, high_availability) = observed.settings.map_or((None, None), |settings| {
        (
            present(settings.tier),
            match settings.availability_type {
                SqlAvailabilityType::Regional => Some(true),
                SqlAvailabilityType::Zonal => Some(false),
                _ => None,
            },
        )
    });
    Ok(Some(Instance {
        provider: Provider::Google,
        resource,
        immutable: observed.create_time.map(|at| format!("{id}@{}.{:09}", at.seconds(), at.nanos())),
        version: version.map(str::to_owned),
        size,
        region: observed.region,
        zone: present(observed.gce_zone),
        state: match observed.state {
            SqlInstanceState::Unspecified => None,
            state => state.name().map(str::to_owned),
        },
        role: match (observed.master_instance_name.is_empty(), observed.instance_type) {
            (false, _) | (_, SqlInstanceType::ReadReplicaInstance | SqlInstanceType::ReadPoolInstance) => Role::Replica,
            (true, SqlInstanceType::CloudSqlInstance) => Role::Primary,
            (true, _) => Role::Unknown,
        },
        high_availability,
        endpoints,
        connector,
    }))
}
