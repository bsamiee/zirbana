use std::collections::BTreeMap;

use futures::{TryStreamExt, stream};
use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::azure::{COMPUTE_API, Client, Page, resource_url};
use zirbana_accounts::http::gather;

use super::{Quota, QuotaScope};
use crate::offers::azure::Capability;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Metric {
    name: Option<Capability>,
    current_value: Option<u64>,
    limit: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(client: &Client, subscription: &str, region: &str) -> (BTreeMap<String, Metric>, Option<ProviderError>) {
    match resource_url(subscription, &["providers", "Microsoft.Compute", "locations", &region.to_ascii_lowercase(), "usages"], COMPUTE_API) {
        Ok(url) => {
            let pages = client.list(url, |page: &mut Page<Metric>| page.next_link.take());
            let (metrics, failure) = gather(pages.map_ok(|page| stream::iter(page.value.into_iter().map(Ok))).try_flatten()).await;
            (metrics.into_iter().filter_map(|metric| Some((metric.name.as_ref()?.value.as_ref()?.to_ascii_lowercase(), metric))).collect(), failure)
        }
        Err(error) => (BTreeMap::new(), Some(error)),
    }
}

pub(crate) fn quotas(
    (metrics, failure): (BTreeMap<String, Metric>, Option<ProviderError>),
    (subscription, region): (&str, &str),
    family: Option<&str>,
    cores: Option<u32>,
) -> (Vec<Quota>, Vec<String>) {
    let scope = QuotaScope { account: subscription.to_ascii_lowercase(), region: Some(region.to_ascii_lowercase()) };
    let family = family.filter(|family| !family.is_empty()).map(str::to_ascii_lowercase);
    let required = [Some(("virtualmachines", Some(1))), Some(("cores", cores)), family.as_deref().map(|family| (family, cores))].into_iter().flatten().map(|(name, required)| {
        let metric = metrics.get(name).and_then(|metric| metric.current_value.zip(metric.limit)).zip(required);
        let quota = metric.map(|((used, limit), count)| Quota { scope: scope.clone(), name: name.to_owned(), used, limit, required: count.into(), observed: None });
        quota.ok_or_else(|| format!("Azure did not report usable {name} capacity"))
    });
    let (quotas, missing): (Vec<_>, Vec<_>) = required.partition_result();
    let unknown = family.is_none().then(|| "Azure did not report the VM family".to_owned());
    (quotas, missing.into_iter().chain(unknown).chain(failure.map(|error| error.to_string())).collect())
}
