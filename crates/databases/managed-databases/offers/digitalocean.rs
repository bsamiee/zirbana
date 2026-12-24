use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::digitalocean::Team;
use zirbana_costs::prices::Product;
use zirbana_costs::prices::digitalocean::skus;

use super::{Catalog, Offer, Terms};
use crate::servers::Engine;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    fn engines(&self) -> &'static [Engine] { &[Engine::Postgres, Engine::Valkey] }

    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let group = match terms.engine {
            Engine::Postgres => "pg",
            Engine::Valkey => "valkey",
        };
        let (response, listing) = join(self.client.get::<Listed>(["databases", "options"], &[]), skus(&self.client, &[group])).await;
        let Listed { mut options, version_availability } = response?;
        let Some(offered) = options.remove(group).filter(|engine| engine.regions.iter().any(|listed| listed == region)) else { return Ok(None) };
        let nodes = offered.layouts.iter().filter(|layout| layout.sizes.iter().any(|listed| listed == size)).map(|layout| layout.num_nodes).collect::<Vec<_>>();
        if nodes.is_empty() {
            return Ok(None);
        }
        let ended = version_availability.get(group).into_iter().flatten().flatten();
        let ended = ended.filter(|row| [row.end_of_availability, row.end_of_life].into_iter().flatten().any(|end| end <= terms.at)).filter_map(|row| row.release.as_ref()).collect::<BTreeSet<_>>();
        let (prices, warnings) = listing.quote(size, |product| is_priced_by(size, product));
        Ok(Some(Offer {
            engine: terms.engine,
            versions: offered.versions.into_iter().filter(|version| !ended.contains(version)).collect(),
            high_availability: if nodes.iter().flatten().any(|&count| count > 1) { Some(true) } else { nodes.iter().all(Option::is_some).then_some(false) },
            prices,
            warnings,
            ..
        }))
    }
}

fn is_priced_by(size: &str, product: &Product) -> bool {
    let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
    let class = if matches!(size.split('-').nth(1), Some("s" | "amd" | "intel")) { "Shared" } else { "Dedicated" };
    [("vcpu", count("vcpu")), ("memory_gb", count("gb")), ("cpu_type", class)].into_iter().all(|(name, value)| product.has(name, value))
}

#[derive(Deserialize)]
struct Listed {
    options: BTreeMap<String, Options>,
    #[serde(default)]
    version_availability: BTreeMap<String, Option<Vec<Version>>>,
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
    end_of_availability: Option<Timestamp>,
    end_of_life: Option<Timestamp>,
}
