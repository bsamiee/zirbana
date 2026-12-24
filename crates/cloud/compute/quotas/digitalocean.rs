use futures::future;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{ProviderError, Scope};

use super::{Quota, QuotaScope};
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
struct Count {
    meta: Total,
}

#[derive(Deserialize)]
struct Total {
    total: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn read(team: &Team, kind: &str, resource: &str) -> Result<Quota, ProviderError> {
    let limits = team.client.list::<Limit>(["account", "resource_limits"], [("resources", resource)]);
    let query = [("type", kind), ("per_page", "1")];
    let (account, limits, droplets) = future::join3(team.account(), limits, team.client.get::<Count>(["droplets"], &query)).await;
    let scope = QuotaScope { account: account?.ok_or_else(|| ProviderError::incomplete(PROVIDER, resource))?, region: None };
    let limit = limits?.into_iter().find(|row| row.resource == resource).map(|row| row.maximum);
    Quota { scope, name: resource.to_owned(), used: Some(droplets?.meta.total), limit, required: Some(1), observed: None }.complete(PROVIDER)
}
