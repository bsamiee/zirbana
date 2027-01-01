use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures::future::{join, join3};
use jiff::Timestamp;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use zirbana_accounts::azure::{PROVIDER, Resource, Subscription};
use zirbana_accounts::quotas::{QuotaScope, ServiceLimit, ServiceLimits};
use zirbana_accounts::{ProviderError, Scope};
use zirbana_costs::prices::{Meters, Price, PriceList, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Offers, Order, filesystem_limits, holder};
use crate::filesystems::azure::{FILE_SHARES, FileShare, MEDIA};
use crate::filesystems::{Files, Redundancy, SharedFilesystem};
use crate::throughput::Throughput;

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Subscription {
    async fn quote<'order>(&'order self, order: Order<'order>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        Ok(match order {
            Order::Filesystem { request, current } => {
                let ordered = request.filesystem(current.map(|filesystem| &filesystem.observed));
                Quote::new(share(self, ordered, at), async move {
                    let usage = async { Ok(ask::<Usage>(self, "getUsageData", &FileShare::default()).await?.live_shares.file_share_count) };
                    let share = FileShare::provisioned(&request)?;
                    let own = [
                        ("maxProvisionedStorageGiB", share.storage),
                        ("maxProvisionedIOPerSec", share.iops.map(NonZero::get)),
                        ("maxProvisionedThroughputMiBPerSec", share.throughput.map(NonZero::get)),
                    ];
                    filesystem_limits(current, limits(self, at), ("maxFileShares", usage), own).await
                })
            }
            Order::MountTarget { filesystem, .. } => Quote::new(private_endpoint(self, at), async move {
                let Some(filesystem) = filesystem else { return Ok(None) };
                let used = filesystem.observed.mount_targets as u64;
                limits(self, at).await?.count("maxFileSharePrivateEndpointConnections", Some(&holder(filesystem)), Some(used), Some(1)).map(Some)
            }),
            Order::Snapshot(filesystem) => {
                let overflow = async move {
                    let (meters, sku) = share_meters(self, filesystem.observed.redundancy, at).await?;
                    Ok::<_, ProviderError>(meters.estimate(&format!("{sku} Overflow Snapshot Usage"), Quantity::Metered))
                };
                Quote::new(overflow, async move {
                    let (limits, snapshots) = join(limits(self, at), self.snapshots(filesystem)).await;
                    limits?.count("maxFileShareSnapshots", Some(&holder(filesystem)), Some(snapshots?.len() as u64), Some(1))
                })
            }
        })
    }
}

async fn ask<T: DeserializeOwned>(subscription: &Subscription, action: &str, share: &FileShare) -> Result<T, ProviderError> {
    let region = subscription.region()?;
    let url = subscription.provider_url(FILE_SHARES, ["locations", region, action])?;
    Ok(subscription.client.query(url.as_str(), &json!({ "properties": share })).await?.decode::<Resource<T>>()?.properties)
}

// --- [PRICES]

async fn share_meters(subscription: &Subscription, redundancy: Option<Redundancy>, at: Timestamp) -> Result<(Meters, String), ProviderError> {
    let redundancy = match redundancy.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the redundancy of a share"))? {
        Redundancy::Regional => "ZRS",
        Redundancy::Zonal => "LRS",
    };
    let query = Query { service: "Storage", region: Some(subscription.region()?), terms: &[("productName", "Azure Files Provisioned v2")] };
    Ok((subscription.client.meters(query, "meterName", at).await?, format!("{MEDIA} {redundancy}")))
}

async fn share(subscription: &Subscription, SharedFilesystem { redundancy, capacity, iops, throughput, .. }: SharedFilesystem, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let throughput = throughput.and_then(Throughput::provisioned);
    let recommended = async {
        match capacity.filter(|_| iops.is_none() || throughput.is_none()) {
            Some(bytes) => ask(subscription, "getProvisioningRecommendation", &FileShare::sized(Some(bytes))?.of_nfs()).await,
            None => Ok(FileShare::default()),
        }
    };
    let (meters, recommended, limits) = join3(share_meters(subscription, redundancy, at), recommended, limits(subscription, at)).await;
    let (meters, sku) = meters?;
    let rates = [
        ("Provisioned IOPS", "minProvisionedIOPerSec", iops, recommended.as_ref().map(|share| share.iops)),
        ("Provisioned Throughput MiBPS", "minProvisionedThroughputMiBPerSec", throughput, recommended.as_ref().map(|share| share.throughput)),
    ];
    let performance = rates.map(|(meter, least, ordered, default)| {
        let name = format!("{sku} {meter}");
        let free =
            if meters.contains(&format!("{name} Free")) { limits.as_ref()?.limits.get(least).and_then(|limit| limit.value).ok_or_else(|| ProviderError::incomplete(PROVIDER, least))? } else { 0 };
        let units = ordered.map_or(default, |units| Ok(Some(units)))?.map(|units| NonZero::<u64>::from(units).get().saturating_sub(free));
        Ok::<_, Gap>((units != Some(0)).then(|| meters.estimate(&name, units.map(|count| Quantity::Pieces(count.into())))))
    });
    let storage = meters.estimate(&format!("{sku} Provisioned Storage"), capacity.map_or(Quantity::Metered, Quantity::capacity));
    Ok([storage, performance.into_iter().collect()].into_iter().collect())
}

async fn private_endpoint(subscription: &Subscription, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let query = Query { service: "Virtual Network", region: Some("Global"), terms: &[("productName", "Virtual Network Private Link")] };
    let prices = subscription.client.meters(query, "meterName", at).await?;
    let meters = [("Standard Private Endpoint", Quantity::ONE), ("Standard Data Processed - Ingress", Quantity::Metered), ("Standard Data Processed - Egress", Quantity::Metered)];
    Ok(meters.map(|(meter, quantity)| prices.estimate(meter, quantity)).into_iter().collect())
}

// --- [LIMITS]

async fn limits(subscription: &Subscription, observed: Timestamp) -> Result<ServiceLimits, ProviderError> {
    let region = subscription.region()?;
    let read = async || {
        let Offered { limits } = ask(subscription, "getLimits", &FileShare::default().of_nfs()).await?;
        Ok::<_, ProviderError>(Arc::new(limits.into_iter().map(|(name, value)| (name, ServiceLimit { value: Some(value), .. })).collect()))
    };
    let limits = subscription.client.cache.get(&format!("{}/{region}", subscription.id), read).await?;
    Ok(ServiceLimits { scope: QuotaScope { provider: PROVIDER, account: subscription.id.clone(), region: Some(region.to_owned()) }, limits, observed })
}
