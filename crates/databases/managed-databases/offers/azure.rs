use async_trait::async_trait;
use bytesize::MIB;
use futures::future::join;
use futures::{Stream, TryStreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Deserializer};
use zirbana_accounts::azure::{Page, Subscription, resource_url};
use zirbana_accounts::http::gather;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_costs::prices::azure::hourly;

use super::{Catalog, Offer, Terms};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const API_VERSION: &str = "2026-10-01";

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn list(&self, terms: &Terms<'_>) -> Result<Option<Offer>, ProviderError> {
        let (region, size) = (self.region()?, terms.size);
        let ((locations, incomplete), listing) = join(gather(capabilities(self)?), hourly("Azure Database for PostgreSQL", region, Some(size), terms.at)).await;
        let editions =
            locations.iter().filter(|location| is_available(location.status.as_deref())).flat_map(|location| location.supported_server_editions.iter().map(move |edition| (location, edition)));
        let offered = editions.filter(|(_, edition)| terms.tier.is_none_or(|tier| edition.name.eq_ignore_ascii_case(tier)));
        let rows = offered.filter_map(|(location, edition)| Some((location, edition, edition.sku(size)?))).collect::<Vec<_>>();
        if rows.is_empty() {
            return incomplete.map_or(Ok(None), Err);
        }
        let vcpus = rows.iter().map(|(_, _, sku)| sku.v_cores).all_equal_value().ok().flatten();
        let memory_bytes = rows.iter().map(|(_, _, sku)| sku.supported_memory_per_vcore_mb?.checked_mul(MIB)?.checked_mul(sku.v_cores?.into())).all_equal_value().ok().flatten();
        let undersized = (vcpus.is_none() || memory_bytes.is_none()).then(|| format!("Azure reports conflicting or partial vCPU counts or memory sizes for {size}"));
        let (prices, unpriced) = listing.quote(size, |_| true);
        let restrictions = rows.iter().filter_map(|(location, ..)| location.restriction(region)).unique();
        Ok(Some(Offer {
            engine: terms.engine,
            versions: rows.iter().flat_map(|(location, ..)| &location.supported_server_versions).map(|version| version.name.clone()).collect(),
            zones: rows.iter().flat_map(|(_, _, sku)| sku.supported_zones.iter().cloned()).collect(),
            storage: rows.iter().flat_map(|(_, edition, _)| &edition.supported_storage_editions).map(|storage| storage.name.clone()).collect(),
            high_availability: rows.iter().map(|(_, _, sku)| sku.supported_ha_mode.as_ref().map(|modes| !modes.is_empty())).all_equal_value().ok().flatten(),
            memory_bytes,
            vcpus,
            prices,
            warnings: restrictions.chain(incomplete.map(|error| error.to_string())).chain(unpriced).chain(undersized).collect(),
            ..
        }))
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
    #[serde(default, deserialize_with = "available")]
    supported_server_editions: Vec<Edition>,
    #[serde(default, deserialize_with = "available")]
    supported_server_versions: Vec<Named>,
}

#[derive(Deserialize)]
struct Feature {
    name: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Edition {
    name: String,
    #[serde(default, deserialize_with = "available")]
    supported_server_skus: Vec<Sku>,
    #[serde(default, deserialize_with = "available")]
    supported_storage_editions: Vec<Named>,
}

impl Edition {
    fn sku(&self, size: &str) -> Option<&Sku> { self.supported_server_skus.iter().find(|sku| sku.name.eq_ignore_ascii_case(size)) }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sku {
    name: String,
    v_cores: Option<u32>,
    #[serde(rename = "supportedMemoryPerVcoreMb")]
    supported_memory_per_vcore_mb: Option<u64>,
    #[serde(default)]
    supported_zones: Vec<String>,
    supported_ha_mode: Option<Vec<String>>,
}

impl Location {
    fn restriction(&self, region: &str) -> Option<String> {
        let features = self.supported_features.iter().filter(|feature| matches!(feature.name.as_deref(), Some("Restricted" | "OfferRestricted")));
        let statuses = features.map(|feature| feature.status.as_deref()).chain(self.restricted.as_deref().map(Some)).collect::<Vec<_>>();
        match statuses.as_slice() {
            stated if stated.contains(&Some("Enabled")) => Some(self.reason.clone().unwrap_or_else(|| format!("Subscription restricted in {region}"))),
            [_, ..] if statuses.iter().all(|status| *status == Some("Disabled")) => None,
            _ => Some(format!("No confirmed subscription restriction status for {region}")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn is_available(status: Option<&str>) -> bool { matches!(status, None | Some("Available" | "Default")) }

fn available<'wire, D, T>(listed: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'wire>,
    T: Deserialize<'wire>,
{
    #[derive(Deserialize)]
    struct Offered<T> {
        status: Option<String>,
        #[serde(flatten)]
        item: T,
    }
    Ok(Vec::<Offered<T>>::deserialize(listed)?.into_iter().filter(|offered| is_available(offered.status.as_deref())).map(|offered| offered.item).collect())
}

fn capabilities(subscription: &Subscription) -> Result<impl Stream<Item = Result<Location, ProviderError>> + Send, ProviderError> {
    let url = resource_url(&subscription.id, &["providers", "Microsoft.DBforPostgreSQL", "locations", subscription.region()?, "capabilities"], API_VERSION)?;
    let pages = subscription.client.list(url, |page: &mut Page<Location>| page.next_link.take());
    Ok(pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten())
}

pub(crate) async fn tier_of(subscription: &Subscription, size: &str) -> Result<String, ProviderError> {
    let locations = capabilities(subscription)?.try_collect::<Vec<_>>().await?;
    let mut editions = locations.iter().flat_map(|location| &location.supported_server_editions);
    editions.find(|edition| edition.sku(size).is_some()).map(|edition| edition.name.clone()).ok_or_else(|| Provider::Azure.refuse(size, Refusal::Unsupported("the region lists no such server size")))
}
