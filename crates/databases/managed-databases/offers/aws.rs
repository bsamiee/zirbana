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
use zirbana_accounts::{Provider, ProviderError, Scope};
use zirbana_costs::prices::aws::{Product, on_demand};

use super::{Catalog, Offer, Terms, major_version, not_offered};
use crate::servers::Engine;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn list(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let region = self.location().region.as_deref().unwrap_or_default();
        let missing = || not_offered(Provider::Aws, terms, region);
        (terms.engine == Engine::Postgres).ok_or_else(missing)?;
        let client = Client::new(self.config());
        let rows = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(terms.size).vpc(true).into_paginator().items().send().into_stream_03x();
        let products = [("regionCode", region), ("instanceType", terms.size), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
        let ((options, incomplete), products, extensions) =
            join3(gather(rows.map_err(read_error("list orderable PostgreSQL instances"))), on_demand(self.config(), "AmazonRDS", products), extensions(&client, terms.major)).await;
        let [_, ..] = options.as_slice() else { return Err(incomplete.unwrap_or_else(missing)) };
        let versions = options.iter().filter_map(|row| row.engine_version().filter(|version| !version.is_empty()).map(str::to_owned)).collect();
        let options = options.iter().filter(|row| terms.major.is_none() || row.engine_version().and_then(major_version) == terms.major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let (high_availability, replicas) = (supported(OrderableDbInstanceOption::multi_az_capable), supported(OrderableDbInstanceOption::read_replica_capable));
        let failures = [products.as_ref().err(), extensions.as_ref().err(), incomplete.as_ref()].into_iter().flatten().map(ToString::to_string);
        let unreported = [
            high_availability.is_none().then_some("Multi-AZ instance support differs or is unreported across orderable options"),
            replicas.is_none().then_some("Read replica support differs or is unreported across orderable options"),
        ];
        let warnings = failures.chain(unreported.into_iter().flatten().filter(|_| !options.is_empty()).map(str::to_owned)).collect();
        let products = products.unwrap_or_default();
        Ok(Offer {
            versions,
            zones: options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect(),
            storage: options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect(),
            high_availability,
            replicas,
            memory_bytes: agreed(&products, "memory", |size| size.replace(',', "").parse::<ByteSize>().ok().map(|size| size.as_u64()).filter(|&bytes| bytes > 0)),
            vcpus: agreed(&products, "vcpu", |count| count.parse::<NonZero<u32>>().ok().map(NonZero::get)),
            extensions: extensions.ok().flatten(),
            prices: products.into_iter().filter(|product| product.attributes.get("licenseModel").is_none_or(|model| model == "No license required")).flat_map(|product| product.prices).collect(),
            warnings,
            ..Offer::new(terms.engine)
        })
    }
}

async fn extensions(client: &Client, major: Option<NonZero<u16>>) -> Result<Option<BTreeSet<String>>, ProviderError> {
    let Some(major) = major else { return Ok(None) };
    let parameters = client.describe_engine_default_parameters().db_parameter_group_family(format!("postgres{major}")).into_paginator().items().send();
    let parameters = parameters.try_collect().await.map_err(read_error("list the PostgreSQL extensions of RDS"))?;
    let listed = parameters.iter().find(|parameter| parameter.parameter_name() == Some("rds.extensions")).and_then(|parameter| parameter.parameter_value().or(parameter.allowed_values()));
    Ok(listed.map(|names| names.split(',').map(|name| name.trim().to_owned()).filter(|name| !name.is_empty()).collect()))
}

fn agreed<T: PartialEq>(products: &[Product], attribute: &str, read: impl Fn(&str) -> Option<T>) -> Option<T> {
    products.iter().map(|product| read(product.attributes.get(attribute)?)).all_equal_value().ok().flatten()
}
