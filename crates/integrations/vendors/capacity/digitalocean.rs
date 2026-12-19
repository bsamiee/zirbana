use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bytesize::{GB, GIB, MIB};
use futures::{TryStreamExt, future};
use oci_spec::image::Arch;
use rsdo::ClientInfo;
use rsdo::types::{AccountGetResponseAccountStatus, DropletsListType, SizesListResponseSizesItem, SizesListResponseSizesItemDiskInfoItemType};
use rust_decimal::Decimal;
use rust_decimal::prelude::FromPrimitive;
use serde::Deserialize;
use zirbana_document::digitalocean::Server;

use crate::capacity::{Availability, Charge, Location, Offering, Period, Place, Price, PriceScope, Quota, Storage};
use crate::digitalocean::{account, catalog};
use crate::{Provider, VendorsError, client, pages, requested, sdk};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Limits {
    #[serde(rename = "resource_limits")]
    resources: Vec<Limit>,
    links: Option<Links>,
}

#[derive(Deserialize)]
struct Limit {
    resource: String,
    #[serde(rename = "limit")]
    maximum: u64,
}

#[derive(Deserialize)]
struct Links {
    pages: Option<Next>,
}

#[derive(Deserialize)]
struct Next {
    next: Option<String>,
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

async fn prices(size: &SizesListResponseSizesItem, v5: Option<&str>) -> Result<(Vec<Price>, Vec<String>), VendorsError> {
    let client = client()?;
    let (url, filters) = match v5 {
        Some(cpu) => (
            "https://api.digitalocean.com/v2/catalog/product-groups/droplet-v5/skus",
            vec![format!("cpu_type={cpu}"), format!("vcpu={}", size.vcpus), format!("memory_gb={}", Decimal::from(size.memory) / Decimal::from(GIB / MIB)), format!("disk_gb={}", size.disk)],
        ),
        None => ("https://api.digitalocean.com/v2/catalog/skus", vec![format!("size_slug={}", size.slug)]),
    };
    let filters = filters.iter().map(|filter| ("filter", filter.as_str())).collect::<Vec<_>>();
    let mut token: Option<String> = None;
    let mut seen = BTreeSet::new();
    let mut prices = Vec::new();
    let mut unresolved = Vec::new();
    loop {
        let cursor = token.as_deref().map(|token| ("page_token", token));
        let query = filters.iter().copied().chain(cursor).collect::<Vec<_>>();
        let call = client.get(url).query(&query);
        let catalog = match requested::<CatalogPage>(Provider::Digitalocean, call).await {
            Ok(result) => result,
            Err(error) => {
                unresolved.push(error.to_string());
                break;
            }
        };
        for sku in catalog
            .skus
            .into_iter()
            .filter(|sku| matches!(sku.group.id.as_str(), "droplet-shared" | "droplet-dedicated" | "droplet-v5") || (sku.group.id.starts_with("gpu-droplet-") && sku.group.id != "gpu-droplet-spot"))
        {
            let capped = matches!(sku.group.id.as_str(), "droplet-shared" | "droplet-dedicated");
            for price in sku.prices {
                let quote =
                    |amount, charge, period| Price { product: sku.sku.clone(), scope: PriceScope::Public, currency: price.currency.clone(), amount, charge, period, count: 1, first_amount: None };
                match price.unit.as_str() {
                    "ITEM_PER_SECOND" => prices.push(quote(price.rate, Charge::Usage, Period::Second)),
                    "ITEM_PER_HOUR" => prices.push(quote(price.rate, Charge::Usage, Period::Hour)),
                    unit => unresolved.push(format!("DigitalOcean did not report a time-based rate for {} ({unit})", sku.sku)),
                }
                prices.extend(price.monthly_cap.filter(|_| capped).map(|amount| quote(amount, Charge::Cap, Period::Month)));
            }
        }
        match catalog.next_page_token {
            Some(next) if !next.is_empty() && seen.insert(next.clone()) => token = Some(next),
            Some(_) => {
                unresolved.push("DigitalOcean returned an empty or repeated price catalog cursor".to_owned());
                break;
            }
            None => break,
        }
    }
    Ok((prices, unresolved))
}

pub(super) async fn observe(server: &Server, token: &str) -> Result<Offering, VendorsError> {
    let provider = Provider::Digitalocean;
    let client = account(token)?;
    let sizes = catalog(async |page, limit| {
        let result = client.sizes_list(Some(page), Some(limit)).await.map_err(sdk(provider, "list Droplet sizes"))?.into_inner();
        let next = result.links.and_then(|links| links.pages?.subtype_0?.next);
        Ok((result.sizes, next))
    });
    let regions = catalog(async |page, limit| {
        let result = client.regions_list(Some(page), Some(limit)).await.map_err(sdk(provider, "list Droplet regions"))?.into_inner();
        let next = result.links.and_then(|links| links.pages?.subtype_0?.next);
        Ok((result.regions, next))
    });
    let (sizes, regions, identity) = future::join3(sizes, regions, client.account_get()).await;
    let size = sizes?.into_iter().find(|size| size.slug == server.size).ok_or_else(|| VendorsError::MissingOffering {
        provider,
        sku: server.size.clone(),
        location: "the Droplet size catalog".to_owned(),
    })?;
    let (kind, resource) = match &size.gpu_info {
        None => (DropletsListType::Droplets, "droplet_count"),
        Some(_) => (DropletsListType::Gpus, "droplet_gpu_count"),
    };
    let v5 = match size.slug.split_once('-').map(|(class, _)| class) {
        Some("s5") => Some("Shared"),
        Some("g5") => Some("Dedicated"),
        _ => None,
    };
    let limits = async {
        let mut url = reqwest::Url::parse(client.baseurl()).and_then(|base| base.join("v2/account/resource_limits")).map_err(sdk(provider, "address team resource limits"))?;
        url.query_pairs_mut().append_pair("resources", resource);
        let http = crate::client()?;
        pages(provider, &http, Some(token), url, |page: &mut Limits| page.links.take()?.pages?.next).try_collect::<Vec<_>>().await
    };
    let droplets = client.droplets_list(None, None, Some(NonZero::<u64>::MIN), None, Some(kind));
    let (limits, droplets, prices) = future::join3(limits, droplets, prices(&size, v5)).await;
    let team = identity.map(|result| result.into_inner().account).map_err(sdk(provider, "read team identity"));
    let droplets = droplets.map_err(sdk(provider, "read the Droplet count"));
    let errors = [regions.as_ref().err(), team.as_ref().err(), limits.as_ref().err(), droplets.as_ref().err()];
    let errors = errors.into_iter().flatten().map(ToString::to_string);
    let account = team.as_ref().ok().and_then(Option::as_ref);
    let locked = account.is_some_and(|owner| matches!(owner.status, AccountGetResponseAccountStatus::Locked));
    let scope = account.and_then(|owner| owner.team.as_ref()?.uuid.as_deref()).filter(|id| !id.is_empty()).map(|id| format!("digitalocean/team/{id}"));
    let limit = limits.as_ref().ok().into_iter().flatten().flat_map(|page| &page.resources).find(|row| row.resource == resource).map(|row| row.maximum);
    let used = droplets.as_ref().ok().and_then(|list| list.meta.total.try_into().ok());
    let quota = scope.as_ref().zip(limit).zip(used).map(|((scope, limit), used)| Quota { scope: scope.clone(), name: resource.to_owned(), used, limit, required: 1 });
    let partial_quota = match (limit, used) {
        (Some(limit), None) => Some(format!("The {resource} limit is {limit}, usage unreported")),
        (None, Some(used)) => Some(format!("The {resource} usage is {used}, limit unreported")),
        (None, None) => Some(format!("Neither limit nor usage was reported for {resource}")),
        _ => None,
    };
    let unknown_scope = scope.is_none().then(|| format!("DigitalOcean did not identify the account that owns {resource}"));
    let (mut prices, mut pricing_unresolved) = prices.unwrap_or_else(|error| (Vec::new(), vec![error.to_string()]));
    if prices.is_empty() && v5.is_none() {
        let bundled = size.gpu_info.is_none();
        prices.extend([(size.price_hourly, Charge::Usage, Period::Hour), (size.price_monthly, Charge::Cap, Period::Month)].into_iter().filter_map(|(amount, charge, period)| {
            let amount = Decimal::from_f32(amount)?;
            (amount > Decimal::ZERO && (bundled || charge == Charge::Usage)).then(|| Price {
                product: size.slug.clone(),
                scope: PriceScope::Public,
                currency: "USD".to_owned(),
                amount,
                charge,
                period,
                count: 1,
                first_amount: None,
            })
        }));
    }
    pricing_unresolved.extend((prices.is_empty() && pricing_unresolved.is_empty()).then(|| "The public DigitalOcean catalog did not report a price for this Droplet size".to_owned()));
    let unresolved = errors.chain(partial_quota).chain(unknown_scope).collect();
    let quotas = quota.into_iter().collect();
    let regions = regions.as_ref().ok().map(|rows| rows.iter().map(|region| (&region.slug, (region.available, region.sizes.contains(&size.slug)))).collect::<BTreeMap<_, _>>());
    let available = size.regions.iter().collect::<BTreeSet<_>>();
    let selected = server.region.as_ref().map_or_else(
        || available.iter().copied().chain(regions.iter().flat_map(|regions| regions.iter().filter(|(_, (_, listed))| *listed).map(|(region, _)| *region))).collect(),
        |region| BTreeSet::from([region]),
    );
    let places = selected
        .into_iter()
        .map(|id| {
            let listed = available.contains(id);
            let status = match regions.as_ref().map(|regions| regions.get(id)) {
                _ if locked || !size.available => Availability::Unavailable,
                Some(Some((false, _))) => Availability::Unavailable,
                Some(Some((true, true))) if listed => Availability::Offered,
                Some(None | Some((true, false))) if !listed => Availability::Unavailable,
                _ => Availability::Unconfirmed,
            };
            Place { location: Location::Region, id: id.clone(), availability: status }
        })
        .collect();
    let gpus = size.gpu_info.map_or(Some(0), |gpu| gpu.count.and_then(|count| count.try_into().ok()));
    let memory_bytes = u64::try_from(size.memory).ok().and_then(|mib| mib.checked_mul(MIB));
    let storage = size
        .disk_info
        .iter()
        .find(|disk| matches!(disk.type_, Some(SizesListResponseSizesItemDiskInfoItemType::Boot | SizesListResponseSizesItemDiskInfoItemType::Local)))
        .map_or_else(
            || u64::try_from(size.disk).ok()?.checked_mul(GIB),
            |disk| {
                let capacity = disk.size.as_ref()?;
                let unit = match capacity.unit.as_deref()? {
                    unit if unit.eq_ignore_ascii_case("gib") => GIB,
                    unit if unit.eq_ignore_ascii_case("gb") => GB,
                    _ => return None,
                };
                u64::try_from(capacity.amount?).ok()?.checked_mul(unit)
            },
        )
        .map(Storage::Included);
    let architectures = v5.map(|_| Arch::Amd64).into_iter().collect();
    Ok(Offering {
        provider,
        sku: size.slug,
        vcpus: size.vcpus.try_into().ok(),
        sustained_vcpus: None,
        catalog_free_tier_eligible: None,
        memory_bytes,
        gpus,
        architectures,
        quotas,
        unresolved,
        storage,
        places,
        prices,
        pricing_unresolved,
    })
}
