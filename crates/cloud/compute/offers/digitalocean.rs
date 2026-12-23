use std::collections::{BTreeMap, BTreeSet};

use bytesize::{GB, GIB, MIB};
use futures::future;
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::{Account, endpoint};
use zirbana_accounts::{Provider, ProviderError, http};

use super::{Availability, Charge, Location, LocationKind, Offer, Period, Price, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::digitalocean::Machines;
use crate::quotas;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Sizes {
    sizes: Vec<Size>,
}

#[derive(Deserialize)]
struct Regions {
    regions: Vec<Region>,
}

#[derive(Deserialize)]
struct Region {
    slug: String,
    available: bool,
    #[serde(default)]
    sizes: Vec<String>,
}

#[derive(Deserialize)]
struct Size {
    slug: String,
    available: bool,
    regions: Vec<String>,
    vcpus: u32,
    memory: u64,
    disk: u64,
    architecture: Option<String>,
    gpu_info: Option<Gpus>,
    #[serde(default)]
    disk_info: Vec<Disk>,
    price_hourly: Option<Decimal>,
    price_monthly: Option<Decimal>,
}

#[derive(Deserialize)]
struct Gpus {
    count: Option<u32>,
}

#[derive(Deserialize)]
struct Disk {
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<DiskSize>,
}

#[derive(Deserialize)]
struct DiskSize {
    unit: Option<String>,
    amount: Option<u64>,
}

#[derive(Deserialize)]
struct CatalogPage {
    skus: Vec<CatalogSku>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
struct CatalogSku {
    sku: String,
    group: CatalogGroup,
    prices: Vec<CatalogPrice>,
}

#[derive(Deserialize)]
struct CatalogGroup {
    id: String,
}

#[derive(Deserialize)]
struct CatalogPrice {
    currency: String,
    rate: Decimal,
    unit: String,
    monthly_cap: Option<Decimal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn read(machines: &Machines, _at: Timestamp) -> Result<Offer, ProviderError> {
    let client = &machines.client;
    let provider = Provider::Digitalocean;
    let sizes = client.list(["sizes"], [], |page: Sizes| page.sizes);
    let regions = client.list(["regions"], [], |page: Regions| page.regions);
    let (sizes, regions, identity) = future::join3(sizes, regions, client.account()).await;
    let size = sizes?.into_iter().find(|size| size.slug == machines.size).ok_or_else(|| ProviderError::configuration(provider, &machines.size, "the Droplet size catalog does not list it"))?;
    let (kind, resource) = match &size.gpu_info {
        None => ("droplets", "droplet_count"),
        Some(_) => ("gpus", "droplet_gpu_count"),
    };
    let v5 = match size.slug.split_once('-').map(|(class, _)| class) {
        Some("s5") => Some("Shared"),
        Some("g5") => Some("Dedicated"),
        _ => None,
    };
    let ((quota, quota_warnings), prices) = future::join(quotas::digitalocean::read(client, identity.as_ref().ok().and_then(Account::team), kind, resource), prices(&size, v5)).await;
    let locked = identity.as_ref().is_ok_and(|owner| owner.status == "locked");
    let (mut prices, mut price_warnings) = prices.unwrap_or_else(|error| (Vec::new(), vec![error.to_string()]));
    if prices.is_empty() && v5.is_none() {
        let bundled = size.gpu_info.is_none();
        prices.extend([(size.price_hourly, Charge::Usage, Period::Hour), (size.price_monthly, Charge::Cap, Period::Month)].into_iter().filter_map(|(amount, charge, period)| {
            let amount = amount?;
            (amount > Decimal::ZERO && (bundled || charge == Charge::Usage)).then(|| Price::public(size.slug.clone(), "USD".to_owned(), amount, charge, period))
        }));
    }
    price_warnings.extend((prices.is_empty() && price_warnings.is_empty()).then(|| "The public DigitalOcean catalog did not report a price for this Droplet size".to_owned()));
    let warnings = regions.as_ref().err().into_iter().chain(identity.as_ref().err()).map(ToString::to_string).chain(quota_warnings).collect();
    let regions = regions.as_ref().ok().map(|rows| rows.iter().map(|region| (&region.slug, (region.available, region.sizes.contains(&size.slug)))).collect::<BTreeMap<_, _>>());
    let available = size.regions.iter().collect::<BTreeSet<_>>();
    let selected = machines.region.as_ref().map_or_else(
        || available.iter().copied().chain(regions.iter().flat_map(|regions| regions.iter().filter(|(_, (_, listed))| *listed).map(|(region, _)| *region))).collect(),
        |region| BTreeSet::from([region]),
    );
    let locations = selected
        .into_iter()
        .map(|id| {
            let listed = available.contains(id);
            let status = match regions.as_ref().map(|regions| regions.get(id)) {
                _ if locked || !size.available => Availability::Unavailable,
                Some(Some((false, _))) => Availability::Unavailable,
                Some(Some((true, true))) if listed => Availability::Offered,
                Some(None | Some((true, false))) if !listed => Availability::Unavailable,
                _ => Availability::Unknown,
            };
            Location { kind: LocationKind::Region, id: id.clone(), availability: status }
        })
        .collect();
    let gpus = size.gpu_info.map_or(Some(0), |gpu| gpu.count);
    let memory_bytes = size.memory.checked_mul(MIB).filter(|&bytes| bytes > 0);
    let storage = size
        .disk_info
        .iter()
        .find(|disk| matches!(disk.kind.as_deref(), Some("boot" | "local")))
        .map_or_else(
            || size.disk.checked_mul(GIB),
            |disk| {
                let capacity = disk.size.as_ref()?;
                let unit = match capacity.unit.as_deref()? {
                    unit if unit.eq_ignore_ascii_case("gib") => GIB,
                    unit if unit.eq_ignore_ascii_case("gb") => GB,
                    _ => return None,
                };
                capacity.amount?.checked_mul(unit)
            },
        )
        .filter(|&bytes| bytes > 0)
        .map(Storage::Included);
    let architectures = size.architecture.as_deref().filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect();
    Ok(Offer {
        hardware: Hardware { vcpus: (size.vcpus > 0).then_some(size.vcpus), memory_bytes, gpus, architectures, ..Hardware::default() },
        quotas: quota.into_iter().collect(),
        storage,
        locations,
        prices,
        warnings,
        price_warnings,
        ..Offer::new(provider, size.slug)
    })
}

async fn prices(size: &Size, v5: Option<&str>) -> Result<(Vec<Price>, Vec<String>), ProviderError> {
    let client = http::client()?;
    let (url, filters) = match v5 {
        Some(cpu) => (
            endpoint(["catalog", "product-groups", "droplet-v5", "skus"])?,
            vec![format!("cpu_type={cpu}"), format!("vcpu={}", size.vcpus), format!("memory_gb={}", Decimal::from(size.memory) / Decimal::from(GIB / MIB)), format!("disk_gb={}", size.disk)],
        ),
        None => (endpoint(["catalog", "skus"])?, vec![format!("size_slug={}", size.slug)]),
    };
    let filters = filters.iter().map(|filter| ("filter", filter.as_str())).collect::<Vec<_>>();
    let provider = Provider::Digitalocean;
    Ok(http::collect_pages(provider, None, async |token: Option<String>| {
        let cursor = token.as_deref().map(|token| ("page_token", token));
        let query = filters.iter().copied().chain(cursor).collect::<Vec<_>>();
        let page = http::read::<CatalogPage>(provider, client.get(url.clone()).query(&query)).await?;
        let quotes = page
            .skus
            .into_iter()
            .filter(|sku| matches!(sku.group.id.as_str(), "droplet-shared" | "droplet-dedicated" | "droplet-v5") || (sku.group.id.starts_with("gpu-droplet-") && sku.group.id != "gpu-droplet-spot"))
            .flat_map(|sku| {
                let capped = matches!(sku.group.id.as_str(), "droplet-shared" | "droplet-dedicated");
                sku.prices.into_iter().flat_map(move |price| {
                    let quote = |amount, charge, period| Price::public(sku.sku.clone(), price.currency.clone(), amount, charge, period);
                    let rate = match price.unit.as_str() {
                        "ITEM_PER_SECOND" => Ok(quote(price.rate, Charge::Usage, Period::Second)),
                        "ITEM_PER_HOUR" => Ok(quote(price.rate, Charge::Usage, Period::Hour)),
                        unit => Err(format!("DigitalOcean did not report a time-based rate for {} ({unit})", sku.sku)),
                    };
                    let cap = price.monthly_cap.filter(|amount| capped && *amount > Decimal::ZERO).map(|amount| Ok(quote(amount, Charge::Cap, Period::Month)));
                    core::iter::once(rate).chain(cap)
                })
            })
            .collect();
        Ok((quotes, Ok(page.next_page_token.filter(|next| !next.is_empty()).map(Some))))
    })
    .await)
}
