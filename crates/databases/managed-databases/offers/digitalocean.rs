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
use zirbana_costs::prices::{Measure, Price, Product};

use super::{Catalog, Offer, Terms};
use crate::servers::Engine;
use crate::servers::digitalocean::slug;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Listed {
    options: BTreeMap<String, Options>,
    #[serde(default)]
    version_availability: BTreeMap<String, Option<Vec<Version>>>,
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
struct Version {
    #[serde(rename = "version")]
    release: String,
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
        let Listed { mut options, mut version_availability } = listed?;
        let offered = options.remove(&engine).filter(|offered| offered.regions.contains(region)).and_then(|offered| {
            let nodes = offered.layouts.iter().filter(|layout| layout.sizes.contains(size)).map(|layout| layout.num_nodes).max()?;
            Some((offered.versions, nodes))
        });
        Ok(offered.map(|(versions, nodes)| {
            let rows = version_availability.remove(&engine).flatten().into_iter().flatten();
            let ended = rows.filter(|row| [row.end_of_availability, row.end_of_life].into_iter().flatten().any(|end| end <= terms.at)).map(|row| row.release).collect::<BTreeSet<_>>();
            let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)?.parse::<u32>().ok());
            let (vcpus, gibibytes) = (count("vcpu"), count("gb"));
            let class = if size.starts_with("db-") { "Shared" } else { "Dedicated" };
            let is_shaped = |product: &Product, name: &str, wanted: Option<u32>| wanted.is_some_and(|amount| product.has(name, &amount.to_string()));
            let (nodal, unpriced) = listing.quote(size, |product| product.has("cpu_type", class) && is_shaped(product, "vcpu", vcpus) && is_shaped(product, "memory_gb", gibibytes));
            let nodal = nodal.into_iter().unique_by(|price| (price.amount, price.unit_rate())).collect::<Vec<_>>();
            let rates = nodal.iter().filter_map(Price::unit_rate).count();
            let ambiguous = (rates > 1).then(|| format!("The catalog names no size, and {rates} rates fit the vCPUs, memory and CPU class of {size}"));
            let storage = listing.products.iter().flat_map(|product| &product.prices).filter(|price| price.measure == Measure::Gibibyte).unique_by(|price| (price.amount, price.unit_rate()));
            Offer {
                engine: terms.engine.clone(),
                versions: &versions - &ended,
                high_availability: Some(nodes > 1),
                memory_bytes: gibibytes.map(|memory| u64::from(memory) * GIB),
                vcpus,
                prices: nodal.iter().chain(storage).cloned().collect(),
                warnings: unpriced.into_iter().chain(ambiguous).collect(),
                ..
            }
        }))
    }
}
