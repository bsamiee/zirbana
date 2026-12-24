use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::{GB, GIB, MIB};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryStreamExt, future, stream};
use jiff::Timestamp;
use rust_decimal::Decimal;
use serde::Deserialize;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::digitalocean::{Sku, skus};
use zirbana_costs::prices::{Charge, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::digitalocean::{Gpus, PROVIDER};
use crate::quotas::Quota;
use crate::{machines, quotas};

// --- [TYPES] ---------------------------------------------------------------------------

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
struct Disk {
    #[serde(rename = "type")]
    kind: Option<String>,
    size: Option<DiskSize>,
}

impl Disk {
    fn bytes(&self) -> Option<u64> {
        let capacity = self.size.as_ref()?;
        let unit = match capacity.unit.as_deref()? {
            unit if unit.eq_ignore_ascii_case("gib") => GIB,
            unit if unit.eq_ignore_ascii_case("gb") => GB,
            _ => return None,
        };
        capacity.amount?.checked_mul(unit)
    }
}

#[derive(Deserialize)]
struct DiskSize {
    unit: Option<String>,
    amount: Option<u64>,
}

struct Listing {
    sizes: Vec<Size>,
    regions: Result<BTreeMap<String, Region>, ProviderError>,
    is_locked: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Team {
    fn offers(&self, _: Timestamp) -> BoxStream<'_, Result<Offer, ProviderError>> {
        let listed = async move {
            let groups = ["droplets", "gpu-droplet-standard", "droplet-v5"].map(|group| skus(&self.client, group, &[]));
            let (listing, groups) = future::join(listing(self), future::join_all(groups)).await;
            let listing = listing?;
            let (rows, failures): (Vec<_>, Vec<_>) = groups.into_iter().unzip();
            let (rows, failures) = (rows.concat(), failures.into_iter().flatten().map(|error| error.to_string()).collect::<Vec<_>>());
            let offers = listing.sizes.iter().map(|size| Ok(described(self, &listing, size, (rows.iter().filter(|sku| is_priced_by(size, sku)).cloned().collect(), failures.clone()))));
            Ok::<_, ProviderError>(stream::iter(offers.collect::<Vec<_>>()))
        };
        listed.into_stream().try_flatten().boxed()
    }

    async fn offer(&self, size: &machines::Size, _: Timestamp) -> Result<Offer, ProviderError> {
        let name = size.name(PROVIDER)?;
        let listing = listing(self).await?;
        let droplet = listing.sizes.iter().find(|listed| listed.slug == name).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the Droplet size catalog does not list it")))?;
        let (group, filters) = match v5_class(&droplet.slug) {
            Some(class) => ("droplet-v5", vec![("cpu_type", class.to_owned()), ("vcpu", droplet.vcpus.to_string()), ("memory_gb", gibibytes(droplet)), ("disk_gb", droplet.disk.to_string())]),
            None => (if droplet.gpu_info.is_some() { "gpu-droplet-standard" } else { "droplets" }, vec![("size_slug", droplet.slug.clone())]),
        };
        let filters = filters.iter().map(|(attribute, value)| (*attribute, value.as_str())).collect::<Vec<_>>();
        let (rows, failure) = skus(&self.client, group, &filters).await;
        Ok(described(self, &listing, droplet, (rows, failure.map(|error| error.to_string()).into_iter().collect())))
    }

    async fn quotas(&self, size: &machines::Size, _: Timestamp) -> Result<(Vec<Quota>, Vec<String>), ProviderError> {
        let kind = if size.name(PROVIDER)?.starts_with("gpu-") { ("gpus", "droplet_gpu_count") } else { ("droplets", "droplet_count") };
        let account = self.account().await;
        let (quota, warnings) = quotas::digitalocean::read(&self.client, account.as_ref().ok().and_then(Option::as_deref), kind.0, kind.1).await;
        Ok((quota.into_iter().collect(), warnings.into_iter().chain(account.err().map(|error| error.to_string())).collect()))
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let group = match kind {
            None => "volume-volumes",
            Some("snapshot") => "volume-volume-snapshots",
            Some(kind) => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("DigitalOcean sells one kind of volume"))),
        };
        let (rows, failure) = skus(&self.client, group, &[]).await;
        failure.map_or_else(|| Ok(rows.into_iter().flat_map(|sku| sku.prices).collect()), Err)
    }
}

async fn listing(team: &Team) -> Result<Listing, ProviderError> {
    let (sizes, regions, account) = future::join3(team.client.list::<Size>(["sizes"], []), team.client.list::<Region>(["regions"], []), team.client.account()).await;
    let regions = regions.map(|regions| regions.into_iter().map(|region| (region.slug.clone(), region)).collect());
    Ok(Listing { sizes: sizes?, regions, is_locked: account.is_ok_and(|account| account.status == "locked") })
}

fn v5_class(slug: &str) -> Option<&'static str> {
    match slug.split_once('-')?.0 {
        "s5" => Some("Shared"),
        "g5" => Some("Dedicated"),
        _ => None,
    }
}

fn gibibytes(size: &Size) -> String { (Decimal::from(size.memory) / Decimal::from(GIB / MIB)).normalize().to_string() }

fn is_priced_by(size: &Size, sku: &Sku) -> bool {
    let is = |name: &str, value: &str| sku.attributes.get(name).is_some_and(|held| held == value);
    match v5_class(&size.slug) {
        Some(class) =>
            is("cpu_type", class) && is("vcpu", &size.vcpus.to_string()) && is("memory_gb", &gibibytes(size)) && is("disk_gb", &size.disk.to_string()) && !sku.attributes.contains_key("size_slug"),
        None => is("size_slug", &size.slug),
    }
}

fn described(team: &Team, listing: &Listing, size: &Size, (rows, price_warnings): (Vec<Sku>, Vec<String>)) -> Offer {
    let listed = |amount: Option<Decimal>, charge, period| amount.filter(|amount| *amount > Decimal::ZERO).map(|amount| Price::public(size.slug.clone(), "USD".to_owned(), amount, charge, period));
    let quoted = rows.into_iter().flat_map(|sku| sku.prices).collect::<Vec<_>>();
    let prices = match quoted.as_slice() {
        [] => [listed(size.price_hourly, Charge::Usage, Period::Hour), listed(size.price_monthly, Charge::Cap, Period::Month)].into_iter().flatten().collect(),
        _ => quoted,
    };
    let unpriced = (prices.is_empty() && price_warnings.is_empty()).then(|| "The public DigitalOcean catalog did not report a price for this Droplet size".to_owned());
    let regions = listing.regions.as_ref().ok();
    let everywhere = || size.regions.iter().chain(regions.into_iter().flatten().filter(|(_, region)| region.sizes.contains(&size.slug)).map(|(slug, _)| slug)).cloned().collect();
    let locate = |id: String| {
        let is_listed = size.regions.contains(&id);
        let availability = match regions.map(|regions| regions.get(&id)) {
            _ if listing.is_locked || !size.available => Availability::Unavailable,
            Some(Some(region)) if !region.available => Availability::Unavailable,
            Some(Some(region)) if is_listed && region.sizes.contains(&size.slug) => Availability::Offered,
            Some(None) if !is_listed => Availability::Unavailable,
            Some(Some(region)) if !is_listed && !region.sizes.contains(&size.slug) => Availability::Unavailable,
            _ => Availability::Unknown,
        };
        Location { kind: LocationKind::Region, id, availability }
    };
    let boot = size.disk_info.iter().find(|disk| matches!(disk.kind.as_deref(), Some("boot" | "local"))).map_or_else(|| size.disk.checked_mul(GIB), Disk::bytes);
    Offer {
        hardware: Hardware {
            vcpus: (size.vcpus > 0).then_some(size.vcpus),
            memory_bytes: size.memory.checked_mul(MIB).filter(|&bytes| bytes > 0),
            gpus: size.gpu_info.as_ref().map_or(Some(0), |gpu| gpu.count),
            architectures: size.architecture.as_deref().filter(|arch| !arch.is_empty()).map(architecture).into_iter().collect(),
            ..Hardware::default()
        },
        storage: boot.filter(|&bytes| bytes > 0).map(Storage::Included),
        locations: team.location().region.clone().map_or_else(everywhere, |region| BTreeSet::from([region])).into_iter().map(locate).collect(),
        prices,
        warnings: listing.regions.as_ref().err().map(ToString::to_string).into_iter().collect(),
        price_warnings: price_warnings.into_iter().chain(unpriced).collect(),
        ..Offer::new(PROVIDER, size.slug.clone())
    }
}
