use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::{GIB, MIB};
use futures::{TryStreamExt, future};
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use zirbana_accounts::azure::{Client, Page, Subscription, resource_url};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::Product;
use zirbana_costs::prices::azure::hourly;

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::azure::PROVIDER;
use crate::quotas;
use crate::quotas::Quota;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResourceSku {
    name: Option<String>,
    resource_type: Option<String>,
    family: Option<String>,
    #[serde(default)]
    locations: Vec<String>,
    #[serde(default)]
    location_info: Vec<SkuLocation>,
    #[serde(default)]
    restrictions: Vec<Restriction>,
    #[serde(default)]
    capabilities: Vec<Capability>,
}

impl ResourceSku {
    fn regions(&self) -> impl Iterator<Item = &str> { self.locations.iter().map(String::as_str).chain(self.location_info.iter().filter_map(|info| info.location.as_deref())) }

    fn is_listed(&self, region: &str) -> bool { self.regions().any(|name| name.eq_ignore_ascii_case(region)) }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkuLocation {
    location: Option<String>,
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    zone_details: Vec<Zone>,
}

#[derive(Debug, Clone, Deserialize)]
struct Zone {
    #[serde(default)]
    name: Vec<String>,
    #[serde(default)]
    capabilities: Vec<Capability>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Restriction {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    values: Vec<String>,
    #[serde(rename = "restrictionInfo")]
    scope: Option<RestrictionScope>,
}

#[derive(Debug, Clone, Deserialize)]
struct RestrictionScope {
    #[serde(default)]
    zones: Vec<String>,
    #[serde(default)]
    locations: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Capability {
    name: Option<String>,
    pub value: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Subscription {
    async fn offers(&self, size: Option<&Size>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (size, region) = (size.map(|size| size.name(PROVIDER)).transpose()?, self.region()?);
        let machines = async {
            match size {
                Some(size) => Ok(vec![sku(&self.client, &self.id, region, size).await?]),
                None => skus(&self.client, &self.id, region).await.map(|skus| skus.to_vec()),
            }
        };
        let (machines, listing) = future::join(machines, hourly("Virtual Machines", region, size, at)).await;
        let offers = machines?.into_iter().filter_map(|sku| {
            let (hardware, _, storage) = hardware(&sku, region, self.location().zone.as_deref());
            let locations = locations(&sku, self);
            let name = sku.name?;
            let (prices, price_warnings) = listing.quote(&name, |product| product.has("armSkuName", &name) && is_plain_linux(product));
            Some(Offer { provider: PROVIDER, name, hardware, storage, locations, prices, price_warnings, .. })
        });
        Ok(offers.collect())
    }

    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (size, region) = (size.name(PROVIDER)?, self.region()?);
        let sku = sku(&self.client, &self.id, region, size).await?;
        let (_, cores, _) = hardware(&sku, region, self.location().zone.as_deref());
        quotas::azure::read(self, sku.family.as_deref(), cores).await
    }
}

fn is_plain_linux(product: &Product) -> bool {
    let text = |attribute: &str| product.attributes.get(attribute).map_or("", String::as_str);
    let (name, sku, meter) = (text("productName"), text("skuName"), text("meterName"));
    name.starts_with("Virtual Machines ")
        && ![" Windows", " SQL", " RHEL", " Red Hat", " SLES", " SUSE", " Ubuntu Pro"].into_iter().any(|license| name.contains(license))
        && ![" Spot", " Low Priority"].into_iter().any(|suffix| meter.ends_with(suffix) || sku.ends_with(suffix))
}

async fn skus(client: &Client, subscription: &str, region: &str) -> Result<Arc<[ResourceSku]>, ProviderError> {
    let (subscription, region) = (subscription.to_ascii_lowercase(), region.to_ascii_lowercase());
    let read = async || {
        let mut url = resource_url(&subscription, &["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
        url.query_pairs_mut().append_pair("$filter", &format!("location eq '{}'", region.replace('\'', "''")));
        let pages = client.list(url, |page: &mut Page<ResourceSku>| page.next_link.take()).try_collect::<Vec<_>>().await?;
        let machines = pages.into_iter().flat_map(|page| page.value).filter(|sku| sku.resource_type.as_deref().is_some_and(|kind| kind.eq_ignore_ascii_case("virtualMachines")));
        Ok(machines.collect::<Arc<[_]>>())
    };
    client.cached(&format!("{subscription}/{region}"), read).await
}

pub(crate) async fn sku(client: &Client, subscription: &str, region: &str, size: &str) -> Result<ResourceSku, ProviderError> {
    let catalog = skus(client, subscription, region).await?;
    let matching = catalog.iter().filter(|sku| sku.name.as_deref().is_some_and(|name| name.eq_ignore_ascii_case(size)));
    let current = matching.clone().find(|sku| sku.is_listed(region));
    current.or_else(|| matching.clone().find(|sku| sku.regions().all(str::is_empty))).cloned().ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such VM size")))
}

fn locations(sku: &ResourceSku, subscription: &Subscription) -> BTreeSet<Location> {
    let place = subscription.location();
    let selected = place.region.as_deref().unwrap_or_default();
    let is_region = |name: &String| name.eq_ignore_ascii_case(selected);
    let details = sku.location_info.iter().filter(|info| info.location.as_ref().is_some_and(is_region));
    let zones = details.flat_map(|info| info.zones.iter().chain(info.zone_details.iter().flat_map(|zone| &zone.name))).collect::<BTreeSet<_>>();
    let restrictions = |kind: &'static str| {
        let of_kind = sku.restrictions.iter().filter(move |rule| rule.kind.as_deref() == Some(kind));
        of_kind.filter(|rule| rule.values.iter().chain(rule.scope.iter().flat_map(|scope| &scope.locations)).any(is_region))
    };
    let excluded = restrictions("Zone").flat_map(|rule| rule.scope.iter().flat_map(|scope| &scope.zones)).collect::<BTreeSet<_>>();
    let region = match sku.is_listed(selected) {
        _ if restrictions("Location").next().is_some() => Availability::Unavailable,
        true => Availability::Offered,
        false if sku.regions().all(str::is_empty) => Availability::Unknown,
        false => Availability::Unavailable,
    };
    let zone = |id: &String| Location {
        kind: LocationKind::Zone { region: place.region.clone() },
        id: id.clone(),
        availability: match region {
            _ if excluded.contains(id) || (!zones.is_empty() && !zones.contains(id)) => Availability::Unavailable,
            Availability::Offered if zones.is_empty() => Availability::Unknown,
            region => region,
        },
    };
    match &place.zone {
        Some(id) => [zone(id)].into(),
        None => iter::once(Location { kind: LocationKind::Region, id: selected.to_owned(), availability: region }).chain(zones.iter().copied().map(zone)).collect(),
    }
}
pub(crate) fn hardware(sku: &ResourceSku, region: &str, zone: Option<&str>) -> (Hardware, Option<u32>, Option<Storage>) {
    let zonal = sku
        .location_info
        .iter()
        .filter(|info| info.location.as_deref().is_some_and(|location| location.eq_ignore_ascii_case(region)))
        .flat_map(|info| &info.zone_details)
        .filter(|detail| zone.is_some_and(|zone| detail.name.iter().any(|name| name == zone)))
        .flat_map(|detail| &detail.capabilities);
    let limits = sku.capabilities.iter().chain(zonal).filter_map(|capability| capability.name.as_deref().zip(capability.value.as_deref())).collect::<BTreeMap<_, _>>();
    let count = |name: &str| limits.get(name).and_then(|value| value.parse::<u32>().ok()).filter(|&count| count > 0);
    let cores = count("vCPUs");
    let vcpus = if limits.contains_key("vCPUsAvailable") { count("vCPUsAvailable") } else { cores };
    let memory_bytes = limits.get("MemoryGB").and_then(|value| value.parse::<Decimal>().ok()?.checked_mul(GIB.into())?.to_u64()).filter(|&bytes| bytes > 0);
    let storage = limits.get("MaxResourceVolumeMB").and_then(|value| value.parse::<u64>().ok()?.checked_mul(MIB)).map(Storage::Local);
    let gpus = limits.get("GPUs").and_then(|value| value.parse().ok());
    let architectures = limits.get("CpuArchitectureType").into_iter().copied().map(architecture).collect();
    (Hardware { vcpus, memory_bytes, gpus, architectures, ..Hardware::default() }, cores, storage)
}
