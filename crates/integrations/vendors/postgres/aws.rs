use core::num::NonZero;

use aws_sdk_rds::Client;
use aws_sdk_rds::error::ProvideErrorMetadata;
use aws_sdk_rds::types::OrderableDbInstanceOption;
use aws_types::SdkConfig;
use bytesize::ByteSize;
use futures::future;
use itertools::Itertools;
use serde::Deserialize;

use super::Catalog;
use crate::account::Provider;
use crate::capacity::aws::products;
use crate::errors::{VendorsError, aws_error};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse_memory(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    let parsed = match raw.split_once(',') {
        Some((lead, tail)) => {
            let mut grouped = tail.split(['.', ' ', '\t']).next()?.split(',');
            (matches!(lead.len(), 1..=3) && lead.bytes().all(|byte| byte.is_ascii_digit()) && grouped.all(|part| part.len() == 3 && part.bytes().all(|byte| byte.is_ascii_digit()))).then_some(())?;
            raw.replace(',', "").parse::<ByteSize>()
        }
        None => raw.parse(),
    };
    NonZero::new(parsed.ok()?.as_u64()).map(NonZero::get)
}

async fn hardware(region: &str, class: &str, config: &SdkConfig) -> Result<(Option<u32>, Option<u64>), VendorsError> {
    #[derive(Deserialize)]
    struct Entry {
        product: Product,
    }

    #[derive(Deserialize)]
    struct Product {
        attributes: Hardware,
    }

    #[derive(Deserialize)]
    struct Hardware {
        vcpu: Option<String>,
        memory: Option<String>,
    }

    let terms = [("regionCode", region), ("instanceType", class), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
    let rows = products::<Entry>(config, "AmazonRDS", terms).await?;
    let attributes = rows.iter().map(|row| &row.product.attributes);
    let cpus = attributes.clone().map(|spec| spec.vcpu.as_deref()?.trim().parse::<NonZero<u32>>().ok().map(NonZero::get)).all_equal_value().ok().flatten();
    let memory = attributes.map(|spec| parse_memory(spec.memory.as_deref()?)).all_equal_value().ok().flatten();
    Ok((cpus, memory))
}

pub(super) async fn read(region: &str, class: &str, major: Option<NonZero<u16>>, config: &SdkConfig) -> Result<Catalog, VendorsError> {
    let provider = Provider::Aws;
    let client = Client::new(config);
    let options = async {
        let mut pages = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(class).vpc(true).into_paginator().items().send();
        let mut rows = Vec::new();
        loop {
            match pages.try_next().await {
                Ok(Some(row)) if row.engine() == Some("postgres") && row.db_instance_class() == Some(class) => rows.push(row),
                Ok(Some(_)) => {}
                Ok(None) => break (rows, None),
                Err(error) => break (rows, Some(aws_error("list orderable PostgreSQL instances")(error))),
            }
        }
    };
    let ((options, incomplete), hardware) = future::join(options, hardware(region, class, config)).await;
    let [_, ..] = options.as_slice() else {
        return Err(incomplete.unwrap_or_else(|| VendorsError::MissingOffering { provider, sku: class.to_owned(), location: region.to_owned() }));
    };
    let versions = options.iter().filter_map(|row| row.engine_version().filter(|version| !version.is_empty()).map(str::to_owned)).collect();
    let options = options.iter().filter(|row| major.is_none() || row.engine_version().and_then(super::release) == major).collect::<Vec<_>>();
    let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
    let high_availability = supported(OrderableDbInstanceOption::multi_az_capable);
    let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
    let zones = options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect();
    let storage = options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect();
    let (vcpus, memory_bytes) = hardware.as_ref().copied().unwrap_or_default();
    let unresolved = hardware
        .as_ref()
        .err()
        .into_iter()
        .chain(incomplete.as_ref())
        .map(ToString::to_string)
        .chain(
            [
                (hardware.is_ok() && vcpus.is_none()).then_some("The RDS price catalog omits or disagrees on the vCPU count"),
                (hardware.is_ok() && memory_bytes.is_none()).then_some("The RDS price catalog omits or disagrees on the memory size"),
                (!options.is_empty() && high_availability.is_none()).then_some("Multi-AZ instance support differs or is unreported across orderable options"),
                (!options.is_empty() && replicas.is_none()).then_some("Read replica support differs or is unreported across orderable options"),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned),
        )
        .collect();
    Ok(Catalog { versions, zones, storage, high_availability, replicas, memory_bytes, vcpus, unresolved, ..Catalog::default() })
}

pub(super) async fn instance(region: &str, id: &str, config: &SdkConfig) -> Result<Option<super::Instance>, VendorsError> {
    let client = Client::new(config);
    let response = match client.describe_db_instances().db_instance_identifier(id).send().await {
        Err(error) if error.as_service_error().is_some_and(|service| service.is_db_instance_not_found_fault() || service.code() == Some("DBInstanceNotFoundFault")) => return Ok(None),
        response => response.map_err(aws_error("observe the RDS PostgreSQL instance"))?,
    };
    let matches_id = |value: Option<&str>| value.is_some_and(|candidate| candidate.eq_ignore_ascii_case(id));
    let found = response
        .db_instances()
        .iter()
        .filter(|instance| {
            let in_region = instance.db_instance_arn().and_then(|arn| arn.split(':').nth(3)).is_none_or(|actual| actual.eq_ignore_ascii_case(region));
            in_region && instance.engine() == Some("postgres") && (matches_id(instance.db_instance_identifier()) || matches_id(instance.db_instance_arn()))
        })
        .exactly_one()
        .map_err(|_| super::mismatch(Provider::Aws, id, region))?;
    let endpoints = found
        .endpoint()
        .and_then(|endpoint| {
            let host = endpoint.address().filter(|address| !address.is_empty())?.to_owned();
            let port = u16::try_from(endpoint.port()?).ok().filter(|&port| port > 0)?;
            Some(super::Endpoint { host, port, private: found.publicly_accessible().map(|public| !public) })
        })
        .into_iter()
        .collect();
    let replica = [found.read_replica_source_db_instance_identifier(), found.read_replica_source_db_cluster_identifier()].into_iter().flatten().any(|source| !source.is_empty());
    Ok(Some(super::Instance {
        provider: Provider::Aws,
        resource: found.db_instance_arn().filter(|arn| !arn.is_empty()).unwrap_or(id).to_owned(),
        immutable: found.dbi_resource_id().map(str::to_owned),
        version: found.engine_version().map(str::to_owned),
        size: found.db_instance_class().map(str::to_owned),
        region: region.to_owned(),
        zone: found.availability_zone().map(str::to_owned),
        state: found.db_instance_status().map(str::to_owned),
        role: if replica { super::Role::Replica } else { super::Role::Primary },
        high_availability: found.multi_az(),
        endpoints,
        connector: None,
    }))
}
