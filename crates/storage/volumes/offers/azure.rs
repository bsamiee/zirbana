use core::{iter, num::NonZero};
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::{join, join3};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use zirbana_accounts::azure::{Resource, Subscription};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::Gap;
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Offers, Order, holder, resulting, sized};
use crate::filesystems::azure::{FILE_SHARES, FileShare, MEDIA, PROVIDER};
use crate::filesystems::{Files, Redundancy, Request, Throughput};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Deserialize)]
struct Offered {
    limits: Limits,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    max_file_shares: u64,
    max_file_share_snapshots: u64,
    max_file_share_private_endpoint_connections: u64,
    #[serde(rename = "maxProvisionedStorageGiB")]
    max_storage: u64,
    #[serde(rename = "minProvisionedIOPerSec")]
    min_iops: u32,
    #[serde(rename = "maxProvisionedIOPerSec")]
    max_iops: u64,
    #[serde(rename = "minProvisionedThroughputMiBPerSec")]
    min_throughput: u32,
    #[serde(rename = "maxProvisionedThroughputMiBPerSec")]
    max_throughput: u64,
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
    async fn read(subscription: &Subscription, redundancy: Redundancy, at: Timestamp) -> Result<Self, ProviderError> {
        let redundancy = match redundancy {
            Redundancy::Regional => "ZRS",
            Redundancy::Zonal => "LRS",
        };
        let query = Query { service: "Storage", region: Some(subscription.region()?), terms: &[("productName", "Azure Files Provisioned v2")] };
        Ok(Self { products: subscription.client.products(query, at).await?, sku: format!("{MEDIA} {redundancy}") })
    }

    fn sold(&self, meter: &str) -> impl Iterator<Item = &Product> { self.products.iter().filter(move |product| product.has("meterName", meter)) }

    fn estimate(&self, meter: &str) -> Estimate {
        let meter = format!("{} {meter}", self.sku);
        Estimate::of(&meter, self.sold(&meter))
    }

    fn above_free(&self, meter: &str, least: u32, units: Option<NonZero<u32>>) -> Option<Estimate> {
        let Some(units) = units else { return Some(Gap::Omitted(format!("Azure names no amount for {} {meter}, which it charges for", self.sku)).into()) };
        let free = self.sold(&format!("{} {meter} Free", self.sku)).next().map_or(0, |_| least);
        NonZero::new(units.get().saturating_sub(free)).map(|charged| self.estimate(meter).times(charged.get().into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Subscription {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Filesystem { request, current } => share(self, resulting(request, current), at).await,
            Order::MountTarget { .. } => private_endpoint(self, at).await,
            Order::Snapshot(filesystem) => {
                let redundancy = filesystem.observed.redundancy.ok_or_else(|| ProviderError::incomplete(PROVIDER, &filesystem.identity.id))?;
                Ok(Meters::read(self, redundancy, at).await?.estimate("Overflow Snapshot Usage"))
            }
        }
    }

    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let scope = QuotaScope { provider: PROVIDER, account: self.id.clone(), region: Some(self.region()?.to_owned()) };
        let quota = |name: &str, used: u64, limit: u64, required: u64| scope.quota(name, Some(used), Some(limit), Some(required), at);
        Ok(match order {
            Order::Filesystem { request, current } => {
                let count =
                    async { Ok::<_, ProviderError>(if current.is_none() { Some(ask::<Usage>(self, "getUsageData", &FileShare::default()).await?.live_shares.file_share_count) } else { None }) };
                let (limits, count) = join(limits(self), count).await;
                let (limits, count) = (limits?, count?);
                let share = FileShare::provisioned(&request)?;
                let own = [
                    ("maxProvisionedStorageGiB", limits.max_storage, share.storage),
                    ("maxProvisionedIOPerSec", limits.max_iops, share.iops.map(NonZero::get)),
                    ("maxProvisionedThroughputMiBPerSec", limits.max_throughput, share.throughput.map(NonZero::get)),
                ];
                let own = own.into_iter().filter_map(|(name, limit, required)| Some(quota(&iter::once(name.to_owned()).chain(current.map(holder)).join(" "), 0, limit, required?.into())));
                count.map(|count| quota("maxFileShares", count, limits.max_file_shares, 1)).into_iter().chain(own.filter_ok(Quota::is_exceeded)).collect::<Vec<_>>()
            }
            Order::MountTarget { filesystem: Some(filesystem), .. } => {
                let most = limits(self).await?.max_file_share_private_endpoint_connections;
                let used = filesystem.observed.mount_targets as u64;
                vec![quota(&format!("maxFileSharePrivateEndpointConnections {}", holder(filesystem)), used, most, 1)]
            }
            Order::Snapshot(filesystem) => {
                let (limits, snapshots) = join(limits(self), self.snapshots(filesystem)).await;
                vec![quota(&format!("maxFileShareSnapshots {}", holder(filesystem)), snapshots?.len() as u64, limits?.max_file_share_snapshots, 1)]
            }
            Order::MountTarget { filesystem: None, .. } => Vec::new(),
        })
    }
}

// --- [PRICES]

async fn share(subscription: &Subscription, request: Request<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let (meters, performance, limits) = join3(Meters::read(subscription, request.redundancy, at), advised(subscription, request), limits(subscription)).await;
    let meters = meters?;
    let performance = performance.and_then(|performance| {
        let limits = limits?;
        let iops = meters.above_free("Provisioned IOPS", limits.min_iops, performance.iops);
        Ok([iops, meters.above_free("Provisioned Throughput MiBPS", limits.min_throughput, performance.throughput.and_then(Throughput::provisioned))])
    });
    let performance = performance.unwrap_or_else(|error| [Some(Estimate::unknown(&error)), None]);
    Ok(iter::once(sized(request.capacity, meters.estimate("Provisioned Storage"))).chain(performance.into_iter().flatten()).sum())
}

async fn advised<'input>(subscription: &Subscription, request: Request<'input>) -> Result<Request<'input>, ProviderError> {
    if request.capacity.is_none() || request.iops.is_some() && request.throughput.is_some() {
        return Ok(request);
    }
    let size = FileShare::provisioned(&Request { iops: None, throughput: None, ..request })?.of_nfs();
    let FileShare { iops, throughput, .. } = ask(subscription, "getProvisioningRecommendation", &size).await?;
    Ok(Request { iops: request.iops.or(iops), throughput: request.throughput.or(throughput.map(Throughput::Provisioned)), ..request })
}

async fn private_endpoint(subscription: &Subscription, at: Timestamp) -> Result<Estimate, ProviderError> {
    let query = Query { service: "Virtual Network", region: Some("Global"), terms: &[("productName", "Virtual Network Private Link")] };
    let products = subscription.client.products(query, at).await?;
    let meters = ["Standard Private Endpoint", "Standard Data Processed - Ingress", "Standard Data Processed - Egress"];
    Ok(meters.map(|meter| Estimate::of(meter, products.iter().filter(|product| product.has("meterName", meter)))).into_iter().sum())
}

// --- [LIMITS]

async fn limits(subscription: &Subscription) -> Result<Arc<Limits>, ProviderError> {
    let read = async || ask::<Offered>(subscription, "getLimits", &FileShare::default().of_nfs()).await.map(|offered| Arc::new(offered.limits));
    subscription.client.cache.get(&format!("{}/{}", subscription.id, subscription.region()?), read).await
}

async fn ask<T: DeserializeOwned>(subscription: &Subscription, action: &str, share: &FileShare) -> Result<T, ProviderError> {
    let region = subscription.region()?;
    let url = subscription.resource_url(["providers", FILE_SHARES.namespace, "locations", region, action], FILE_SHARES.version)?;
    let answer = subscription.client.query(url.as_str(), &json!({ "properties": share })).await?.decode::<Resource<T>>()?;
    Ok(answer.into_parts()?.1)
}
