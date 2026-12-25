
use std::error::Report;

use async_trait::async_trait;
use aws_sdk_rds::Client;
use aws_sdk_rds::types::{OrderableDbInstanceOption, Parameter};
use bytesize::ByteSize;
use futures::future::join3;
use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana_accounts::aws::{Account, items};
use zirbana_accounts::http::gather;
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::aws::on_demand;

use super::{Catalog, Offer, Terms, major_version};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let rows = client.describe_orderable_db_instance_options().engine("postgres").db_instance_class(terms.size).into_paginator().page_size(1000).items().send();
        let family = terms.major.map(|major| client.describe_engine_default_parameters().db_parameter_group_family(format!("postgres{major}")).into_paginator().items().send());
        let settings = stream::iter(family).flat_map(|pages| items(pages, "list the PostgreSQL parameters of RDS"));
        let products = [("regionCode", region), ("instanceType", terms.size), ("databaseEngine", "PostgreSQL"), ("productFamily", "Database Instance")];
        let orderable = gather(items(rows, "list orderable PostgreSQL instances"));
        let ((options, incomplete), listing, (settings, unread)) = join3(orderable, on_demand(self.config(), "AmazonRDS", products), gather(settings)).await;
        if options.is_empty() {
            return incomplete.map_or(Ok(None), Err);
        }
        let versions = options.iter().filter_map(|row| row.engine_version().map(str::to_owned)).collect();
        let options = options.iter().filter(|row| terms.major.is_none() || row.engine_version().and_then(major_version) == terms.major).collect::<Vec<_>>();
        let supported = |feature: fn(&OrderableDbInstanceOption) -> Option<bool>| options.iter().copied().map(feature).all_equal_value().ok().flatten();
        let replicas = supported(OrderableDbInstanceOption::read_replica_capable);
        let attribute = |name: &str| listing.products.iter().map(|product| product.attributes.get(name)).all_equal_value().ok().flatten();
        let (prices, unpriced) = listing.quote(terms.size, |product| !product.attributes.contains_key("group") && product.has("deploymentOption", "Single-AZ"));
        let catalog = settings.iter().find(|setting| setting.parameter_name() == Some("rds.extensions")).and_then(Parameter::parameter_value);
        let extensions = catalog.map(|names| names.split(',').map(|name| name.trim().to_owned()).collect());
        let uncatalogued = extensions.is_none().then(|| "RDS catalogs extensions for some major versions alone, and for none without a stated one".to_owned());
        let unreported = replicas.is_none().then(|| format!("Read replica support differs or is unreported for {}", terms.size));
        let failures = [incomplete, unread].into_iter().flatten().map(|error| Report::new(error).to_string());
        Ok(Some(Offer {
            engine: terms.engine.clone(),
            versions: Some(versions),
            zones: options.iter().flat_map(|row| row.availability_zones()).filter_map(|zone| zone.name().map(str::to_owned)).collect(),
            storage: options.iter().filter_map(|row| row.storage_type().map(str::to_owned)).collect(),
            high_availability: supported(OrderableDbInstanceOption::multi_az_capable),
            replicas,
            memory_bytes: attribute("memory").and_then(|size| size.parse::<ByteSize>().ok()).map(|size| size.as_u64()),
            vcpus: attribute("vcpu").and_then(|count| count.parse().ok()),
            extensions,
            prices,
            notes: failures.chain(unpriced).chain(unreported).chain(uncatalogued).collect(),
            ..
        }))
    }
}
