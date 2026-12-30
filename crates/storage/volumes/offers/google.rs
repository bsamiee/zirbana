use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use bytesize::{GIB, TIB};
use futures::{StreamExt, TryFutureExt, TryStreamExt, future::join, stream, stream::BoxStream};
use google_cloud_filestore_v1::model::instance::Tier;
use jiff::Timestamp;
use zirbana_accounts::google::{Project, applicable_limit};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Refusal, Scope, Supplier};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query, google::Meters};

use super::{FilesystemOrder, Offers, Order};
use crate::filesystems::SharedFilesystem;
use crate::filesystems::google::{PROVIDER, tier_of};

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const FILESTORE: &str = "D97E-AB26-5D95";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Project {
    async fn estimate(&self, order: Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        match order {
            Order::Filesystem(order) => instance(self, order.resulting(), at).await,
            Order::MountTarget { .. } => Err(PROVIDER.refuse("a mount target", Refusal::Unsupported("a Filestore instance has its address already"))),
            Order::Snapshot(_) => Ok(Estimate::free("a snapshot, which takes its space from the capacity of the instance")),
        }
    }

    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let quota = match order {
                Order::Filesystem(order) => capacity(self, order.resulting(), at).await?,
                Order::MountTarget { .. } | Order::Snapshot(_) => None,
            };
            Ok::<_, ProviderError>(stream::iter(quota.map(Ok)))
        };
        read.try_flatten_stream().boxed()
    }
}

// --- [PRICES]

async fn instance(project: &Project, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
    let region = project.region()?;
    let list = Query { service: FILESTORE, region: Some(region), terms: &[("usageType", "OnDemand")] };
    let (products, network) = join(project.client.products(list, at), Meters::read(&project.client, COMPUTE_ENGINE, region, at)).await;
    let products = products?;
    let tier = match tier_of(order.redundancy, order.tier) {
        Tier::HighScaleSsd => "HIGH_SCALE".to_owned(),
        tier => tier.to_string(),
    };
    let is_of_tier = |description: &str| tier.split('_').all(|part| description.split(|letter: char| !letter.is_ascii_alphanumeric()).any(|word| word.eq_ignore_ascii_case(part)));
    let metered = |meter: &str| {
        let sells = |product: &&Product| product.attribute("description").is_some_and(|description| description.starts_with(meter) && is_of_tier(description));
        Estimate::of(&format!("{meter} {tier}"), products.iter().filter(sells))
    };
    let own = match order.iops {
        None => vec![order.sized(metered("Filestore Capacity"))],
        Some(iops) => vec![metered("Filestore Instance Count"), order.sized(metered("Filestore Instance Capacity")), metered("Filestore Instance IOPS").times(iops.get().into())],
    };
    let traffic = network.map_or_else(|error| Estimate::unknown(&error), |meters| meters.estimate("Network Inter Zone Data Transfer Out"));
    Ok(own.into_iter().chain([traffic]).sum())
}

// --- [LIMITS]

async fn capacity(project: &Project, order: FilesystemOrder<'_>, at: Timestamp) -> Result<Option<Quota>, ProviderError> {
    let (region, tier) = (project.region()?, tier_of(order.redundancy, order.tier));
    let Some(bytes) = order.capacity else { return Ok(None) };
    let name = pool(&tier, bytes).ok_or_else(|| PROVIDER.refuse(&tier, Refusal::Unsupported("no quota is known for this tier")))?;
    let counted = |SharedFilesystem { tier, capacity, .. }: &SharedFilesystem| {
        let is_counted = |bytes: &NonZero<u64>| tier.as_deref().is_some_and(|tier| pool(&Tier::from(tier), *bytes) == Some(name));
        capacity.filter(is_counted).map_or(0, |bytes| bytes.get().div_ceil(GIB))
    };
    let current = order.current.map_or(0, |filesystem| counted(&filesystem.observed));
    let Some(required) = NonZero::new(bytes.get().div_ceil(GIB).saturating_sub(current)) else { return Ok(None) };
    let instances = Supplier::<SharedFilesystem>::list(project).try_filter(|filesystem| ready(filesystem.location.region.as_deref() == Some(region)));
    let (quotas, used) = join(project.service_quotas("file.googleapis.com"), instances.try_fold(0, |used, filesystem| ready(Ok(used + counted(&filesystem.observed))))).await;
    let (quotas, used) = (quotas?, used?);
    let info = quotas.iter().find(|quota| quota.quota_id == name).and_then(|quota| applicable_limit(quota, &[region], |_| false));
    let limit = info.and_then(|info| info.details.as_ref()).map(|details| details.value);
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    match limit {
        Some(..0) => Ok(None),
        limit => scope.quota(name, Some(used), limit.and_then(|limit| limit.try_into().ok()), Some(required.get()), at).map(Some),
    }
}

const fn pool(tier: &Tier, capacity: NonZero<u64>) -> Option<&'static str> {
    match tier {
        Tier::BasicHdd | Tier::Standard => Some("StandardStorageGbPerRegion"),
        Tier::BasicSsd | Tier::Premium => Some("PremiumStorageGbPerRegion"),
        Tier::HighScaleSsd => Some("HighScaleSSDStorageGibPerRegion"),
        Tier::Zonal if capacity.get() >= 10 * TIB => Some("HighScaleSSDStorageGibPerRegion"),
        Tier::Enterprise | Tier::Regional | Tier::Zonal => Some("EnterpriseStorageGibPerRegion"),
        _ => None,
    }
}
