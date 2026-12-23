use futures::future;
use serde::Deserialize;
use serde_with::{DisplayFromStr, PickFirst, serde_as};
use zirbana_accounts::digitalocean::Client;

use super::{Quota, QuotaScope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Limits {
    #[serde(rename = "resource_limits")]
    resources: Vec<Limit>,
}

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

pub(crate) async fn read(client: &Client, team: Option<&str>, kind: &str, resource: &str) -> (Option<Quota>, Vec<String>) {
    let limits = client.list(["account", "resource_limits"], [("resources", resource)], |page: Limits| page.resources);
    let query = [("type", kind), ("per_page", "1")];
    let (limits, droplets) = future::join(limits, client.get::<Count>(["droplets"], &query)).await;
    let limit = limits.as_ref().ok().into_iter().flatten().find(|row| row.resource == resource).map(|row| row.maximum);
    let used = droplets.as_ref().ok().map(|count| count.meta.total);
    let partial = match (limit, used) {
        (Some(limit), None) => Some(format!("The {resource} limit is {limit}, usage unreported")),
        (None, Some(used)) => Some(format!("The {resource} usage is {used}, limit unreported")),
        (None, None) => Some(format!("Neither limit nor usage was reported for {resource}")),
        (Some(_), Some(_)) => None,
    };
    let unknown = team.is_none().then(|| format!("DigitalOcean did not identify the account that owns {resource}"));
    let quota = team.zip(limit).zip(used).map(|((team, limit), used)| Quota { scope: QuotaScope { account: team.to_owned(), region: None }, name: resource.to_owned(), used, limit, required: 1 });
    (quota, [limits.err(), droplets.err()].into_iter().flatten().map(|error| error.to_string()).chain(partial).chain(unknown).collect())
}
