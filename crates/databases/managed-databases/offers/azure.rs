use async_trait::async_trait;
use bytesize::MIB;
use futures::{TryStreamExt, future::join};
use serde::Deserialize;
use zirbana_accounts::azure::{ResourceType, Subscription};
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_costs::prices::azure::on_demand;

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
    supported_server_versions: Vec<Self>,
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
        let (locations, listing) = join(capabilities(self, region), on_demand("Azure Database for PostgreSQL", region, None, terms.at)).await;
        let locations = locations?;
        let editions = available(&locations).flat_map(|location| available(&location.supported_server_editions).map(move |edition| (location, edition)));
        let mut offered = editions.filter(|(_, edition)| terms.tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier)));
        let found = offered.find_map(|(location, edition)| {
            let sku = available(&edition.supported_server_skus).find(|sku| sku.name.eq_ignore_ascii_case(size))?;
            Some((location, edition, sku))
        });
        Ok(found.map(|(location, edition, sku)| {
            let (prices, unpriced) = listing.quote(size, |product| [size, size.trim_start_matches("Standard_")].into_iter().any(|name| product.has("armSkuName", name)));
            let is_restricted = location.supported_features.iter().any(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted") && feature.status.as_deref() == Some("Enabled"));
            let restriction = is_restricted.then(|| location.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}")));
            Offer {
                engine: terms.engine,
                versions: Some(available(&location.supported_server_versions).map(|version| version.name.clone()).collect()),
                zones: sku.supported_zones.iter().cloned().collect(),
                storage: available(&edition.supported_storage_editions).map(|storage| storage.name.clone()).collect(),
                high_availability: sku.supported_ha_mode.as_ref().map(|modes| !modes.is_empty()),
                memory_bytes: sku.supported_memory_per_vcore_mb.zip(sku.v_cores).and_then(|(mebibytes, cores)| mebibytes.checked_mul(MIB)?.checked_mul(cores.into())),
                vcpus: sku.v_cores,
                prices,
                notes: unpriced,
                restrictions: restriction.map(|reason| Restriction::Restricted { reason }).into_iter().collect(),
                ..
            }
        }))
    }
}

fn available(listed: &[Capability]) -> impl Iterator<Item = &Capability> { listed.iter().filter(|capability| matches!(capability.status.as_deref(), None | Some("Available" | "Default"))) }

async fn capabilities(subscription: &Subscription, region: &str) -> Result<Vec<Capability>, ProviderError> {
    let url = subscription.resource_url(["providers", SERVERS.namespace, "locations", region, "capabilities"], SERVERS.version)?;
    subscription.client.list(url).try_collect().await
}

pub(crate) async fn sku_settings(subscription: &Subscription, region: &str, size: &str) -> Result<(String, &'static str), ProviderError> {
    let locations = capabilities(subscription, region).await?;
    let found = locations.into_iter().flat_map(|location| location.supported_server_editions).find_map(|edition| {
        let sku = edition.supported_server_skus.iter().find(|sku| sku.name.eq_ignore_ascii_case(size))?;
        let supports_zone_redundancy = sku.supported_ha_mode.iter().flatten().any(|mode| mode == "ZoneRedundant");
        Some((edition.name, if supports_zone_redundancy { "ZoneRedundant" } else { "SameZone" }))
    });
    found.ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the region lists no such server size")))
}
