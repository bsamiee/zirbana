use core::num::NonZero;

use aws_sdk_rds::Client;
use aws_sdk_rds::types::OrderableDbInstanceOption;
use aws_types::SdkConfig;
use bytesize::ByteSize;
use futures::{future, stream};
use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::aws::{products, read_error};
use zirbana_accounts::{Provider, ProviderError};

use super::{Offer, collect_until_failure, major_version, not_offered};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Offers {
    pub config: SdkConfig,
}

impl Offers {
    pub async fn read(&self, class: &str, major: Option<NonZero<u16>>) -> Result<Offer, ProviderError> {
        let config = &self.config;
        let region = config.region().ok_or_else(|| not_offered(Provider::Aws, class, "an unset region"))?.as_ref();
        let client = Client::new(config);
        let options = async {
            let pages = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(class).vpc(true).into_paginator().items().send();
            let rows = stream::unfold(pages, async |mut items| items.next().await.map(|row| (row, items)));
            let (rows, failure) = collect_until_failure(rows).await;
            let offered = rows.into_iter().filter(|row: &OrderableDbInstanceOption| row.engine() == Some("postgres") && row.db_instance_class() == Some(class)).collect::<Vec<_>>();
            (offered, failure.map(read_error("list orderable PostgreSQL instances")))
        };
        let ((options, incomplete), hardware) = future::join(options, hardware(config, region, class)).await;
        let [_, ..] = options.as_slice() else {
            return Err(incomplete.unwrap_or_else(|| not_offered(Provider::Aws, class, region)));
        };
        let versions = options.iter().filter_map(|row| row.engine_version().filter(|version| !version.is_empty()).map(str::to_owned)).collect();
        let options = options.iter().filter(|row| major.is_none() || row.engine_version().and_then(major_version) == major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let high_availability = supported(OrderableDbInstanceOption::multi_az_capable);
        let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
        let zones = options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect();
        let storage = options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect();
        let (vcpus, memory_bytes) = hardware.as_ref().copied().unwrap_or_default();
        let warnings = hardware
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
        Ok(Offer { versions, zones, storage, high_availability, replicas, memory_bytes, vcpus, warnings, ..Offer::default() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn hardware(config: &SdkConfig, region: &str, class: &str) -> Result<(Option<u32>, Option<u64>), ProviderError> {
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
