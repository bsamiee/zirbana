use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::join;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::{ProviderError, Scope, digitalocean::Team};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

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
        let answer = self.client.cache.get("database-options", async || self.client.get::<DatabaseOptions>(["databases", "options"], &[]).await.map(Arc::new));
        let (answer, products) = join(answer, self.client.products(Query { service: engine, .. }, terms.at)).await;
        let answer = answer?;
        let DatabaseOptions { options, version_availability } = &*answer;
        Ok(options.get(engine).filter(|service| service.regions.contains(region)).and_then(|service| {
            let nodes = service.layouts.iter().filter(|layout| layout.sizes.contains(size)).map(|layout| layout.num_nodes).max()?;
            let releases = version_availability.get(engine).into_iter().flatten().flatten();
            let ended = releases.filter(|release| [release.end_of_availability, release.end_of_life].into_iter().flatten().any(|end| end <= terms.at));
            let count = |unit: &str| size.split('-').find_map(|part| part.strip_suffix(unit)).unwrap_or_default();
            Some(Offer {
                engine: terms.engine,
                versions: Some(&service.versions - &ended.map(|release| release.version.clone()).collect::<BTreeSet<_>>()),
                high_availability: Some(nodes > 1),
                memory_bytes: count("gb").parse::<u64>().ok().and_then(|memory| memory.checked_mul(GIB)),
                vcpus: count("vcpu").parse().ok(),
                estimate: products.as_ref().map_or_else(Estimate::unknown, |products| estimate(size, [count("vcpu"), count("gb")], products)),
                ..
            })
        }))
    }
}

fn estimate(size: &str, [vcpus, gibibytes]: [&str; 2], products: &[Product]) -> Estimate {
    let (class, family) = match size.split('-').next() {
        Some("db") => ("Shared", "General Purpose"),
        Some(family) if family.starts_with("so") => ("Dedicated", "Storage Optimized"),
        Some(family) if family.starts_with('m') => ("Dedicated", "Memory Optimized"),
        Some(_) | None => ("Dedicated", "General Purpose"),
    };
    let shape = [("cpu_type", class), ("plan_family", family), ("vcpu", vcpus), ("memory_gb", gibibytes)];
    let is_plan = |product: &&Product| {
        let is_named = product.attribute("display_name").is_none_or(|name| name.contains("Primary") && processor(name) == processor(size));
        is_named && shape.iter().all(|(attribute, value)| product.attribute(attribute).is_none_or(|actual| actual == *value))
    };
    let (plans, storage): (Vec<_>, Vec<_>) = products.iter().partition(|product| product.attribute("vcpu").is_some());
    let (growing, fixed): (Vec<_>, Vec<_>) = plans.into_iter().filter(is_plan).partition(|plan| plan.attribute("storage_max_gib").is_some());
    let charged = if growing.is_empty() { fixed } else { growing.into_iter().chain(storage).collect() };
    let count = charged.iter().filter(|product| product.attribute("vcpu").is_some()).count();
    Estimate::of(size, charged).warn((count > 1).then(|| format!("the price list names {count} plans of this shape and not which of them {size} is")))
}

fn processor(name: &str) -> Option<String> {
    let mut words = name.split(|letter: char| !letter.is_ascii_alphanumeric()).map(str::to_ascii_lowercase);
    words.find(|word| ["amd", "intel"].iter().any(|maker| word.starts_with(maker)))
}
