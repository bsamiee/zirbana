use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join;
use futures::{Stream, TryStreamExt, stream};
use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::azure::{Page, Subscription, resource_url};
use zirbana_accounts::http::gather;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_costs::prices::azure::hourly;

use super::{Catalog, Offer, Terms, not_offered};
use crate::servers::Engine;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Azure;

pub(crate) const API_VERSION: &str = "2026-10-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn list(&self, terms: &Terms<'_>) -> Result<Offer, ProviderError> {
        let region = self.region()?;
        let missing = || not_offered(PROVIDER, terms, &format!("{}/{region}", self.id));
        (terms.engine == Engine::Postgres).ok_or_else(missing)?;
        let ((locations, incomplete), (prices, unpriced)) = join(gather(capabilities(self)?), hourly("Azure Database for PostgreSQL", region, Some(terms.size), terms.at, |_| true)).await;
        let size = terms.size;
        let accepts = |status: Option<&str>| matches!(status, None | Some("Available" | "Default"));
        let editions = locations.iter().filter(|location| accepts(location.status.as_deref())).flat_map(|location| {
            location
                .supported_server_editions
                .iter()
                .filter(|edition| accepts(edition.status.as_deref()) && edition.name.as_ref().is_some_and(|name| terms.tier.is_none_or(|tier| name.eq_ignore_ascii_case(tier))))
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
            return Err(incomplete.unwrap_or_else(missing));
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
        let high_availability = rows.iter().map(|(_, _, sku)| sku.supported_ha_mode.as_ref().map(|modes| !modes.is_empty())).all_equal_value().ok().flatten();
        let warnings = rows
            .iter()
            .filter_map(|(location, _, _)| location.restriction(region))
            .chain([incomplete, unpriced].into_iter().flatten().map(|error| error.to_string()))
            .chain(vcpus_state.is_err().then(|| format!("Azure reports conflicting or partial vCPU counts for {size}")))
            .chain(memory_state.is_err().then(|| format!("Azure reports conflicting or partial memory sizes for {size}")))
            .chain(high_availability.is_none().then(|| format!("High availability support differs or is unreported for {size}")))
            .unique()
            .collect();
        let vcpus = vcpus_state.ok().flatten();
        let memory_bytes = memory_state.ok().flatten();
        Ok(Offer { versions, zones, storage, high_availability, memory_bytes, vcpus, prices: prices.into_values().flatten().collect(), warnings, ..Offer::new(terms.engine) })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    status: Option<String>,
    reason: Option<String>,
    restricted: Option<String>,
    #[serde(default)]
    supported_features: Vec<Capability>,
    #[serde(default)]
    supported_server_editions: Vec<Edition>,
    #[serde(default)]
    supported_server_versions: Vec<Capability>,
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
    supported_ha_mode: Option<Vec<String>>,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let restrictions = self
            .supported_features
            .iter()
            .filter(|feature| matches!(feature.name.as_deref(), Some("Restricted" | "OfferRestricted")))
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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn capabilities(subscription: &Subscription) -> Result<impl Stream<Item = Result<Location, ProviderError>> + Send, ProviderError> {
    let url = resource_url(&subscription.id, &["providers", "Microsoft.DBforPostgreSQL", "locations", subscription.region()?, "capabilities"], API_VERSION)?;
    let pages = subscription.client.list(url, |page: &mut Page<Location>| page.next_link.take());
    Ok(pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten())
}

pub(crate) async fn tier_of(subscription: &Subscription, size: &str) -> Result<String, ProviderError> {
    let locations = capabilities(subscription)?.try_collect::<Vec<_>>().await?;
    let holds = |edition: &&Edition| edition.supported_server_skus.iter().any(|sku| sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size)));
    let found = locations.iter().flat_map(|location| &location.supported_server_editions).find(holds).and_then(|edition| edition.name.clone());
    found.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such server size")))
}
