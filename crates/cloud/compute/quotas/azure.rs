use async_trait::async_trait;
use futures::future::{OptionFuture, join};
use futures::{StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{COMPUTE_API, NETWORK_API, Resource, Subscription, location_name};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Scope, is_same};
use zirbana_costs::prices::{PriceList, Query};

use super::{Allowance, DiskOrder, Order};
use crate::disks::azure::STANDARD_DISK;
use crate::hardware::azure::sku;
use crate::machines::Size;
use crate::machines::azure::PROVIDER;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SNAPSHOTS: &str = "Standard HDD Managed Disks";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub(crate) enum Redundancy {
    #[display("LRS")]
    Local,
    #[display("ZRS")]
    Zone,
}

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

struct Usages {
    scope: QuotaScope,
    rows: Vec<Usage>,
    observed: Timestamp,
}

impl Usages {
    async fn read(subscription: &Subscription, (namespace, version): (&str, &str), region: &str, observed: Timestamp) -> Result<Self, ProviderError> {
        let url = subscription.resource_url(["providers", namespace, "locations", region, "usages"], version)?;
        let scope = QuotaScope { provider: PROVIDER, account: subscription.id.to_ascii_lowercase(), region: Some(region.to_owned()) };
        Ok(Self { scope, rows: subscription.client.rows(url).try_collect().await?, observed })
    }

    fn find(&self, name: &str, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
        let usage = self.rows.iter().find(|usage| is_same(PROVIDER, &usage.name.value, name))?;
        Some(self.scope.quota(&usage.name.value, Some(usage.current_value), Some(usage.limit), required, self.observed))
    }

    fn quota(&self, name: &str, required: Option<u64>) -> Result<Quota, ProviderError> { self.find(name, required).unwrap_or_else(|| self.scope.quota(name, None, None, required, self.observed)) }

    fn of_disk(&self, disk: &DiskOrder<'_>) -> Vec<Result<Quota, ProviderError>> {
        let kind = disk.kind.map_or(STANDARD_DISK, |kind| kind.name.as_str()).to_ascii_lowercase();
        let pool = kind.trim_end_matches("_lrs").replace('_', "");
        let count = disk.current.is_none().then(|| self.quota(&format!("{pool}DiskCount"), Some(1)));
        count.into_iter().chain(self.find(&format!("{pool}DiskSizeInGB"), Some(disk.added_gibibytes()))).collect()
    }

    fn of_addresses(&self) -> Vec<Result<Quota, ProviderError>> { vec![self.quota("StandardSkuPublicIpAddresses", Some(1))] }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Subscription {
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let region = location_name(self.region()?);
            let compute = Usages::read(self, ("Microsoft.Compute", COMPUTE_API), &region, at);
            let quotas = match order {
                Order::Server(machine) => server_quotas(self, &region, machine.size, compute).await?,
                Order::Disk(disk) => compute.await?.of_disk(&disk),
                Order::Snapshot => {
                    let (usages, redundancy) = join(compute, snapshot_redundancy(self, &region, at)).await;
                    let count = match redundancy? {
                        Redundancy::Local => "StandardSnapshotCount",
                        Redundancy::Zone => "ZRSSnapshotCount",
                    };
                    vec![usages?.quota(count, Some(1))]
                }
                Order::Image => Vec::new(),
                Order::PublicAddress | Order::Address(_) => Usages::read(self, ("Microsoft.Network", NETWORK_API), &region, at).await?.of_addresses(),
            };
            Ok::<_, ProviderError>(stream::iter(quotas))
        };
        read.try_flatten_stream().boxed()
    }
}

async fn server_quotas(
    subscription: &Subscription,
    region: &str,
    size: &Size,
    usages: impl Future<Output = Result<Usages, ProviderError>>,
) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (sku, usages) = join(sku(subscription, region, size.name(PROVIDER)?), usages).await;
    let (sku, usages) = (sku?, usages?);
    let cores = sku.cores().map(u64::from);
    let family = async {
        let family = sku.family.ok_or_else(|| ProviderError::incomplete(PROVIDER, size))?;
        let url = subscription.resource_url(["providers", "Microsoft.ComputeLimit", "locations", region, "vmFamilies", &family], "2026-07-31")?;
        let has_categories = usages.rows.iter().any(|usage| usage.name.value.ends_with("Category"));
        let group = OptionFuture::from(has_categories.then(|| subscription.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
        usages.quota(&group.and_then(|group| group.properties?.category).unwrap_or(family), cores)
    };
    Ok(vec![usages.quota("virtualMachines", Some(1)), usages.quota("cores", cores), family.await])
}

pub(crate) async fn snapshot_redundancy(subscription: &Subscription, region: &str, at: Timestamp) -> Result<Redundancy, ProviderError> {
    let terms = [("productName", SNAPSHOTS), ("meterName", "ZRS Snapshots")];
    let zonal = subscription.client.products(Query { service: "Storage", region: Some(region), terms: &terms }, at).await?;
    Ok(if zonal.is_empty() { Redundancy::Local } else { Redundancy::Zone })
}
