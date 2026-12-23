use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::azure::{COMPUTE_API, Page, resource_url};

use super::{Quota, QuotaScope};
use crate::machines::azure::{Location, Machines};
use crate::offers::azure::{Capability, rows};

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Usage {
    metrics: Vec<Metric>,
    failure: Option<ProviderError>,
}

impl Usage {
    pub(crate) fn quotas(self, location: &Location, family: Option<&str>, cores: Option<u32>) -> (Vec<Quota>, Vec<String>) {
        let by_name = self.metrics.iter().filter_map(|metric| Some((metric.name.as_ref()?.value.as_ref()?.to_ascii_lowercase(), metric))).collect::<BTreeMap<_, _>>();
        let scope = QuotaScope { account: location.subscription.to_ascii_lowercase(), region: Some(location.region.to_ascii_lowercase()) };
        let family = family.filter(|family| !family.is_empty());
        let required = [Some(("virtualMachines", Some(1))), Some(("cores", cores)), family.map(|family| (family, cores))].into_iter().flatten().filter_map(|(name, required)| {
            let name = name.to_ascii_lowercase();
            let missing = || format!("Azure did not report usable {name} capacity");
            match by_name.get(&name) {
                Some(metric) => Some(match (metric.current_value, metric.limit, required) {
                    (Some(used), Some(limit), Some(count)) => Ok(Quota { scope: scope.clone(), name: name.clone(), used, limit, required: u64::from(count) }),
                    _ => Err(missing()),
                }),
                None => self.failure.is_none().then(|| Err(missing())),
            }
        });
        let (quotas, missing): (Vec<_>, Vec<_>) = required.partition_result();
        let warnings = missing.into_iter().chain(family.is_none().then(|| "Azure did not report the VM family".to_owned())).chain(self.failure.as_ref().map(ToString::to_string)).collect();
        (quotas, warnings)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metric {
    name: Option<Capability>,
    current_value: Option<u64>,
    limit: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(machines: &Machines) -> Usage {
    let region = machines.location.region.to_ascii_lowercase();
    match resource_url(&machines.location.subscription, &["providers", "Microsoft.Compute", "locations", &region, "usages"], COMPUTE_API) {
        Ok(url) => {
            let (metrics, failure) = rows(machines.client.list(url, |page: &mut Page<Metric>| page.next_link.take()), |page| page.value).await;
            Usage { metrics, failure }
        }
        Err(error) => Usage { metrics: Vec::new(), failure: Some(error) },
    }
}
