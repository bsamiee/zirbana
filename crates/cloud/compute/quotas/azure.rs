use core::iter;

use async_trait::async_trait;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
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
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let region = location_name(self.region()?);
            let (namespace, version) = if matches!(order, Order::Address(_)) { ("Microsoft.Network", NETWORK_API) } else { ("Microsoft.Compute", COMPUTE_API) };
            let usages = self.client.list::<Usage>(self.resource_url(["providers", namespace, "locations", &region, "usages"], version)?).try_collect::<Vec<_>>();
            let sku = OptionFuture::from(if let Order::Machine(size) = order { Some(sku(self, &region, size.name(PROVIDER)?)) } else { None });
            let (sku, usages) = join(sku, usages).await;
            let (sku, usages) = (sku.transpose()?, usages?);
            let scope = QuotaScope { provider: PROVIDER, account: self.id.to_ascii_lowercase(), region: Some(region.clone()) };
            let find = |name: &str| usages.iter().find(|usage| is_same(PROVIDER, &usage.name.value, name));
            let quota = |name: &str, required: Option<u64>| match find(name) {
                None => scope.quota(name, None, None, required, at),
                Some(usage) => scope.quota(&usage.name.value, Some(usage.current_value), Some(usage.limit), required, at),
            };
            let quotas = match order {
                Order::Machine(size) => {
                    let cores = sku.as_ref().and_then(ResourceSku::cores).map(u64::from);
                    let family = async {
                        let family = sku.and_then(|sku| sku.family).ok_or_else(|| ProviderError::incomplete(PROVIDER, size))?;
                        let url = self.resource_url(["providers", "Microsoft.ComputeLimit", "locations", &region, "vmFamilies", &family], "2026-07-31")?;
                        let has_categories = usages.iter().any(|usage| usage.name.value.ends_with("Category"));
                        let group = OptionFuture::from(has_categories.then(|| self.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
                        quota(&group.and_then(|group| group.properties?.category).unwrap_or(family), cores)
                    };
                    vec![quota("virtualMachines", Some(1)), quota("cores", cores), family.await]
                }
                Order::Disk(disk) => {
                    let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()).to_ascii_lowercase();
                    let pool = kind.trim_end_matches("_lrs").replace('_', "");
                    let capacity = format!("{pool}DiskSizeInGB");
                    let sized = find(&capacity).map(|_| quota(&capacity, PROVIDER.gibibytes(disk.bytes).ok()));
                    iter::once(quota(&format!("{pool}DiskCount"), Some(1))).chain(sized).collect()
                }
                Order::Snapshot => vec![quota("StandardSnapshotCount", Some(1))],
                Order::Image => Vec::new(),
                Order::Address(_) => vec![quota("StandardSkuPublicIpAddresses", Some(1))],
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }
}
