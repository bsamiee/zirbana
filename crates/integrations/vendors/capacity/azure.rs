use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};

use azure_mgmt_compute::models::resource_sku_restrictions::Type;
use azure_mgmt_compute::models::{ListUsagesResult, ResourceSku, ResourceSkusResult};
use bytesize::{GIB, MIB};
use futures::{TryStreamExt, future, stream};
use jiff::Timestamp;
use oci_spec::image::Arch;
use reqwest::Url;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;
use serde::Deserialize;
use zirbana_document::azure::VirtualMachine;

use crate::azure::{ResourceManager, resource};
use crate::capacity::{Availability, Charge, Hardware, Location, Offering, Period, Place, Price, PriceScope, Quota, Storage};
use crate::{Provider, VendorsError, client, pages, sdk};

// --- [MODELS] --------------------------------------------------------------------------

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

fn regions(sku: &ResourceSku) -> impl Iterator<Item = &str> { sku.locations.iter().map(String::as_str).chain(sku.location_info.iter().filter_map(|info| info.location.as_deref())) }

fn places(sku: &ResourceSku, machine: &VirtualMachine) -> BTreeSet<Place> {
    let regional = |region: &String| region.eq_ignore_ascii_case(&machine.region);
    let local = sku.location_info.iter().filter(|info| info.location.as_ref().is_some_and(regional));
    let zones = local.clone().flat_map(|info| info.zones.iter().chain(info.zone_details.iter().flat_map(|details| &details.name))).collect::<BTreeSet<_>>();
    let restrictions = sku.restrictions.iter().filter_map(|rule| {
        let locations = rule.restriction_info.as_ref().map_or(&[][..], |info| info.locations.as_slice());
        let values = match rule.type_ {
            Some(Type::Location) => rule.values.as_slice(),
            _ => &[],
        };
        let applies = locations.iter().chain(values).any(regional);
        (applies || (locations.is_empty() && values.is_empty())).then_some((applies, rule))
    });
    let listed = regions(sku).any(|name| name.eq_ignore_ascii_case(&machine.region));
    let listed_elsewhere = regions(sku).any(|name| !name.is_empty());
    let region = match (listed, listed_elsewhere) {
        _ if restrictions.clone().any(|(applies, rule)| applies && rule.type_ == Some(Type::Location)) => Availability::Unavailable,
        (false, true) => Availability::Unavailable,
        (true, _) if !restrictions.clone().any(|(applies, rule)| rule.type_.is_none() || (!applies && rule.type_ == Some(Type::Location))) => Availability::Offered,
        _ => Availability::Unconfirmed,
    };
    let zone_rules = restrictions.filter(|(_, rule)| rule.type_ == Some(Type::Zone));
    let missing_zone = zone_rules.clone().any(|(applies, rule)| !applies || rule.restriction_info.as_ref().is_none_or(|info| info.zones.is_empty()));
    let excluded = zone_rules.filter(|(applies, _)| *applies).filter_map(|(_, rule)| rule.restriction_info.as_ref()).flat_map(|info| &info.zones).collect::<BTreeSet<_>>();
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
    let mut url = resource(subscription, &["providers", "Microsoft.Compute", "skus"], "2021-07-01")?;
    url.query_pairs_mut().append_pair("$filter", &format!("location eq '{}'", region.to_ascii_lowercase().replace('\'', "''")));
    let catalog = manager.list(url, |page: &mut ResourceSkusResult| page.next_link.take());
    let machines = catalog
        .map_ok(|page| stream::iter(page.value.into_iter().map(Ok::<_, VendorsError>)))
        .try_flatten()
        .try_filter(|sku| core::future::ready(sku.resource_type.as_deref() == Some("virtualMachines") && sku.name.as_ref().is_some_and(|name| name.eq_ignore_ascii_case(size))));
    let mut machines = pin!(machines);
    let mut unconfirmed = None;
    while let Some(sku) = machines.try_next().await? {
        let placement = {
            let mut locations = regions(&sku).filter(|name| !name.is_empty()).peekable();
            (locations.peek().is_some(), locations.any(|name| name.eq_ignore_ascii_case(region)))
        };
        match placement {
            (_, true) => return Ok(sku),
            (false, _) if unconfirmed.is_none() => unconfirmed = Some(sku),
            _ => {}
        }
    }
    unconfirmed.ok_or_else(|| VendorsError::MissingOffering { provider: Provider::Azure, sku: size.to_owned(), location: region.to_owned() })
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
    let architectures = limits
        .get("CpuArchitectureType")
        .into_iter()
        .map(|name| match name.to_ascii_lowercase().as_str() {
            "x64" => Arch::Amd64,
            canonical => Arch::from(canonical),
        })
        .collect();
    (Hardware { vcpus, memory_bytes, gpus, architectures, ..Hardware::default() }, cores, storage)
}

async fn prices(region: &str, size: &str) -> Result<(Vec<Price>, Vec<String>), VendorsError> {
    let mut url = Url::parse("https://prices.azure.com/api/retail/prices").map_err(sdk(Provider::Azure, "address retail pricing"))?;
    let filter = format!("serviceName eq 'Virtual Machines' and armRegionName eq '{}' and armSkuName eq '{}' and priceType eq 'Consumption'", region.replace('\'', "''"), size.replace('\'', "''"));
    url.query_pairs_mut().append_pair("api-version", "2023-01-01-preview").append_pair("meterRegion", "'primary'").append_pair("$filter", &filter);
    let client = client()?;
    let rates = pages(Provider::Azure, &client, None, url, |page: &mut Rates| page.next_page_link.take().filter(|link| !link.is_empty()));
    let mut rates = pin!(rates);
    let mut rows = Vec::new();
    let failure = loop {
        match rates.try_next().await {
            Ok(Some(page)) => rows.extend(page.items),
            Ok(None) => break None,
            Err(error) => break Some(error),
        }
    };
    let now = Timestamp::now();
    let candidates = rows
        .into_iter()
        .filter(|rate| {
            rate.arm_region_name.eq_ignore_ascii_case(region)
                && rate.arm_sku_name.eq_ignore_ascii_case(size)
                && rate.price_type == "Consumption"
                && rate.is_primary_meter_region != Some(false)
                && rate.unit_of_measure == "1 Hour"
                && rate.tier_minimum_units.is_zero()
                && rate.product_name.starts_with("Virtual Machines ")
                && !rate.product_name.ends_with(" Windows")
                && !rate.meter_name.ends_with(" Spot")
                && !rate.meter_name.ends_with(" Low Priority")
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
    let mut current = current.into_iter().filter(|(date, _)| date.is_none_or(|date| date <= now)).collect::<Vec<_>>();
    current.sort_by_key(|(date, _)| *date);
    let prices = current
        .into_iter()
        .map(|(date, rate)| {
            let effective = date.map_or_else(String::new, |date| format!(", effective {date}"));
            let product = format!("{} / {} / {} ({}, meter {}{effective})", rate.product_name, rate.sku_name, rate.meter_name, rate.sku_id, rate.meter_id);
            let key = (rate.sku_id, rate.meter_id, rate.currency_code.clone());
            (key, Price { product, scope: PriceScope::Public, currency: rate.currency_code, amount: rate.retail_price, charge: Charge::Usage, period: Period::Hour, count: 1, first_amount: None })
        })
        .collect::<BTreeMap<_, _>>()
        .into_values()
        .collect();
    Ok((prices, unresolved))
}

pub(super) async fn observe(machine: &VirtualMachine, manager: &ResourceManager) -> Result<Offering, VendorsError> {
    let region = machine.region.to_ascii_lowercase();
    let url = resource(&machine.subscription, &["providers", "Microsoft.Compute", "locations", &region, "usages"], "2026-04-01")?;
    let usage = async {
        let usage = manager.list(url, |page: &mut ListUsagesResult| page.next_link.take());
        let mut usage = pin!(usage);
        let mut rows = Vec::new();
        loop {
            match usage.try_next().await {
                Ok(Some(page)) => rows.extend(page.value),
                Ok(None) => break (rows, None),
                Err(error) => break (rows, Some(error)),
            }
        }
    };
    let catalog = async {
        let sku = sku(manager, &machine.subscription, &machine.region, &machine.size).await?;
        let matching_region = regions(&sku).find(|location| location.eq_ignore_ascii_case(&machine.region));
        let rates = match (matching_region, sku.name.as_deref()) {
            (Some(location), Some(size)) => prices(location, size).await,
            _ => Ok((Vec::new(), Vec::new())),
        };
        Ok::<_, VendorsError>((sku, rates))
    };
    let (catalog, (usage, usage_failure)) = future::join(catalog, usage).await;
    let (sku, prices) = catalog?;
    let (Hardware { vcpus, memory_bytes, gpus, architectures, .. }, cores, storage) = hardware(&sku, &region, machine.zone.as_deref());
    let usage_by_name = usage.iter().filter_map(|row| Some((row.name.value.as_ref()?.to_ascii_lowercase(), row))).collect::<BTreeMap<_, _>>();
    let requirements = [(Some("virtualMachines"), Some(1)), (Some("cores"), cores), (sku.family.as_deref(), cores)];
    let scope = format!("azure/{}/{region}", machine.subscription.to_ascii_lowercase());
    let required = requirements.into_iter().map(|(key, requested)| {
        let key = key.ok_or_else(|| "Azure did not report the VM family".to_owned())?;
        let missing = || format!("Azure did not report usable {key} capacity");
        let metric = usage_by_name.get(&key.to_ascii_lowercase()).ok_or_else(missing)?;
        Ok(Quota {
            scope: scope.clone(),
            name: key.to_ascii_lowercase(),
            used: metric.current_value.try_into().map_err(|_| missing())?,
            limit: metric.limit.try_into().map_err(|_| missing())?,
            required: u64::from(requested.ok_or_else(missing)?),
        })
    });
    let (quotas, unresolved): (Vec<_>, Vec<_>) = itertools::Itertools::partition_result(required);
    let (prices, mut pricing_unresolved) = prices.unwrap_or_else(|error| (Vec::new(), vec![error.to_string()]));
    pricing_unresolved.extend((prices.is_empty() && pricing_unresolved.is_empty()).then(|| "Azure did not report a standard Linux consumption rate for this SKU and region".to_owned()));
    let unresolved = unresolved.into_iter().chain(usage_failure.map(|error| error.to_string())).collect();
    let name = sku.name.as_deref().unwrap_or(&machine.size);
    let catalog_free_tier_eligible = Some(matches!(name.to_ascii_lowercase().as_str(), "standard_b1s" | "standard_b2ats_v2" | "standard_b2pts_v2"));
    Ok(Offering {
        provider: Provider::Azure,
        sku: name.to_owned(),
        vcpus,
        sustained_vcpus: None,
        catalog_free_tier_eligible,
        memory_bytes,
        gpus,
        architectures,
        quotas,
        unresolved,
        storage,
        places: places(&sku, machine),
        prices,
        pricing_unresolved,
    })
}
