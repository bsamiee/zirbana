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
        let (locations, listing) = join(capabilities(self, region), on_demand("Azure Database for PostgreSQL", region, None, terms.at)).await;
        Ok(offering(&locations?, size, terms.tier).map(|(location, edition, sku)| {
            let (prices, price_warnings) = listing.quote(size, |product| [size, size.trim_start_matches("Standard_")].into_iter().any(|name| product.has("armSkuName", name)));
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
                prices,
                price_warnings,
                restrictions: restriction.map(|reason| Restriction::Restricted { reason }).into_iter().collect(),
                ..
            }
        }))
    }
}

fn available(listed: &[Capability]) -> impl Iterator<Item = &Capability> { listed.iter().filter(|capability| matches!(capability.status.as_deref(), None | Some("Available" | "Default"))) }

fn offering<'locations>(locations: &'locations [Capability], size: &str, tier: Option<&str>) -> Option<(&'locations Capability, &'locations Capability, &'locations Capability)> {
    available(locations).find_map(|location| {
        let mut editions = available(&location.supported_server_editions).filter(|edition| tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier)));
        editions.find_map(|edition| {
            let sku = available(&edition.supported_server_skus).find(|sku| sku.name.eq_ignore_ascii_case(size))?;
            Some((location, edition, sku))
        })
    })
}

async fn capabilities(subscription: &Subscription, region: &str) -> Result<Vec<Capability>, ProviderError> {
    let url = subscription.resource_url(["providers", SERVERS.namespace, "locations", region, "capabilities"], SERVERS.version)?;
    subscription.client.list(url).try_collect().await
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
                .find(|mode| sku.supported_ha_mode.iter().flatten().any(|offered| offered == *mode))
                .ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the size lists no standby mode")))?,
        ),
    };
    Ok((edition.name.clone(), mode))
}
