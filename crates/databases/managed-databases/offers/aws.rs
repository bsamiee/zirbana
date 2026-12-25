use core::num::NonZero;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::types::OrderableDbInstanceOption;
use aws_smithy_types_convert::stream::PaginationStreamExt;
use bytesize::ByteSize;
use futures::TryStreamExt;
use futures::future::join3;
use itertools::Itertools;
use zirbana_accounts::aws::{Account, read_error};
use zirbana_accounts::http::gather;
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::aws::on_demand;

use super::{Catalog, Offer, Terms, major_version};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let client = Client::new(self.config());
        let rows = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(terms.size).vpc(true).into_paginator().items().send().into_stream_03x();
        let region = self.location().region.as_deref().unwrap_or_default();
        let products = [("regionCode", region), ("instanceType", terms.size), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
        let ((options, incomplete), listing, extensions) =
            join3(gather(rows.map_err(read_error("list orderable PostgreSQL instances"))), on_demand(self.config(), "AmazonRDS", products), extensions(&client, terms.major)).await;
        if options.is_empty() {
            return incomplete.map_or(Ok(None), Err);
        }
        let versions = options.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect();
        let options = options.iter().filter(|row| terms.major.is_none() || row.engine_version().and_then(major_version) == terms.major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
        let attribute = |name: &str| listing.products.iter().map(|product| product.attributes.get(name)).all_equal_value().ok().flatten();
        let (prices, unpriced) = listing.quote(terms.size, |product| !product.attributes.contains_key("licenseModel") || product.has("licenseModel", "No license required"));
        let failures = [incomplete.as_ref(), extensions.as_ref().err()].into_iter().flatten().map(ToString::to_string);
        let unreported = replicas.is_none().then(|| format!("Read replica support differs or is unreported for {}", terms.size));
        let warnings = failures.chain(unpriced).chain(unreported).collect();
        Ok(Some(Offer {
            engine: terms.engine.clone(),
            versions,
            zones: options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect(),
            storage: options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect(),
            high_availability: supported(OrderableDbInstanceOption::multi_az_capable),
            replicas,
            memory_bytes: attribute("memory").and_then(|size| size.replace(',', "").parse::<ByteSize>().ok()).map(|size| size.as_u64()),
            vcpus: attribute("vcpu").and_then(|count| count.parse().ok()),
            extensions: extensions.ok().flatten(),
            prices,
            warnings,
            ..
        }))
    }
}

async fn extensions(client: &Client, major: Option<NonZero<u16>>) -> Result<Option<BTreeSet<String>>, ProviderError> {
    let Some(major) = major else { return Ok(None) };
    let parameters = client.describe_engine_default_parameters().db_parameter_group_family(format!("postgres{major}")).into_paginator().items().send();
    let parameters = parameters.try_collect().await.map_err(read_error("list the PostgreSQL extensions of RDS"))?;
    let listed = parameters.iter().find(|parameter| parameter.parameter_name() == Some("rds.extensions")).and_then(|parameter| parameter.parameter_value().or(parameter.allowed_values()));
    Ok(listed.map(|names| names.split(',').map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()).collect()))
}
