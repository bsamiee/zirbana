use core::iter;

use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, Resource, Subscription};
use zirbana_accounts::{ProviderError, Scope, is_same};

use super::{Allowance, Order, Quota, QuotaScope};
use crate::machines::azure::PROVIDER;
use crate::offers::azure::{ResourceSku, STANDARD_DISK, location_name, sku};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Usage {
    name: UsageName,
    current_value: u64,
    limit: u64,
}

#[derive(Deserialize)]
struct UsageName {
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct VmFamily {
    category: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Subscription {
    async fn quotas(&self, order: Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let region = location_name(self.region()?);
        let (namespace, version) = if matches!(order, Order::Address(_)) { ("Microsoft.Network", NETWORK_API) } else { ("Microsoft.Compute", COMPUTE_API) };
        let listed = self.client.list::<Usage>(self.resource_url(["providers", namespace, "locations", &region, "usages"], version)?).try_collect::<Vec<_>>();
        let sku = OptionFuture::from(if let Order::Machine(size) = order { Some(sku(self, &region, size.name(PROVIDER)?)) } else { None });
        let (sku, usages) = join(sku, listed).await;
        let (sku, usages) = (sku.transpose()?, usages?);
        let scope = QuotaScope { provider: PROVIDER, account: self.id.to_ascii_lowercase(), region: Some(region.clone()) };
        let found = |name: &str| usages.iter().find(|usage| is_same(PROVIDER, &usage.name.value, name));
        let quota = |name: &str, required: Option<u64>| {
            let (used, limit) = found(name).map(|usage| (usage.current_value, usage.limit)).unzip();
            let name = found(name).map_or(name, |usage| usage.name.value.as_str()).to_owned();
            Quota { scope: scope.clone(), name, used, limit, required, observed: Some(at), counts_reservations: false }.complete()
        };
        Ok(match (order, sku) {
            (Order::Machine(size), sku) => {
                let cores = sku.as_ref().and_then(ResourceSku::cores).map(u64::from);
                let family = match sku.and_then(|sku| sku.family) {
                    Some(family) => quota_name(self, &region, &family, &usages).await,
                    None => Err(ProviderError::incomplete(PROVIDER, size)),
                };
                vec![quota("virtualMachines", Some(1)), quota("cores", cores), family.and_then(|family| quota(&family, cores))]
            }
            (Order::Disk(disk), _) => {
                let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()).to_ascii_lowercase();
                let pool = kind.trim_end_matches("_lrs").replace('_', "");
                let capacity = format!("{pool}DiskSizeInGB");
                let sized = found(&capacity).map(|_| quota(&capacity, PROVIDER.gibibytes(disk.bytes).ok()));
                iter::once(quota(&format!("{pool}DiskCount"), Some(1))).chain(sized).collect()
            }
            (Order::Snapshot, _) => vec![quota("StandardSnapshotCount", Some(1))],
            (Order::Address(_), _) => vec![quota("StandardSkuPublicIpAddresses", Some(1))],
        })
    }
}

async fn quota_name(subscription: &Subscription, region: &str, family: &str, usages: &[Usage]) -> Result<String, ProviderError> {
    let url = subscription.resource_url(["providers", "Microsoft.ComputeLimit", "locations", region, "vmFamilies", family], "2026-07-31")?;
    let has_categories = usages.iter().any(|usage| usage.name.value.ends_with("Category"));
    let found = OptionFuture::from(has_categories.then(|| subscription.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
    Ok(found.and_then(|found| found.properties?.category).unwrap_or_else(|| family.to_owned()))
}
