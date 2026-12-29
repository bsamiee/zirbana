use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::types::{OrderableDbInstanceOption, Parameter};
use bytesize::ByteSize;
use futures::{TryStreamExt, future::join3};
use itertools::Itertools;
use zirbana_accounts::aws::{Account, items};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Catalog, Offer, Terms, major_version};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn lookup(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let rows = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(terms.size).into_paginator().page_size(1000).items().send();
        let orderable = items(rows, "list orderable PostgreSQL instances").try_collect::<Vec<_>>();
        let classes = [("instanceType", terms.size), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
        let products = self.products(Query { service: "AmazonRDS", region: Some(region), terms: &classes }, terms.at);
        let (orderable, products, extensions) = join3(orderable, products, extensions(&client, terms.major)).await;
        let orderable = orderable?;
        let versions = orderable.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect();
        let options = orderable.iter().filter(|row| terms.major.is_none() || row.engine_version().and_then(major_version) == terms.major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
        let attribute = |name: &str| products.as_deref().unwrap_or_default().iter().map(|product| product.attribute(name)).all_equal_value().ok().flatten();
        let is_single = |product: &Product| product.attribute("group").is_none() && product.has("deploymentOption", "Single-AZ");
        let (extensions, unread) = extensions.map_or_else(|error| (None, Some(Report::new(error).to_string())), |names| (names, None));
        let unreported = replicas.is_none().then(|| format!("Read replica support differs or is unreported for {}", terms.size));
        Ok((!orderable.is_empty()).then(|| Offer {
            engine: terms.engine,
            versions: Some(versions),
            zones: options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect(),
            storage: options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect(),
            high_availability: supported(OrderableDbInstanceOption::multi_az_capable),
            replicas,
            memory_bytes: attribute("memory").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64()),
            vcpus: attribute("vcpu").and_then(|count| count.parse().ok()),
            extensions,
            estimate: Estimate::new(terms.size, &products, is_single),
            notes: unread.into_iter().chain(unreported).collect(),
            ..
        }))
    }
}

async fn extensions(client: &Client, major: Option<NonZero<u16>>) -> Result<Option<BTreeSet<String>>, ProviderError> {
    let versions = client.describe_db_engine_versions().engine("postgres").into_paginator().items().send();
    let versions = items(versions, "list the PostgreSQL versions of RDS").try_collect::<Vec<_>>().await?;
    let major_of = |version: Option<&str>| version.and_then(major_version);
    let selected = versions.iter().filter(|version| major.is_none() || major_of(version.engine_version()) == major).max_by_key(|version| major_of(version.engine_version()));
    let Some(family) = selected.and_then(|version| version.db_parameter_group_family()) else { return Ok(None) };
    let settings = client.describe_engine_default_parameters().db_parameter_group_family(family).into_paginator().items().send();
    let settings = items(settings, "list the PostgreSQL parameters of RDS").try_collect::<Vec<_>>().await?;
    let names = settings.iter().find(|setting| setting.parameter_name() == Some("rds.extensions")).and_then(Parameter::parameter_value);
    Ok(names.map(|names| names.split(',').map(|name| name.trim().to_owned()).collect()))
}
