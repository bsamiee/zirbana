use std::collections::BTreeSet;
use std::error::Report;

use async_trait::async_trait;
use azure_core::http::Url;
use bytesize::MIB;
use futures::TryStreamExt;
use futures::future::join;
use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::azure::{ResourceType, Subscription, resource_url};
use zirbana_accounts::http::gather;
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};
use zirbana_costs::prices::azure::hourly;

use super::{Catalog, Offer, Terms};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SERVERS: ResourceType = ResourceType { namespace: "Microsoft.DBforPostgreSQL", name: "flexibleServers", version: "2026-10-01" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capability<T> {
    name: String,
    status: Option<String>,
    #[serde(flatten)]
    detail: T,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Location {
    reason: Option<String>,
    supported_features: Vec<Capability<()>>,
    supported_server_editions: Vec<Capability<Edition>>,
    supported_server_versions: Vec<Capability<()>>,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let features = self.supported_features.iter().filter(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted"));
        let statuses = features.map(|feature| feature.status.as_deref()).collect::<BTreeSet<_>>();
        match () {
            () if statuses.contains(&Some("Enabled")) => Some(self.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}"))),
            () if statuses.iter().eq(&[Some("Disabled")]) => None,
            () => Some(format!("No confirmed subscription restriction status for {region}")),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Edition {
    #[serde(rename = "supportedServerSkus")]
    sizes: Vec<Capability<Sku>>,
    #[serde(rename = "supportedStorageEditions")]
    storage: Vec<Capability<()>>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Sku {
    v_cores: Option<u32>,
    supported_memory_per_vcore_mb: Option<u64>,
    supported_zones: Vec<String>,
    supported_ha_mode: Option<Vec<String>>,
}

impl Sku {
    fn standby(&self) -> Option<&'static str> { ["ZoneRedundant", "SameZone"].into_iter().find(|mode| self.supported_ha_mode.iter().flatten().any(|held| held == mode)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let capabilities = self.client.list::<Capability<Location>>(regional_capabilities(self)?);
        let ((locations, incomplete), listing) = join(gather(capabilities), hourly("Azure Database for PostgreSQL", region, None, terms.at)).await;
        let editions = available(&locations).flat_map(|location| available(&location.detail.supported_server_editions).map(move |edition| (&location.detail, edition)));
        let offered = editions.filter(|(_, edition)| terms.tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier)));
        let rows = offered.filter_map(|(location, Capability { detail: edition, .. })| {
            let sku = available(&edition.sizes).find(|sku| sku.name.eq_ignore_ascii_case(size))?;
            Some((location, edition, &sku.detail))
        });
        let rows = rows.collect::<Vec<_>>();
        if rows.is_empty() {
            return incomplete.map_or(Ok(None), Err);
        }
        let vcpus = rows.iter().map(|(_, _, sku)| sku.v_cores).all_equal_value().ok().flatten();
        let memory_bytes = rows.iter().map(|(_, _, sku)| sku.supported_memory_per_vcore_mb?.checked_mul(MIB)?.checked_mul(sku.v_cores?.into())).all_equal_value().ok().flatten();
        let undersized = (vcpus.is_none() || memory_bytes.is_none()).then(|| format!("Azure reports conflicting or partial vCPU counts or memory sizes for {size}"));
        let (prices, unpriced) = listing.quote(size, |product| [size, size.trim_start_matches("Standard_")].into_iter().any(|name| product.has("armSkuName", name)));
        let restrictions = rows.iter().filter_map(|(location, ..)| location.restriction(region)).unique();
        Ok(Some(Offer {
            engine: terms.engine.clone(),
            versions: rows.iter().flat_map(|(location, ..)| available(&location.supported_server_versions)).map(|version| version.name.clone()).collect(),
            zones: rows.iter().flat_map(|(_, _, sku)| sku.supported_zones.iter().cloned()).collect(),
            storage: rows.iter().flat_map(|(_, edition, _)| available(&edition.storage)).map(|storage| storage.name.clone()).collect(),
            high_availability: rows.iter().map(|(_, _, sku)| sku.supported_ha_mode.as_ref().map(|_| sku.standby().is_some())).all_equal_value().ok().flatten(),
            memory_bytes,
            vcpus,
            prices,
            warnings: restrictions.chain(incomplete.map(|error| Report::new(error).to_string())).chain(unpriced).chain(undersized).collect(),
            ..
        }))
    }
}

fn available<T>(listed: &[Capability<T>]) -> impl Iterator<Item = &Capability<T>> { listed.iter().filter(|capability| matches!(capability.status.as_deref(), None | Some("Available" | "Default"))) }

pub(crate) fn regional_capabilities(subscription: &Subscription) -> Result<Url, ProviderError> {
    resource_url(&subscription.id, &["providers", SERVERS.namespace, "locations", subscription.region()?, "capabilities"], SERVERS.version)
}

pub(crate) async fn compute(subscription: &Subscription, capabilities: Url, size: &str) -> Result<(String, Option<&'static str>), ProviderError> {
    let locations = subscription.client.list::<Capability<Location>>(capabilities).try_collect::<Vec<_>>().await?;
    let found = locations.into_iter().flat_map(|location| location.detail.supported_server_editions).find_map(|Capability { name, detail, .. }| {
        let sku = detail.sizes.iter().find(|sku| sku.name.eq_ignore_ascii_case(size))?;
        Some((name, sku.detail.standby()))
    });
    found.ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("Azure lists no such server size there")))
}
