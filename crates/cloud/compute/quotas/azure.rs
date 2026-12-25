use async_trait::async_trait;
use futures::TryStreamExt;
use futures::future::{OptionFuture, join};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{COMPUTE_API, Resource, Subscription, resource_url};
use zirbana_accounts::{ProviderError, Scope, is_same};

use super::{Allowance, Quota, QuotaScope};
use crate::machines::Size;
use crate::machines::azure::PROVIDER;
use crate::offers::azure::{location_name, sku};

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
    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let region = location_name(self.region()?);
        let url = resource_url(&self.id, &["providers", "Microsoft.Compute", "locations", &region, "usages"], COMPUTE_API)?;
        let (sku, usages) = join(sku(self, &region, size.name(PROVIDER)?), self.client.list::<Usage>(url).try_collect::<Vec<_>>()).await;
        let (sku, usages) = (sku?, usages?);
        let family = match &sku.family {
            Some(family) => quota_name(self, &region, family, &usages).await,
            None => Err(ProviderError::incomplete(PROVIDER, size)),
        };
        let scope = QuotaScope { account: self.id.to_ascii_lowercase(), region: Some(region) };
        let quota = |name: &str, required: Option<u32>| {
            let usage = usages.iter().find(|usage| is_same(PROVIDER, &usage.name.value, name));
            let (used, limit) = usage.map(|usage| (usage.current_value, usage.limit)).unzip();
            let name = usage.map_or(name, |usage| usage.name.value.as_str()).to_owned();
            Quota { scope: scope.clone(), name, used, limit, required: required.map(u64::from), observed: Some(at) }.complete(PROVIDER)
        };
        Ok(vec![quota("virtualMachines", Some(1)), quota("cores", sku.cores()), family.and_then(|family| quota(&family, sku.cores()))])
    }
}

async fn quota_name(subscription: &Subscription, region: &str, family: &str, usages: &[Usage]) -> Result<String, ProviderError> {
    let url = resource_url(&subscription.id, &["providers", "Microsoft.ComputeLimit", "locations", region, "vmFamilies", family], "2026-07-31")?;
    let has_categories = usages.iter().any(|usage| usage.name.value.ends_with("Category"));
    let found = OptionFuture::from(has_categories.then(|| subscription.client.find::<Resource<VmFamily>>(&url))).await.transpose()?.flatten();
    Ok(found.and_then(|found| found.properties?.category).unwrap_or_else(|| family.to_owned()))
}
