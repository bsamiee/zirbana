use std::collections::BTreeMap;

use futures::TryStreamExt;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::azure::{COMPUTE_API, Page, Subscription, resource_url};

use super::{Quota, QuotaScope};
use crate::machines::azure::PROVIDER;
use crate::offers::azure::Capability;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metric {
    name: Capability,
    current_value: Option<u64>,
    limit: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(subscription: &Subscription, family: Option<&str>, cores: Option<u32>) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let region = subscription.region()?.to_ascii_lowercase();
    let url = resource_url(&subscription.id, &["providers", "Microsoft.Compute", "locations", &region, "usages"], COMPUTE_API)?;
    let pages = subscription.client.list(url, |page: &mut Page<Metric>| page.next_link.take()).try_collect::<Vec<_>>().await?;
    let metrics = pages.into_iter().flat_map(|page| page.value).filter_map(|metric| Some((metric.name.value?.to_ascii_lowercase(), (metric.current_value, metric.limit)))).collect::<BTreeMap<_, _>>();
    let scope = QuotaScope { account: subscription.id.to_ascii_lowercase(), region: Some(region) };
    let family = family.unwrap_or("the VM family").to_ascii_lowercase();
    let demands = [("virtualmachines", Some(1)), ("cores", cores), (&family, cores)];
    let quotas = demands.into_iter().map(|(name, required)| {
        let (used, limit) = metrics.get(name).copied().unwrap_or_default();
        Quota { scope: scope.clone(), name: name.to_owned(), used, limit, required: required.map(u64::from), observed: None }.complete(PROVIDER)
    });
    Ok(quotas.collect())
}
