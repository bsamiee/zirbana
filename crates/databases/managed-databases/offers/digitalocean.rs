use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::digitalocean::skus;
use zirbana_costs::prices::{Measure, Price};

use super::{Catalog, Offer, Terms};
use crate::servers::Engine;
use crate::servers::digitalocean::slug;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Listed {
    options: BTreeMap<String, Options>,
    #[serde(default)]
    version_availability: BTreeMap<String, Option<Vec<Release>>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Options {
    regions: BTreeSet<String>,
    versions: BTreeSet<String>,
    layouts: Vec<Layout>,
}

#[derive(Deserialize)]
struct Layout {
    num_nodes: u32,
    sizes: BTreeSet<String>,
}

#[derive(Deserialize)]
struct Release {
    version: String,
    end_of_availability: Option<Timestamp>,
    end_of_life: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    fn engines(&self) -> &'static [Engine] { &[Engine::Postgres, Engine::Valkey] }

    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size, engine) = (self.region()?, terms.size, slug(&terms.engine, terms.tier));
        let group = engine.replace('_', "-");
        let (listed, listing) = join(self.client.get::<Listed>(["databases", "options"], &[]), skus(&self.client, &[&group])).await;
        let Listed { options, version_availability } = listed?;
        Ok(options.get(&engine).filter(|offered| offered.regions.contains(region)).and_then(|offered| {
            let nodes = offered.layouts.iter().filter(|layout| layout.sizes.contains(size)).map(|layout| layout.num_nodes).max()?;
            let releases = version_availability.get(&engine).into_iter().flatten().flatten();
            let ended = releases.filter(|release| [release.end_of_availability, release.end_of_life].into_iter().flatten().any(|end| end <= terms.at));
            let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
            let class = if size.starts_with("db-") { "Shared" } else { "Dedicated" };
            let shape = [("cpu_type", class), ("vcpu", count("vcpu")), ("memory_gb", count("gb"))];
            let (nodal, unpriced) = listing.quote(size, |product| shape.iter().all(|(name, value)| product.has(name, value)));
            let storage = listing.products.iter().flat_map(|product| product.rates.iter().flatten()).filter(|price| price.measure == Measure::Gibibyte).cloned();
            let prices = nodal.into_iter().chain(storage).unique_by(|price| (price.amount, price.unit_rate())).collect::<Vec<_>>();
            let rates = prices.iter().filter(|price| price.measure == Measure::Item).filter_map(Price::unit_rate).count();
            let ambiguous = (rates > 1).then(|| format!("The catalog names no size, and {rates} rates fit the vCPUs, memory and CPU class of {size}"));
            Some(Offer {
                engine: terms.engine.clone(),
                versions: &offered.versions - &ended.map(|release| release.version.clone()).collect::<BTreeSet<_>>(),
                high_availability: Some(nodes > 1),
                memory_bytes: count("gb").parse::<u64>().ok().map(|memory| memory * GIB),
                vcpus: count("vcpu").parse().ok(),
                prices,
                warnings: unpriced.into_iter().chain(ambiguous).collect(),
                ..
            })
        }))
    }
}
