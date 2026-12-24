use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::{GIB, MIB};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use jiff::Timestamp;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use zirbana_accounts::azure::{Client, Page, Subscription, resource_url};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::Price;
use zirbana_costs::prices::azure::{Meter, hourly};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::azure::PROVIDER;
use crate::quotas;
use crate::quotas::Quota;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CATALOG]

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
    fn offers(&self, at: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> {
        let listed = async move {
            let region = self.region()?;
            let (skus, (prices, failure)) = future::join(skus(&self.client, &self.id, region), machine_prices(region, None, at)).await;
            let skus = skus?;
            let machines = skus.iter().filter(|sku| is_named(sku.resource_type.as_deref(), "virtualMachines")).filter_map(|sku| Some((sku.name.clone()?, sku)));
            let offers = machines.map(|(name, sku)| {
                let prices = prices.get(&name.to_ascii_lowercase()).cloned().unwrap_or_default();
                let (hardware, _, storage) = hardware(sku, region, self.location().zone.as_deref());
                Ok(Offer { hardware, storage, locations: locations(sku, self), prices, price_warnings: failure.iter().map(ToString::to_string).collect(), ..Offer::new(PROVIDER, name) })
            });
            let offers = offers.collect::<Vec<_>>();
            Ok::<_, ProviderError>(stream::iter(offers))
        };
        listed.into_stream().try_flatten().boxed()
    }

    async fn offer(&self, size: &Size, at: Timestamp) -> Result<Offer, ProviderError> {
        let (size, region) = (size.name(PROVIDER)?, self.region()?);
        let (sku, (prices, failure)) = future::join(sku(&self.client, &self.id, region, size), machine_prices(region, Some(size), at)).await;
        let sku = sku?;
        let (hardware, _, storage) = hardware(&sku, region, self.location().zone.as_deref());
        let prices = prices.into_values().flatten().collect::<Vec<_>>();
        let missing = (prices.is_empty() && failure.is_none()).then(|| "Azure did not report a standard Linux consumption rate for this SKU and region".to_owned());
        let price_warnings = failure.map(|error| error.to_string()).into_iter().chain(missing).collect();
        Ok(Offer { hardware, storage, locations: locations(&sku, self), prices, price_warnings, ..Offer::new(PROVIDER, sku.name.clone().unwrap_or_else(|| size.to_owned())) })
    }

    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> {
        let (size, region) = (size.name(PROVIDER)?, self.region()?);
        let (sku, usage) = future::join(sku(&self.client, &self.id, region, size), quotas::azure::read(&self.client, &self.id, region)).await;
        let sku = sku?;
        let (_, cores, _) = hardware(&sku, region, self.location().zone.as_deref());
        Ok(quotas::azure::quotas(usage, (&self.id, region), sku.family.as_deref(), cores))
    }
}

async fn machine_prices(region: &str, size: Option<&str>, at: Timestamp) -> (BTreeMap<String, Vec<Price>>, Option<ProviderError>) {
    let is_plain_linux = |meter: &Meter| {
        meter.product_name.starts_with("Virtual Machines ")
            && ![" Windows", " SQL", " RHEL", " Red Hat", " SLES", " SUSE", " Ubuntu Pro"].into_iter().any(|license| meter.product_name.contains(license))
            && ![" Spot", " Low Priority"].into_iter().any(|suffix| meter.name.ends_with(suffix) || meter.sku_name.ends_with(suffix))
    };
    hourly("Virtual Machines", &region.to_ascii_lowercase(), size, at, is_plain_linux).await
}

fn is_named(text: Option<&str>, expected: &str) -> bool { text.is_some_and(|text| text.eq_ignore_ascii_case(expected)) }

async fn skus(client: &Client, subscription: &str, region: &str) -> Result<Arc<[ResourceSku]>, ProviderError> {
    let (subscription, region) = (subscription.to_ascii_lowercase(), region.to_ascii_lowercase());
    let read = async || {
        let mut url = resource_url(&subscription, &["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
        url.query_pairs_mut().append_pair("$filter", &format!("location eq '{}'", region.replace('\'', "''")));
        let pages = client.list(url, |page: &mut Page<ResourceSku>| page.next_link.take());
        pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, ProviderError>))).try_flatten().try_collect::<Vec<_>>().await.map(Arc::<[_]>::from)
    };
    client.cached(&format!("{subscription}/{region}"), read).await
}

pub(crate) async fn sku(client: &Client, subscription: &str, region: &str, size: &str) -> Result<ResourceSku, ProviderError> {
    let catalog = skus(client, subscription, region).await?;
    let matching = catalog.iter().filter(|sku| is_named(sku.resource_type.as_deref(), "virtualMachines") && is_named(sku.name.as_deref(), size));
    let current = matching.clone().find(|sku| regions(sku).any(|name| name.eq_ignore_ascii_case(region)));
    current.or_else(|| matching.clone().find(|sku| regions(sku).all(str::is_empty))).cloned().ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such VM size")))
}

fn regions(sku: &ResourceSku) -> impl Iterator<Item = &str> { sku.locations.iter().map(String::as_str).chain(sku.location_info.iter().filter_map(|info| info.location.as_deref())) }

fn locations(sku: &ResourceSku, subscription: &Subscription) -> BTreeSet<Location> {
    let place = subscription.location();
    let selected = place.region.as_deref().unwrap_or_default();
    let is_region = |name: &String| name.eq_ignore_ascii_case(selected);
    let zones = sku
        .location_info
        .iter()
        .filter(|info| info.location.as_ref().is_some_and(is_region))
        .flat_map(|info| info.zones.iter().chain(info.zone_details.iter().flat_map(|details| &details.name)))
        .filter(|id| !id.is_empty())
        .collect::<BTreeSet<_>>();
    let restrictions = sku
        .restrictions
        .iter()
        .filter_map(|rule| {
            let covered = rule.scope.as_ref().map_or(&[][..], |info| info.locations.as_slice());
            let location_rule = rule.kind.as_deref() == Some("Location");
            let values = rule.values.iter().filter(|_| location_rule || (rule.kind.as_deref() == Some("Zone") && covered.is_empty()));
            let applies = covered.iter().chain(values).any(is_region);
            (applies || (covered.is_empty() && (!location_rule || rule.values.is_empty()))).then_some((applies, rule))
        })
        .collect::<Vec<_>>();
    let listed = regions(sku).any(|name| name.eq_ignore_ascii_case(selected));
    let listed_elsewhere = regions(sku).any(|name| !name.is_empty());
    let region = match (listed, listed_elsewhere) {
        _ if restrictions.iter().any(|&(applies, rule)| applies && rule.kind.as_deref() == Some("Location")) => Availability::Unavailable,
        (false, true) => Availability::Unavailable,
        (true, _) if !restrictions.iter().any(|&(applies, rule)| rule.kind.as_deref() != Some("Zone") && (!applies || rule.kind.as_deref() != Some("Location"))) => Availability::Offered,
        _ => Availability::Unknown,
    };
    let zone_rules = restrictions.iter().copied().filter(|(_, rule)| rule.kind.as_deref() == Some("Zone"));
    let missing_zone = zone_rules.clone().any(|(applies, rule)| !applies || rule.scope.as_ref().is_none_or(|info| !info.zones.iter().any(|id| !id.is_empty())));
    let excluded = zone_rules.filter(|(applies, _)| *applies).filter_map(|(_, rule)| rule.scope.as_ref()).flat_map(|info| &info.zones).filter(|id| !id.is_empty()).collect::<BTreeSet<_>>();
    let zone = |id: &String| Location {
        kind: LocationKind::Zone { region: place.region.clone() },
        id: id.clone(),
        availability: match (zones.contains(id), excluded.contains(id), missing_zone, region) {
            (_, _, _, Availability::Unavailable) | (_, true, _, _) => Availability::Unavailable,
            (false, _, _, _) if !zones.is_empty() => Availability::Unavailable,
            (false, _, _, _) | (_, _, true, _) => Availability::Unknown,
            _ => region,
        },
    };
    match &place.zone {
        Some(id) => BTreeSet::from([zone(id)]),
        None => {
            let whole = Location { kind: LocationKind::Region, id: selected.to_owned(), availability: region };
            core::iter::once(whole).chain(zones.iter().copied().map(zone)).collect()
        }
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
    let cores = limits.get("vCPUs").and_then(|value| value.parse::<u32>().ok()).filter(|&count| count > 0);
    let vcpus = limits.get("vCPUsAvailable").map_or(cores, |value| value.parse::<u32>().ok().filter(|&count| count > 0));
    let memory_bytes = limits.get("MemoryGB").and_then(|value| value.parse::<Decimal>().ok()?.checked_mul(GIB.into())?.to_u64()).filter(|&bytes| bytes > 0);
    let storage = limits.get("MaxResourceVolumeMB").and_then(|value| value.parse::<u64>().ok()?.checked_mul(MIB)).map(Storage::Local);
    let gpus = limits.get("GPUs").and_then(|value| value.parse().ok());
    let architectures = limits.get("CpuArchitectureType").into_iter().copied().map(architecture).collect();
    (Hardware { vcpus, memory_bytes, gpus, architectures, ..Hardware::default() }, cores, storage)
}
