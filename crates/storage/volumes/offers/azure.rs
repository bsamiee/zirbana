use core::num::NonZero;
use std::sync::Arc;

use async_trait::async_trait;
use bytesize::GIB;
use futures::future::{join, join3};
use futures::{StreamExt, TryFutureExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zirbana_accounts::azure::{Subscription, location_name};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{FilesystemOrder, Offers, Order, holder};
use crate::filesystems::azure::{FILE_SHARES, MEDIA, PROVIDER};
use crate::filesystems::{Files, Redundancy, Throughput};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Deserialize)]
struct Answer<Properties> {
    properties: Properties,
}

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

#[derive(Deserialize)]
struct Performance {
    #[serde(rename = "provisionedIOPerSec")]
    iops: Option<NonZero<u32>>,
    #[serde(rename = "provisionedThroughputMiBPerSec")]
    throughput: Option<NonZero<u32>>,
}

impl Performance {
    async fn read(subscription: &Subscription, order: FilesystemOrder<'_>) -> Result<Self, ProviderError> {
        let declared = Self { iops: order.iops, throughput: order.throughput.and_then(Throughput::provisioned) };
        match (&declared, order.capacity) {
            (Self { iops: Some(_), throughput: Some(_) }, _) | (_, None) => Ok(declared),
            (_, Some(bytes)) => {
                let size = json!({ "provisionedStorageGiB": PROVIDER.gibibytes::<u32>(bytes)?, "protocol": "NFS", "mediaTier": MEDIA });
                let Self { iops, throughput } = ask(subscription, "getProvisioningRecommendation", size).await?;
                Ok(Self { iops: declared.iops.or(iops), throughput: declared.throughput.or(throughput) })
            }
        }
    }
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

    fn above_free(&self, meter: &str, least: u32, units: Option<NonZero<u32>>) -> Estimate {
        let Some(units) = units else { return Estimate { omissions: vec![format!("Azure names no amount for {} {meter}, which it charges for", self.sku)], .. } };
        let free = self.sold(&format!("{} {meter} Free", self.sku)).next().map_or(0, |_| least);
        NonZero::new(units.get().saturating_sub(free)).map_or_default(|charged| self.estimate(meter).times(charged.get().into()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Subscription {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Filesystem(order) => share(self, order.resulting(), at).await,
            Order::MountTarget { .. } => private_endpoint(self, at).await,
            Order::Snapshot(filesystem) => {
                let redundancy = filesystem.observed.redundancy.ok_or_else(|| ProviderError::incomplete(PROVIDER, &filesystem.identity.id))?;
                Ok(Meters::read(self, redundancy, at).await?.estimate("Overflow Snapshot Usage"))
            }
        }
    }

    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let scope = QuotaScope { provider: PROVIDER, account: self.id.to_ascii_lowercase(), region: Some(location_name(self.region()?)) };
            let quota = |name: &str, used: u64, limit: u64, required: u64| scope.quota(name, Some(used), Some(limit), Some(required), at);
            let quotas = match order {
                Order::Filesystem(order) => {
                    let count = async {
                        match order.current {
                            None => ask::<Usage>(self, "getUsageData", json!({})).await.map(|usage| Some(usage.live_shares.file_share_count)),
                            Some(_) => Ok(None),
                        }
                    };
                    let (limits, count) = join(limits(self), count).await;
                    let (limits, count) = (limits?, count?);
                    let own = [
                        ("maxProvisionedStorageGiB", limits.max_storage, order.capacity.map(|bytes| bytes.get().div_ceil(GIB))),
                        ("maxProvisionedIOPerSec", limits.max_iops, order.iops.map(|iops| iops.get().into())),
                        ("maxProvisionedThroughputMiBPerSec", limits.max_throughput, order.throughput.and_then(Throughput::provisioned).map(|rate| rate.get().into())),
                    ];
                    let own =
                        own.into_iter().filter_map(|(name, limit, required)| Some(quota(&[Some(name.to_owned()), order.current.map(holder)].into_iter().flatten().join(" "), 0, limit, required?)));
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
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }
}

// --- [PRICES]

async fn share(subscription: &Subscription, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let (meters, performance, limits) = join3(Meters::read(subscription, order.redundancy, at), Performance::read(subscription, order), limits(subscription)).await;
    let meters = meters?;
    let performance = performance.and_then(|performance| {
        let limits = limits?;
        let iops = meters.above_free("Provisioned IOPS", limits.min_iops, performance.iops);
        Ok([iops, meters.above_free("Provisioned Throughput MiBPS", limits.min_throughput, performance.throughput)].into_iter().sum::<Estimate>())
    });
    Ok([order.sized(meters.estimate("Provisioned Storage")), performance.unwrap_or_else(|error| Estimate::unknown(&error))].into_iter().sum())
}

async fn private_endpoint(subscription: &Subscription, at: Timestamp) -> Result<Estimate, ProviderError> {
    let query = Query { service: "Virtual Network", region: Some("Global"), terms: &[("productName", "Virtual Network Private Link")] };
    let products = subscription.client.products(query, at).await?;
    let meters = ["Standard Private Endpoint", "Standard Data Processed - Ingress", "Standard Data Processed - Egress"];
    Ok(meters.map(|meter| Estimate::of(meter, products.iter().filter(|product| product.has("meterName", meter)))).into_iter().sum())
}

// --- [LIMITS]

async fn limits(subscription: &Subscription) -> Result<Arc<Limits>, ProviderError> {
    let read = async || ask::<Offered>(subscription, "getLimits", json!({ "protocol": "NFS", "mediaTier": MEDIA })).await.map(|offered| Arc::new(offered.limits));
    subscription.client.cache.get(&format!("{}/{}", subscription.id, location_name(subscription.region()?)), read).await
}

async fn ask<T: DeserializeOwned>(subscription: &Subscription, action: &str, properties: Value) -> Result<T, ProviderError> {
    let region = location_name(subscription.region()?);
    let url = subscription.resource_url(["providers", FILE_SHARES.namespace, "locations", &region, action], FILE_SHARES.version)?;
    let answer = subscription.client.query(url.as_str(), &json!({ "properties": properties })).await?.decode::<Answer<T>>()?;
    Ok(answer.properties)
}
