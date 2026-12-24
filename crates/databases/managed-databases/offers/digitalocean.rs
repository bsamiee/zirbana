use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Team;
use zirbana_costs::prices::digitalocean::{Sku, skus};

use super::{Catalog, Offer, Terms, not_offered};
use crate::servers::Engine;
use crate::servers::digitalocean::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    async fn list(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let group = match terms.engine {
            Engine::Postgres => "pg",
            Engine::Valkey => "valkey",
        };
        let (response, (rows, unpriced)) = join(self.client.get::<Listed>(["databases", "options"], &[]), skus(&self.client, group, &[])).await;
        let response = response?;
        let missing = || not_offered(PROVIDER, terms, region);
        let offered = response.options.and_then(|mut engines| engines.remove(group)).filter(|engine| engine.regions.iter().any(|listed| listed == region)).ok_or_else(missing)?;
        let support = offered.layouts.iter().filter(|layout| layout.sizes.iter().any(|listed| listed == size)).map(|layout| layout.num_nodes.filter(|&nodes| nodes > 0).map(|nodes| nodes > 1));
        let high_availability = support
            .max_by_key(|outcome| match outcome {
                Some(false) => 0,
                None => 1,
                Some(true) => 2,
            })
            .ok_or_else(missing)?;
        let deadlines = response
            .version_availability
            .and_then(|mut engines| engines.remove(group))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|row| {
                let release = row.release?;
                Some([row.end_of_availability, row.end_of_life].into_iter().flatten().map(move |end| (release.clone(), end)))
            })
            .flatten()
            .into_group_map();
        let availability = offered.versions.into_iter().map(|version| {
            let ends = deadlines.get(&version).into_iter().flatten().map(|end| end.parse::<Timestamp>());
            let (valid, invalid): (Vec<_>, Vec<_>) = ends.partition_result();
            match invalid.as_slice() {
                [] => Ok(valid.into_iter().all(|end| terms.at < end).then_some(version)),
                reasons => Err(format!("{} {version} has unreadable availability: {}", terms.engine, reasons.iter().format(", "))),
            }
        });
        let (available, unreadable): (Vec<_>, Vec<_>) = availability.partition_result();
        let prices = rows.into_iter().filter(|sku| is_priced_by(size, sku)).flat_map(|sku| sku.prices).collect::<Vec<_>>();
        let unknown = [
            high_availability.is_none().then(|| format!("High availability support is unreported for {size}")),
            unpriced.map(|error| error.to_string()),
            prices.is_empty().then(|| format!("The catalog names no price for {size}")),
        ];
        Ok(Offer {
            versions: available.into_iter().flatten().collect(),
            high_availability,
            prices,
            warnings: unreadable.into_iter().chain(unknown.into_iter().flatten()).collect(),
            ..Offer::new(terms.engine)
        })
    }
}

fn is_priced_by(size: &str, sku: &Sku) -> bool {
    let is = |name: &str, value: &str| sku.attributes.get(name).is_some_and(|held| held == value);
    let parts = size.split('-').collect::<Vec<_>>();
    let count = |unit: &str| parts.iter().find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
    let shared = matches!(parts.get(1), Some(&("s" | "amd" | "intel")));
    is("vcpu", count("vcpu")) && is("memory_gb", count("gb")) && is("cpu_type", if shared { "Shared" } else { "Dedicated" })
}

#[derive(Deserialize)]
struct Listed {
    options: Option<BTreeMap<String, Options>>,
    version_availability: Option<BTreeMap<String, Option<Vec<Version>>>>,
}

#[derive(Deserialize)]
struct Options {
    #[serde(default)]
    regions: Vec<String>,
    #[serde(default)]
    versions: Vec<String>,
    #[serde(default)]
    layouts: Vec<Layout>,
}

#[derive(Deserialize)]
struct Layout {
    num_nodes: Option<u32>,
    #[serde(default)]
    sizes: Vec<String>,
}

#[derive(Deserialize)]
struct Version {
    #[serde(rename = "version")]
    release: Option<String>,
    end_of_availability: Option<String>,
    end_of_life: Option<String>,
}
