use core::num::NonZero;

use aws_sdk_rds::Client;
use aws_sdk_rds::types::OrderableDbInstanceOption;
use aws_types::SdkConfig;
use bytesize::ByteSize;
use futures::future;
use itertools::Itertools;
use serde::Deserialize;

use super::Catalog;
use crate::capacity::aws::products;
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [OPERATIONS] ----------------------------------------------------------------------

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
    let hardware = rows.iter().map(|row| &row.product.attributes);
    let cpus = hardware.clone().map(|spec| spec.vcpu.as_deref()?.parse::<NonZero<u32>>().ok().map(NonZero::get)).all_equal_value().ok().flatten();
    let memory = hardware.map(|spec| Some(spec.memory.as_deref()?.parse::<ByteSize>().ok()?.as_u64()).filter(|size| *size > 0)).all_equal_value().ok().flatten();
    Ok((cpus, memory))
}

pub async fn read(region: &str, class: &str, major: Option<NonZero<u16>>, config: &SdkConfig) -> Result<Catalog, VendorsError> {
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
                Err(error) => break (rows, Some(sdk(provider, "list orderable PostgreSQL instances")(error))),
            }
        }
    };
    let ((options, incomplete), hardware) = future::join(options, hardware(region, class, config)).await;
    let [_, ..] = options.as_slice() else {
        return Err(incomplete.unwrap_or_else(|| VendorsError::MissingOffering { provider, sku: class.to_owned(), location: region.to_owned() }));
    };
    let versions = options.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect();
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
