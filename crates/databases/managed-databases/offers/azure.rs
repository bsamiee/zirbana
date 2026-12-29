use std::sync::Arc;

use async_trait::async_trait;
use bytesize::MIB;
use futures::{TryStreamExt, future::join};
use serde::Deserialize;
use zirbana_accounts::azure::{ResourceType, Subscription};
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, Price, PriceList, Product, Query};

use super::{Catalog, Offer, Restriction, Terms};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SERVERS: ResourceType = ResourceType { namespace: "Microsoft.DBforPostgreSQL", name: "flexibleServers", version: "2026-10-01" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Capability {
    name: String,
    status: Option<String>,
    reason: Option<String>,
    supported_features: Vec<Self>,
    supported_server_editions: Vec<Self>,
    supported_server_skus: Vec<Self>,
    supported_server_versions: Option<Vec<Self>>,
    supported_storage_editions: Vec<Self>,
    supported_ha_mode: Option<Vec<String>>,
    supported_memory_per_vcore_mb: Option<u64>,
    supported_zones: Vec<String>,
    v_cores: Option<u32>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn lookup(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let query = Query { service: "Azure Database for PostgreSQL", region: Some(region), .. };
        let (locations, products) = join(capabilities(self, region), self.client.products(query, terms.at)).await;
        Ok(offering(&locations?, size, terms.tier).map(|(location, edition, sku)| {
            let is_restricted = location.supported_features.iter().any(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted") && feature.status.as_deref() == Some("Enabled"));
            let restriction = is_restricted.then(|| location.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}")));
            Offer {
                engine: terms.engine,
                versions: location.supported_server_versions.as_deref().map(|versions| available(versions).map(|version| version.name.clone()).collect()),
                zones: sku.supported_zones.iter().cloned().collect(),
                storage: available(&edition.supported_storage_editions).map(|storage| storage.name.clone()).collect(),
                high_availability: sku.supported_ha_mode.as_ref().map(|modes| !modes.is_empty()),
                memory_bytes: sku.supported_memory_per_vcore_mb.zip(sku.v_cores).and_then(|(mebibytes, cores)| mebibytes.checked_mul(MIB)?.checked_mul(cores.into())),
                vcpus: sku.v_cores,
                estimate: estimate(size, sku.v_cores, &products),
                restrictions: restriction.map(|reason| Restriction::Restricted { reason }).into_iter().collect(),
                ..
            }
        }))
    }
}

fn estimate(size: &str, cores: Option<u32>, products: &Result<Arc<[Product]>, ProviderError>) -> Estimate {
    let shape = size.trim_start_matches("Standard_");
    let whole = Estimate::new(size, products, |product| product.has("armSkuName", size) || product.has("armSkuName", shape));
    let Some(cores) = cores.filter(|_| whole.prices.is_empty()) else { return whole };
    let series = shape.split_once('_').map_or_else(|| shape.to_owned(), |(family, version)| format!("{}{version}", family.replace(|letter: char| letter.is_ascii_digit(), "")));
    let is_of_series = |product: &Product| product.attribute("productName").is_some_and(|name| name.split(' ').any(|word| word.eq_ignore_ascii_case(&series)));
    let core = Estimate::new(size, products, |product| product.has("skuName", "1 vCore") && is_of_series(product));
    let prices = core.prices.into_iter().filter_map(|price| Some(Price { amount: price.amount.checked_mul(cores.into())?, ..price }));
    Estimate { prices: prices.collect(), ..core }
}

fn available(capabilities: &[Capability]) -> impl Iterator<Item = &Capability> { capabilities.iter().filter(|capability| matches!(capability.status.as_deref(), None | Some("Available" | "Default"))) }

fn offering<'locations>(locations: &'locations [Capability], size: &str, tier: Option<&str>) -> Option<(&'locations Capability, &'locations Capability, &'locations Capability)> {
    available(locations).find_map(|location| {
        let mut editions = available(&location.supported_server_editions).filter(|edition| tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier)));
        editions.find_map(|edition| {
            let sku = available(&edition.supported_server_skus).find(|sku| sku.name.eq_ignore_ascii_case(size))?;
            Some((location, edition, sku))
        })
    })
}

async fn capabilities(subscription: &Subscription, region: &str) -> Result<Arc<[Capability]>, ProviderError> {
    let read = async || {
        let url = subscription.resource_url(["providers", SERVERS.namespace, "locations", region, "capabilities"], SERVERS.version)?;
        subscription.client.list::<Capability>(url).try_collect::<Vec<_>>().await.map(Arc::from)
    };
    subscription.client.cache.get(&format!("{}/{region}", subscription.id), read).await
}

pub(crate) async fn sku_settings(subscription: &Subscription, region: &str, size: &str, standby: Option<bool>) -> Result<(String, Option<&'static str>), ProviderError> {
    let locations = capabilities(subscription, region).await?;
    let (_, edition, sku) = offering(&locations, size, None).ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the region lists no such server size")))?;
    let mode = match standby {
        None => None,
        Some(false) => Some("Disabled"),
        Some(true) => Some(
            ["ZoneRedundant", "SameZone"]
                .into_iter()
                .find(|mode| sku.supported_ha_mode.iter().flatten().any(|supported| supported == *mode))
                .ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the size lists no standby mode")))?,
        ),
    };
    Ok((edition.name.clone(), mode))
}
