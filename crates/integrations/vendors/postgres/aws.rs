use core::num::NonZero;

use aws_sdk_pricing::types::{Filter, FilterType};
use aws_sdk_rds::Client;
use aws_sdk_rds::types::OrderableDbInstanceOption;
use aws_types::SdkConfig;
use bytesize::ByteSize;
use futures::future;
use itertools::Itertools;
use serde::Deserialize;
use zirbana_document::aws::Rds;

use super::Catalog;
use crate::{Accounts, Provider, VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn hardware(target: &Rds, config: &SdkConfig) -> Result<(Option<u32>, Option<u64>), VendorsError> {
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

    let provider = Provider::Aws;
    let pricing = aws_sdk_pricing::config::Builder::from(config).region(aws_sdk_pricing::config::Region::new("us-east-1")).build();
    let filters = [("regionCode", target.region.as_str()), ("instanceType", target.class.as_str()), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")]
        .into_iter()
        .map(|(field, value)| Filter::builder().field(field).value(value).r#type(FilterType::TermMatch).build())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "build the RDS hardware catalog query"))?;
    let rows = aws_sdk_pricing::Client::from_conf(pricing)
        .get_products()
        .service_code("AmazonRDS")
        .set_filters(Some(filters))
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .map_err(sdk(provider, "read the RDS hardware catalog"))?;
    let hardware = rows
        .iter()
        .map(|row| zirbana_document::read::<Entry>(row.as_bytes()).map(|entry| entry.product.attributes))
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "decode the RDS hardware catalog"))?;
    let cpus = hardware.iter().map(|spec| spec.vcpu.as_deref()?.parse::<NonZero<u32>>().ok().map(NonZero::get)).all_equal_value().ok().flatten();
    let memory = hardware.iter().map(|spec| Some(spec.memory.as_deref()?.parse::<ByteSize>().ok()?.as_u64()).filter(|size| *size > 0)).all_equal_value().ok().flatten();
    Ok((cpus, memory))
}

pub(super) async fn observe(target: &Rds, major: Option<NonZero<u16>>, accounts: &Accounts<'_>) -> Result<Catalog, VendorsError> {
    let provider = Provider::Aws;
    let config = accounts.aws(&target.region, format!("RDS PostgreSQL {} in {}", target.class, target.region)).await?;
    let client = Client::new(&config);
    let options = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(&target.class).vpc(true).into_paginator().items().send().try_collect();
    let (options, hardware) = future::join(options, hardware(target, &config)).await;
    let options = options.map_err(sdk(provider, "list orderable PostgreSQL instances"))?;
    let options = options.iter().filter(|row| row.engine() == Some("postgres") && row.db_instance_class() == Some(target.class.as_str())).collect::<Vec<_>>();
    let [_, ..] = options.as_slice() else {
        return Err(VendorsError::MissingOffering { provider, sku: target.class.clone(), location: target.region.clone() });
    };
    let versions = options.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect();
    let options = options.into_iter().filter(|row| major.is_none() || row.engine_version().and_then(super::release) == major).collect::<Vec<_>>();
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
        .map(ToString::to_string)
        .chain(
            [
                (hardware.is_ok() && vcpus.is_none()).then_some("The RDS price catalog omits or disagrees on the vCPU count"),
                (hardware.is_ok() && memory_bytes.is_none()).then_some("The RDS price catalog omits or disagrees on the memory size"),
                high_availability.is_none().then_some("Multi-AZ instance support differs or is unreported across orderable options"),
                replicas.is_none().then_some("Read replica support differs or is unreported across orderable options"),
            ]
            .into_iter()
            .flatten()
            .map(str::to_owned),
        )
        .collect();
    Ok(Catalog { versions, zones, storage, high_availability, replicas, memory_bytes, vcpus, unresolved })
}
