use core::{iter, num::NonZero};
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::{join, join3};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use zirbana_accounts::azure::{PROVIDER, Resource, Subscription};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{Observation, ProviderError, Scope};
use zirbana_costs::prices::{Price, PriceList, Product, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Offers, Order, holder};
use crate::filesystems::azure::{FILE_SHARES, FileShare, MEDIA};
use crate::filesystems::{Files, Redundancy, Request, SharedFilesystem};
use crate::throughput::Throughput;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Deserialize)]
struct Offered {
    limits: BTreeMap<String, u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    live_shares: LiveShares,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveShares {
    file_share_count: u64,
}

// --- [METERS]

struct Meters {
    products: Arc<[Product]>,
    sku: String,
}

impl Meters {
    async fn read(subscription: &Subscription, redundancy: Option<Redundancy>, at: Timestamp) -> Result<Self, ProviderError> {
        let redundancy = match redundancy.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the redundancy of a share"))? {
            Redundancy::Regional => "ZRS",
            Redundancy::Zonal => "LRS",
        };
        let query = Query { service: "Storage", region: Some(subscription.region()?), terms: &[("productName", "Azure Files Provisioned v2")] };
        Ok(Self { products: subscription.client.products(query, at).await?, sku: format!("{MEDIA} {redundancy}") })
    }

    fn sold(&self, meter: &str) -> impl Iterator<Item = &Product> { self.products.iter().filter(move |product| product.has("meterName", meter)) }

    fn estimate(&self, meter: &str, quantity: Quantity) -> Partial<Price> {
        let meter = format!("{} {meter}", self.sku);
        Partial::of(&meter, self.sold(&meter), quantity)
    }

    fn above_free(&self, meter: &str, least: u64, units: Option<NonZero<u32>>) -> Option<Partial<Price>> {
        let Some(units) = units else { return Some(Gap::Omitted(format!("Azure names no amount for {} {meter}, which it charges for", self.sku)).into()) };
        let free = self.sold(&format!("{} {meter} Free", self.sku)).next().map_or(0, |_| least);
        NonZero::new(NonZero::<u64>::from(units).get().saturating_sub(free)).map(|charged| self.estimate(meter, Quantity::Pieces(charged.get().into())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Subscription {
    async fn quote<'order>(&'order self, order: Order<'order>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        Ok(match order {
            Order::Filesystem { request, current } => {
                let ordered = request.filesystem(current.map(|filesystem| &filesystem.observed));
                Quote::new(share(self, ordered, at), share_limits(self, request, current, at))
            }
            Order::MountTarget { filesystem, .. } => Quote::new(private_endpoint(self, at), async move {
                let Some(filesystem) = filesystem else { return Ok(None) };
                let used = filesystem.observed.mount_targets as u64;
                limits(self, at).await?.count("maxFileSharePrivateEndpointConnections", Some(&holder(filesystem)), Some(used), Some(1)).map(Some)
            }),
            Order::Snapshot(filesystem) => {
                let overflow = async move { Ok::<_, ProviderError>(Meters::read(self, filesystem.observed.redundancy, at).await?.estimate("Overflow Snapshot Usage", Quantity::Metered)) };
                Quote::new(overflow, async move {
                    let (limits, snapshots) = join(limits(self, at), self.snapshots(filesystem)).await;
                    limits?.count("maxFileShareSnapshots", Some(&holder(filesystem)), Some(snapshots?.len() as u64), Some(1))
                })
            }
        })
    }
}

// --- [PRICES]

async fn share(subscription: &Subscription, SharedFilesystem { redundancy, capacity, iops, throughput, .. }: SharedFilesystem, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let throughput = throughput.and_then(Throughput::provisioned);
    let recommended = recommendation(subscription, capacity.filter(|_| iops.is_none() || throughput.is_none()));
    let (meters, recommended, limits) = join3(Meters::read(subscription, redundancy, at), recommended, limits(subscription, at)).await;
    let meters = meters?;
    let performance = recommended.and_then(|recommended| {
        let limits = limits?;
        let least = |name: &str| limits.limits.get(name).and_then(|limit| limit.value).ok_or_else(|| ProviderError::incomplete(PROVIDER, name));
        let iops = meters.above_free("Provisioned IOPS", least("minProvisionedIOPerSec")?, iops.or(recommended.iops));
        Ok([iops, meters.above_free("Provisioned Throughput MiBPS", least("minProvisionedThroughputMiBPerSec")?, throughput.or(recommended.throughput))])
    });
    let performance = performance.unwrap_or_else(|error| [Some(Gap::from(error).into()), None]);
    Ok(iter::once(meters.estimate("Provisioned Storage", capacity.map_or(Quantity::Metered, Quantity::capacity))).chain(performance.into_iter().flatten()).collect())
}

async fn recommendation(subscription: &Subscription, capacity: Option<NonZero<u64>>) -> Result<FileShare, ProviderError> {
    match capacity {
        Some(_) => ask(subscription, "getProvisioningRecommendation", &FileShare::sized(capacity)?.of_nfs()).await,
        None => Ok(FileShare::default()),
    }
}

async fn private_endpoint(subscription: &Subscription, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let query = Query { service: "Virtual Network", region: Some("Global"), terms: &[("productName", "Virtual Network Private Link")] };
    let products = subscription.client.products(query, at).await?;
    let meters = [("Standard Private Endpoint", Quantity::ONE), ("Standard Data Processed - Ingress", Quantity::Metered), ("Standard Data Processed - Egress", Quantity::Metered)];
    Ok(meters.map(|(meter, quantity)| Partial::of(meter, products.iter().filter(|product| product.has("meterName", meter)), quantity)).into_iter().collect())
}

// --- [LIMITS]

async fn share_limits(subscription: &Subscription, request: Request<'_>, current: Option<&Observation<SharedFilesystem>>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let count = async { Ok::<_, ProviderError>(if current.is_none() { Some(ask::<Usage>(subscription, "getUsageData", &FileShare::default()).await?.live_shares.file_share_count) } else { None }) };
    let (limits, count) = join(limits(subscription, at), count).await;
    let (limits, count) = (limits?, count?);
    let share = FileShare::provisioned(&request)?;
    let own = [("maxProvisionedStorageGiB", share.storage), ("maxProvisionedIOPerSec", share.iops.map(NonZero::get)), ("maxProvisionedThroughputMiBPerSec", share.throughput.map(NonZero::get))];
    let own = own.into_iter().filter_map(|(name, required)| Some(limits.count(name, current.map(holder).as_deref(), Some(0), Some(required?.into()))));
    Ok(count.map(|count| limits.count("maxFileShares", None, Some(count), Some(1))).into_iter().chain(own.filter_ok(Quota::is_exceeded)).collect())
}

async fn limits(subscription: &Subscription, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
    let region = subscription.region()?;
    let read = async || {
        let Offered { limits } = ask(subscription, "getLimits", &FileShare::default().of_nfs()).await?;
        Ok::<_, ProviderError>(Arc::new(limits.into_iter().map(|(name, value)| (name, ServiceLimit { value: Some(value), .. })).collect()))
    };
    let limits = subscription.client.cache.get(&format!("{}/{region}", subscription.id), read).await?;
    Ok(ServiceLimits { scope: QuotaScope { provider: PROVIDER, account: subscription.id.clone(), region: Some(region.to_owned()) }, limits, observed })
}

async fn ask<T: DeserializeOwned>(subscription: &Subscription, action: &str, share: &FileShare) -> Result<T, ProviderError> {
    let region = subscription.region()?;
    let url = subscription.provider_url(FILE_SHARES, ["locations", region, action])?;
    Ok(subscription.client.query(url.as_str(), &json!({ "properties": share })).await?.decode::<Resource<T>>()?.properties)
}
