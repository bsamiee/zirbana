use async_trait::async_trait;
use futures::future;
use jiff::Timestamp;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Scope};

use super::{Allowance, Quota, QuotaScope};
use crate::machines::Size;
use crate::machines::digitalocean::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Deserialize)]
struct Limit {
    resource: String,
    #[serde(rename = "limit")]
    #[serde_as(as = "PickFirst<(_, DisplayFromStr)>")]
    maximum: u64,
}

#[derive(Deserialize)]
struct Counted {
    meta: Total,
}

#[derive(Deserialize)]
struct Total {
    total: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Team {
    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (kind, resource) = if size.name(PROVIDER)?.starts_with("gpu-") { ("gpus", "droplet_gpu_count") } else { ("droplets", "droplet_count") };
        let limits = self.client.list::<Limit>(["account", "resource_limits"], [("resources", resource)]);
        let query = [("type", kind), ("per_page", "1")];
        let (account, limits, droplets) = future::join3(self.account(), limits, self.client.get::<Counted>(["droplets"], &query)).await;
        let scope = QuotaScope { account: account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, resource))?, region: None };
        let limit = limits?.into_iter().find(|row| row.resource == resource).map(|row| row.maximum);
        let used = Some(droplets?.meta.total);
        Ok(vec![Quota { scope, name: resource.to_owned(), used, limit, required: Some(1), observed: None }.complete(PROVIDER)])
    }
}
