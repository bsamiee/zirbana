use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use bytesize::{GIB, MIB};
use futures::{Stream, TryStreamExt, future};
use jiff::Timestamp;
use reqwest::Url;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use zirbana_document::provider::azure::VirtualMachine;

use crate::account::Provider;
use crate::azure::{COMPUTE_API, Page, ResourceManager, resource};
use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, Quota, QuotaScope, Storage, architecture};
use crate::error::{VendorsError, sdk};
use crate::http::{client, pages};

// --- [MODELS] --------------------------------------------------------------------------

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
struct Capability {
    name: Option<String>,
    value: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    name: Option<Capability>,
    current_value: Option<u64>,
    limit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Rates {
    items: Vec<Rate>,
    next_page_link: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rate {
    product_name: String,
    sku_name: String,
    sku_id: String,
    meter_name: String,
    meter_id: String,
    arm_region_name: String,
    arm_sku_name: String,
    #[serde(rename = "type")]
    price_type: String,
    is_primary_meter_region: Option<bool>,
    effective_start_date: Option<String>,
    currency_code: String,
    unit_of_measure: String,
    #[serde(with = "rust_decimal::serde::arbitrary_precision")]
    tier_minimum_units: Decimal,
    #[serde(with = "rust_decimal::serde::arbitrary_precision")]
    retail_price: Decimal,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn drain<Batch, Items: IntoIterator>(stream: impl Stream<Item = Result<Batch, VendorsError>>, mut items: impl FnMut(Batch) -> Items) -> (Vec<Items::Item>, Option<VendorsError>) {
    let mut stream = pin!(stream);
    let mut rows = Vec::new();
    loop {
        match stream.try_next().await {
            Ok(Some(page)) => rows.extend(items(page)),
            Ok(None) => break (rows, None),
            Err(error) => break (rows, Some(error)),
        }
    }
}

fn regions(sku: &ResourceSku) -> impl Iterator<Item = &str> { sku.locations.iter().map(String::as_str).chain(sku.location_info.iter().filter_map(|info| info.location.as_deref())) }

fn places(sku: &ResourceSku, machine: &VirtualMachine) -> BTreeSet<Place> {
    let regional = |region: &String| region.eq_ignore_ascii_case(&machine.region);
    let zones = sku
        .location_info
        .iter()
        .filter(|info| info.location.as_ref().is_some_and(regional))
        .flat_map(|info| info.zones.iter().chain(info.zone_details.iter().flat_map(|details| &details.name)))
        .filter(|id| !id.is_empty())
        .collect::<BTreeSet<_>>();
    let restrictions = sku
        .restrictions
        .iter()
        .filter_map(|rule| {
            let locations = rule.scope.as_ref().map_or(&[][..], |info| info.locations.as_slice());
            let location_rule = rule.kind.as_deref() == Some("Location");
            let values = rule.values.iter().filter(|_| location_rule || (rule.kind.as_deref() == Some("Zone") && locations.is_empty()));
            let applies = locations.iter().chain(values).any(regional);
            (applies || (locations.is_empty() && (!location_rule || rule.values.is_empty()))).then_some((applies, rule))
        })
        .collect::<Vec<_>>();
    let listed = regions(sku).any(|name| name.eq_ignore_ascii_case(&machine.region));
    let listed_elsewhere = regions(sku).any(|name| !name.is_empty());
    let region = match (listed, listed_elsewhere) {
        _ if restrictions.iter().any(|&(applies, rule)| applies && rule.kind.as_deref() == Some("Location")) => Availability::Unavailable,
        (false, true) => Availability::Unavailable,
        (true, _) if !restrictions.iter().any(|&(applies, rule)| rule.kind.as_deref() != Some("Zone") && (!applies || rule.kind.as_deref() != Some("Location"))) => Availability::Offered,
        _ => Availability::Unconfirmed,
    };
    let zone_rules = restrictions.iter().copied().filter(|(_, rule)| rule.kind.as_deref() == Some("Zone"));
    let missing_zone = zone_rules.clone().any(|(applies, rule)| !applies || rule.scope.as_ref().is_none_or(|info| !info.zones.iter().any(|id| !id.is_empty())));
    let excluded = zone_rules
        .filter(|(applies, _)| *applies)
        .filter_map(|(_, rule)| rule.scope.as_ref())
        .flat_map(|info| &info.zones)
        .filter(|id| !id.is_empty())
        .collect::<BTreeSet<_>>();
    let zone = |id: &String| Place {
        location: Location::Zone { region: Some(machine.region.clone()) },
        id: id.clone(),
        availability: match (zones.contains(id), excluded.contains(id), missing_zone, region) {
            (_, _, _, Availability::Unavailable) | (_, true, _, _) => Availability::Unavailable,
            (false, _, _, _) if !zones.is_empty() => Availability::Unavailable,
            (false, _, _, _) | (_, _, true, _) => Availability::Unconfirmed,
            _ => region,
        },
    };
    match &machine.zone {
        Some(id) => BTreeSet::from([zone(id)]),
        None => {
            let place = Place { location: Location::Region, id: machine.region.clone(), availability: region };
            core::iter::once(place).chain(zones.iter().copied().map(zone)).collect()
        }
    }
}

pub(crate) async fn sku(manager: &ResourceManager, subscription: &str, region: &str, size: &str) -> Result<ResourceSku, VendorsError> {
    let catalog = manager.skus(subscription, region).await?;
    let matching = catalog.iter().filter(|sku| sku.resource_type.as_deref().is_some_and(|kind| kind.eq_ignore_ascii_case("virtualMachines")) && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size)));
    let current = matching.clone().find(|sku| regions(sku).any(|name| name.eq_ignore_ascii_case(region)));
    current.or_else(|| matching.clone().find(|sku| regions(sku).all(str::is_empty))).cloned().ok_or_else(|| VendorsError::MissingOffering {
        provider: Provider::Azure,
        sku: size.to_owned(),
        location: region.to_owned(),
    })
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

async fn prices(region: &str, size: &str, at: Timestamp) -> Result<(Vec<Price>, Vec<String>), VendorsError> {
    let region = region.to_ascii_lowercase();
    let mut url = Url::parse("https://prices.azure.com/api/retail/prices").map_err(sdk(Provider::Azure, "address retail pricing"))?;
    let filter = format!("serviceName eq 'Virtual Machines' and armRegionName eq '{}' and armSkuName eq '{}' and priceType eq 'Consumption'", region.replace('\'', "''"), size.replace('\'', "''"));
    url.query_pairs_mut().append_pair("api-version", "2023-01-01-preview").append_pair("meterRegion", "'primary'").append_pair("$filter", &filter);
    let client = client()?;
    let rates = pages(Provider::Azure, &client, None, url, |page: &mut Rates| page.next_page_link.take().filter(|link| !link.is_empty()));
    let (rows, failure) = drain(rates, |page| page.items).await;
    let candidates = rows
        .into_iter()
        .filter(|rate| {
            rate.arm_region_name.eq_ignore_ascii_case(&region)
                && rate.arm_sku_name.eq_ignore_ascii_case(size)
                && rate.price_type == "Consumption"
                && rate.is_primary_meter_region != Some(false)
                && rate.unit_of_measure == "1 Hour"
                && rate.tier_minimum_units.is_zero()
                && rate.product_name.starts_with("Virtual Machines ")
                && ![" Windows", " SQL", " RHEL", " Red Hat", " SLES", " SUSE", " Ubuntu Pro"].into_iter().any(|license| rate.product_name.contains(license))
                && ![" Spot", " Low Priority"].into_iter().any(|suffix| rate.meter_name.ends_with(suffix) || rate.sku_name.ends_with(suffix))
        })
        .map(|rate| {
            rate.effective_start_date
                .as_deref()
                .map(str::parse::<Timestamp>)
                .transpose()
                .map_err(|error| format!("Azure retail meter {} reported an invalid effective date: {error}", rate.meter_id))
                .map(|date| (date, rate))
        });
    let (current, mut unresolved): (Vec<_>, Vec<_>) = itertools::Itertools::partition_result(candidates);
    unresolved.extend(failure.map(|error| error.to_string()));
    let mut current = current.into_iter().filter(|(date, _)| date.is_none_or(|date| date <= at)).collect::<Vec<_>>();
    current.sort_by_key(|(date, _)| *date);
    let prices = current
        .into_iter()
        .map(|(date, rate)| {
            let effective = date.map_or_else(String::new, |date| format!(", effective {date}"));
            let product = format!("{} / {} / {} ({}, meter {}{effective})", rate.product_name, rate.sku_name, rate.meter_name, rate.sku_id, rate.meter_id);
            let key = (rate.sku_id, rate.meter_id, rate.currency_code.clone());
            (key, Price::public(product, rate.currency_code, rate.retail_price, Charge::Usage, Period::Hour))
        })
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect();
    Ok((prices, unresolved))
}

pub(super) async fn observe(machine: &VirtualMachine, manager: &ResourceManager, at: Timestamp) -> Result<Offering, VendorsError> {
    let region = machine.region.to_ascii_lowercase();
    let url = resource(&machine.subscription, &["providers", "Microsoft.Compute", "locations", &region, "usages"], COMPUTE_API)?;
    let usage = drain(manager.list(url, |page: &mut Page<Usage>| page.next_link.take()), |page| page.value);
    let catalog = async {
        let sku = sku(manager, &machine.subscription, &machine.region, &machine.size).await?;
        let matching_region = regions(&sku).any(|location| location.eq_ignore_ascii_case(&machine.region));
        let rates = match (matching_region, sku.name.as_deref().filter(|name| !name.is_empty())) {
            (true, Some(size)) => Some(prices(&region, size, at).await),
            _ => None,
        };
        Ok::<_, VendorsError>((sku, rates))
    };
    let (catalog, (usage, usage_failure)) = future::join(catalog, usage).await;
    let (sku, rates) = catalog?;
    let (hardware, cores, storage) = hardware(&sku, &region, machine.zone.as_deref());
    let usage_by_name = usage.iter().filter_map(|row| Some((row.name.as_ref()?.value.as_ref()?.to_ascii_lowercase(), row))).collect::<BTreeMap<_, _>>();
    let requirements = [(Some("virtualMachines"), Some(1)), (Some("cores"), cores), (sku.family.as_deref().filter(|family| !family.is_empty()), cores)];
    let scope = QuotaScope { account: machine.subscription.to_ascii_lowercase(), region: Some(region) };
    let required = requirements.into_iter().filter_map(|(key, requested)| {
        let Some(key) = key else { return Some(Err("Azure did not report the VM family".to_owned())) };
        let missing = || format!("Azure did not report usable {key} capacity");
        match usage_by_name.get(&key.to_ascii_lowercase()) {
            Some(metric) => Some(match (metric.current_value, metric.limit, requested) {
                (Some(used), Some(limit), Some(count)) => Ok(Quota { scope: scope.clone(), name: key.to_ascii_lowercase(), used, limit, required: u64::from(count) }),
                _ => Err(missing()),
            }),
            None => usage_failure.is_none().then(|| Err(missing())),
        }
    });
    let (quotas, missing): (Vec<_>, Vec<_>) = itertools::Itertools::partition_result(required);
    let (prices, pricing_unresolved) = match rates {
        Some(Ok((rates, mut unresolved))) => {
            unresolved.extend((rates.is_empty() && unresolved.is_empty()).then(|| "Azure did not report a standard Linux consumption rate for this SKU and region".to_owned()));
            (rates, unresolved)
        }
        Some(Err(error)) => (Vec::new(), vec![error.to_string()]),
        None => (Vec::new(), vec!["Pricing skipped because Azure did not confirm the SKU name and region".to_owned()]),
    };
    let unresolved = missing.into_iter().chain(usage_failure.map(|error| error.to_string())).collect();
    let name = sku.name.as_deref().filter(|name| !name.is_empty()).unwrap_or(&machine.size);
    Ok(Offering { hardware, quotas, unresolved, storage, places: places(&sku, machine), prices, pricing_unresolved, ..Offering::new(Provider::Azure, name.to_owned()) })
}
