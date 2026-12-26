use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::{ProviderError, Scope, digitalocean::Team};
use zirbana_costs::prices::digitalocean::skus;

use super::{Catalog, Offer, Terms};
use crate::{servers::Engine, servers::digitalocean::slug};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct DatabaseOptions {
    options: BTreeMap<String, EngineOptions>,
    #[serde(default)]
    version_availability: BTreeMap<String, Option<Vec<VersionAvailability>>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct EngineOptions {
    regions: BTreeSet<String>,
    versions: BTreeSet<String>,
    layouts: Vec<ClusterLayout>,
}

#[derive(Deserialize)]
struct ClusterLayout {
    num_nodes: u32,
    sizes: BTreeSet<String>,
}

#[derive(Deserialize)]
struct VersionAvailability {
    version: String,
    end_of_availability: Option<Timestamp>,
    end_of_life: Option<Timestamp>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    fn engines(&self) -> &'static [Engine] { &[Engine::Postgres, Engine::Valkey] }

    async fn lookup(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size, engine) = (self.region()?, terms.size, slug(terms.engine));
        let (listed, listing) = join(self.client.get::<DatabaseOptions>(["databases", "options"], &[]), skus(&self.client, &[engine])).await;
        let DatabaseOptions { options, version_availability } = listed?;
        Ok(options.get(engine).filter(|offered| offered.regions.contains(region)).and_then(|offered| {
            let nodes = offered.layouts.iter().filter(|layout| layout.sizes.contains(size)).map(|layout| layout.num_nodes).max()?;
            let releases = version_availability.get(engine).into_iter().flatten().flatten();
            let ended = releases.filter(|release| [release.end_of_availability, release.end_of_life].into_iter().flatten().any(|end| end <= terms.at));
            let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
            let class = if size.starts_with("db-") { "Shared" } else { "Dedicated" };
            let shape = [("cpu_type", class), ("vcpu", count("vcpu")), ("memory_gb", count("gb"))];
            let (prices, price_warnings) = listing.quote(size, |product| shape.iter().all(|(name, value)| product.has(name, value)));
            Some(Offer {
                engine: terms.engine,
                versions: Some(&offered.versions - &ended.map(|release| release.version.clone()).collect::<BTreeSet<_>>()),
                high_availability: Some(nodes > 1),
                memory_bytes: count("gb").parse::<u64>().ok().and_then(|memory| memory.checked_mul(GIB)),
                vcpus: count("vcpu").parse().ok(),
                prices: prices.into_iter().unique_by(|price| (price.amount, price.unit_rate())).collect(),
                price_warnings,
                ..
            })
        }))
    }
}
