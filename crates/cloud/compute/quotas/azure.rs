use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::TryStreamExt;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::azure::{COMPUTE_API, Page, Subscription, resource_url};
use zirbana_accounts::{ProviderError, Scope};

use super::{Allowance, Quota, QuotaScope};
use crate::machines::Size;
use crate::machines::azure::PROVIDER;
use crate::offers::azure::{Capability, hardware, sku};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metric {
    name: Capability,
    current_value: Option<u64>,
    limit: Option<u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Subscription {
    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let region = self.region()?.to_ascii_lowercase();
        let sku = sku(&self.client, &self.id, &region, size.name(PROVIDER)?).await?;
        let (_, cores, _) = hardware(&sku, &region, self.location().zone.as_deref());
        let url = resource_url(&self.id, &["providers", "Microsoft.Compute", "locations", &region, "usages"], COMPUTE_API)?;
        let pages = self.client.list(url, |page: &mut Page<Metric>| page.next_link.take()).try_collect::<Vec<_>>().await?;
        let rows = pages.into_iter().flat_map(|page| page.value);
        let metrics = rows.filter_map(|row| Some((row.name.value?.to_ascii_lowercase(), (row.current_value, row.limit)))).collect::<BTreeMap<_, _>>();
        let family = sku.family.as_deref().unwrap_or("the VM family").to_ascii_lowercase();
        let scope = QuotaScope { account: self.id.to_ascii_lowercase(), region: Some(region) };
        let quotas = [("virtualmachines", Some(1)), ("cores", cores), (&family, cores)].map(|(name, required)| {
            let (used, limit) = metrics.get(name).copied().unwrap_or_default();
            Quota { scope: scope.clone(), name: name.to_owned(), used, limit, required: required.map(u64::from), observed: None }.complete(PROVIDER)
        });
        Ok(quotas.into())
    }
}
