use core::num::NonZero;

use async_trait::async_trait;
use bytesize::MIB;
use futures::{TryStreamExt, stream};
use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::azure::{Client, Page, resource_url};
use zirbana_accounts::{Provider, ProviderError};

use super::{Offer, OfferProvider, collect_until_failure, not_offered};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const API_VERSION: &str = "2026-10-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Offers {
    pub client: Client,
    pub subscription: String,
    pub region: String,
    pub tier: String,
}

#[async_trait(?Send)]
impl OfferProvider for Offers {
    async fn list(&self, size: &str, _: Option<NonZero<u16>>) -> Result<Offer, ProviderError> {
        let Self { client, subscription, region, tier } = self;
        let path = ["providers", "Microsoft.DBforPostgreSQL", "locations", region, "capabilities"];
        let url = resource_url(subscription, &path, API_VERSION)?;
        let (locations, incomplete) =
            collect_until_failure(client.list(url, |page: &mut Page<Location>| page.next_link.take()).map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten()).await;
        let accepts = |status: Option<&str>| matches!(status, None | Some("Available" | "Default"));
        let editions = locations.iter().filter(|location| accepts(location.status.as_deref())).flat_map(|location| {
            location
                .supported_server_editions
                .iter()
                .filter(|edition| accepts(edition.status.as_deref()) && edition.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(tier)))
                .map(move |edition| (location, edition))
        });
        let rows = editions
            .flat_map(|(location, edition)| {
                edition
                    .supported_server_skus
                    .iter()
                    .filter(|sku| accepts(sku.status.as_deref()) && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size)))
                    .map(move |sku| (location, edition, sku))
            })
            .collect::<Vec<_>>();
        if rows.is_empty() {
            return Err(incomplete.unwrap_or_else(|| not_offered(Provider::Azure, &format!("{tier}/{size}"), &format!("{subscription}/{region}"))));
        }
        let versions = rows.iter().flat_map(|(location, _, _)| &location.supported_server_versions).filter(|row| accepts(row.status.as_deref())).filter_map(|row| row.name.clone()).collect();
        let storage = rows.iter().flat_map(|(_, edition, _)| &edition.supported_storage_editions).filter(|row| accepts(row.status.as_deref())).filter_map(|row| row.name.clone()).collect();
        let zones = rows.iter().flat_map(|(_, _, sku)| sku.supported_zones.iter().cloned()).collect();
        let vcpus_state = rows.iter().map(|(_, _, sku)| sku.v_cores.filter(|&cores| cores > 0)).all_equal_value();
        let memory_state = rows
            .iter()
            .map(|(_, _, sku)| {
                let cores = sku.v_cores.filter(|&cores| cores > 0)?;
                sku.supported_memory_per_vcore_mb?.checked_mul(MIB)?.checked_mul(u64::from(cores)).filter(|&bytes| bytes > 0)
            })
            .all_equal_value();
        let high_availability = rows
            .iter()
            .map(|(_, _, sku)| {
                sku.supported_ha_mode
                    .iter()
                    .any(|mode| matches!(mode.as_str(), "SameZone" | "ZoneRedundant"))
                    .then_some(true)
                    .or_else(|| (!sku.supported_ha_mode.is_empty() && sku.supported_ha_mode.iter().all(|mode| mode == "Disabled")).then_some(false))
            })
            .all_equal_value()
            .ok()
            .flatten();
        let warnings = rows
            .iter()
            .filter_map(|(location, _, _)| location.restriction(region))
            .chain(incomplete.map(|error| error.to_string()))
            .chain(vcpus_state.is_err().then(|| format!("Azure reports conflicting or partial vCPU counts for {size}")))
            .chain(memory_state.is_err().then(|| format!("Azure reports conflicting or partial memory sizes for {size}")))
            .chain(high_availability.is_none().then(|| format!("High availability support differs or is unreported for {size}")))
            .unique()
            .collect();
        let vcpus = vcpus_state.ok().flatten();
        let memory_bytes = memory_state.ok().flatten();
        Ok(Offer { versions, zones, storage, high_availability, memory_bytes, vcpus, warnings, ..Offer::default() })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    status: Option<String>,
    reason: Option<String>,
    restricted: Option<String>,
    #[serde(default)]
    supported_features: Vec<Feature>,
    #[serde(default)]
    supported_server_editions: Vec<Edition>,
    #[serde(default)]
    supported_server_versions: Vec<Capability>,
}

#[derive(Deserialize)]
struct Feature {
    name: String,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Capability {
    name: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edition {
    name: Option<String>,
    status: Option<String>,
    #[serde(default)]
    supported_server_skus: Vec<Sku>,
    #[serde(default)]
    supported_storage_editions: Vec<Capability>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sku {
    name: Option<String>,
    status: Option<String>,
    v_cores: Option<u32>,
    #[serde(rename = "supportedMemoryPerVcoreMb")]
    supported_memory_per_vcore_mb: Option<u64>,
    #[serde(default)]
    supported_zones: Vec<String>,
    #[serde(default)]
    supported_ha_mode: Vec<String>,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let restrictions = self
            .supported_features
            .iter()
            .filter(|feature| matches!(feature.name.as_str(), "Restricted" | "OfferRestricted"))
            .map(|feature| feature.status.as_deref())
            .chain(self.restricted.as_deref().map(Some));
        match restrictions.min_by_key(|status| match status {
            Some("Enabled") => 0,
            Some("Disabled") => 2,
            _ => 1,
        }) {
            Some(Some("Enabled")) => Some(self.reason.clone().filter(|reason| !reason.trim().is_empty()).unwrap_or_else(|| format!("Subscription restricted in {region}"))),
            Some(Some("Disabled")) => None,
            _ => Some(format!("No confirmed subscription restriction status for {region}")),
        }
    }
}
