use core::{future::ready, num::NonZero};

use async_trait::async_trait;
use bytesize::{GIB, TIB};
use futures::TryStreamExt;
use futures::future::join;
use google_cloud_filestore_v1::model::instance::Tier;
use jiff::Timestamp;
use zirbana_accounts::google::{PROVIDER, Project, applicable_limit};
use zirbana_accounts::quotas::{Quota, QuotaScope, ServiceLimit};
use zirbana_accounts::{ProviderError, Refusal, Scope, Supplier};
use zirbana_costs::prices::google::{COMPUTE_ENGINE, Meters};
use zirbana_costs::prices::{Price, PriceList, Product, Quantity, Query};
use zirbana_costs::{Partial, quotes::Quote};

use super::{Offers, Order};
use crate::filesystems::{SharedFilesystem, google::tier_of};

// --- [VALUES] --------------------------------------------------------------------------

const FILESTORE: &str = "D97E-AB26-5D95";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Offers for Project {
    async fn quote<'order>(&'order self, order: Order<'order>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        match order {
            Order::Filesystem { request, current } => {
                let current = current.map(|filesystem| &filesystem.observed);
                Ok(Quote::new(instance(self, request.filesystem(current), at), capacity(self, request.filesystem(current), current, at)))
            }
            Order::MountTarget { .. } => Err(PROVIDER.refuse("a mount target", Refusal::Unsupported("a Filestore instance has its address already"))),
            Order::Snapshot(_) => Ok(Quote::new(ready(Price::free("a snapshot, which takes its space from the capacity of the instance")), ready(None::<Quota>))),
        }
    }
}

// --- [PRICES]

async fn instance(project: &Project, ordered: SharedFilesystem, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let region = project.region()?;
    let list = Query { service: FILESTORE, region: Some(region), terms: &[("usageType", "OnDemand")] };
    let (products, network) = join(project.client.products(list, at), Meters::read(&project.client, COMPUTE_ENGINE, region, at)).await;
    let products = products?;
    let tier = match tier_of(&ordered) {
        Tier::HighScaleSsd => "HIGH_SCALE".to_owned(),
        tier => tier.to_string(),
    };
    let is_of_tier = |description: &str| tier.split('_').all(|part| description.split(|letter: char| !letter.is_ascii_alphanumeric()).any(|word| word.eq_ignore_ascii_case(part)));
    let price = |meter: &str, quantity| {
        let sells = |product: &&Product| product.attribute("description").is_some_and(|description| description.starts_with(meter) && is_of_tier(description));
        Partial::of(&format!("{meter} {tier}"), products.iter().filter(sells), quantity)
    };
    let capacity = ordered.capacity.map_or(Quantity::Metered, Quantity::capacity);
    let own = match ordered.iops {
        None => vec![price("Filestore Capacity", capacity)],
        Some(iops) => vec![price("Filestore Instance Count", Quantity::ONE), price("Filestore Instance Capacity", capacity), price("Filestore Instance IOPS", Quantity::Pieces(iops.get().into()))],
    };
    let traffic = network.map(|meters| meters.estimate("Network Inter Zone Data Transfer Out", Quantity::Metered));
    Ok(own.into_iter().chain([traffic.into()]).collect())
}

// --- [LIMITS]

async fn capacity(project: &Project, ordered: SharedFilesystem, current: Option<&SharedFilesystem>, at: Timestamp) -> Result<Option<Quota>, ProviderError> {
    let region = project.region()?;
    let name = pool(&ordered).ok_or_else(|| PROVIDER.refuse(tier_of(&ordered), Refusal::Unsupported("no quota is known for this tier")))?;
    let counted = |filesystem: &SharedFilesystem| filesystem.capacity.filter(|_| pool(filesystem) == Some(name)).map_or(0, |bytes| bytes.get().div_ceil(GIB));
    let Some(required) = NonZero::new(counted(&ordered).saturating_sub(current.map_or(0, counted))) else { return Ok(None) };
    let instances = Supplier::<SharedFilesystem>::list(project).try_filter(|filesystem| ready(filesystem.location.region.as_deref() == Some(region)));
    let (quotas, used) = join(project.service_quotas("file.googleapis.com"), instances.try_fold(0, |used, filesystem| ready(Ok(used + counted(&filesystem.observed))))).await;
    let (quotas, used) = (quotas?, used?);
    let limit = quotas.iter().find(|quota| quota.quota_id == name).and_then(|quota| applicable_limit(quota, &[region], |_| false));
    let scope = QuotaScope { provider: PROVIDER, account: project.id.clone(), region: Some(region.to_owned()) };
    match limit {
        Some(..0) => Ok(None),
        limit => scope.quota(name, ServiceLimit { value: limit.and_then(|limit| limit.try_into().ok()), used: Some(used) }, Some(required.get()), at).map(Some),
    }
}

fn pool(filesystem: &SharedFilesystem) -> Option<&'static str> {
    match tier_of(filesystem) {
        Tier::BasicHdd | Tier::Standard => Some("StandardStorageGbPerRegion"),
        Tier::BasicSsd | Tier::Premium => Some("PremiumStorageGbPerRegion"),
        Tier::HighScaleSsd => Some("HighScaleSSDStorageGibPerRegion"),
        Tier::Zonal if filesystem.capacity.is_some_and(|bytes| bytes.get() >= 10 * TIB) => Some("HighScaleSSDStorageGibPerRegion"),
        Tier::Enterprise | Tier::Regional | Tier::Zonal => Some("EnterpriseStorageGibPerRegion"),
        _ => None,
    }
}
