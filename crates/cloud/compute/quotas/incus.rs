use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use serde::Deserialize;
use zirbana_accounts::ProviderError;
use zirbana_accounts::incus::Client;

use super::{Quota, QuotaScope};
use crate::machines::incus::Limits;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ProjectResource {
    limit: i64,
    usage: u64,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn usage(client: &Client) -> Result<Option<BTreeMap<String, ProjectResource>>, ProviderError> {
    #[derive(Deserialize)]
    struct State {
        resources: BTreeMap<String, ProjectResource>,
    }
    client.find::<State>(&["projects", client.project(), "state"]).await.map(|found| found.map(|state| state.value.resources))
}

pub(crate) fn read(project: &str, usage: &BTreeMap<String, ProjectResource>, limits: Limits) -> (Vec<Quota>, Vec<String>) {
    [("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", limits.cpus.map(NonZero::<u64>::from).map(NonZero::get)), ("memory", limits.memory_bytes.map(NonZero::get))]
        .into_iter()
        .filter_map(|(name, required)| {
            let resource = usage.get(name)?;
            let limit = u64::try_from(resource.limit).ok()?;
            Some(match required {
                Some(required) => Ok(Quota { scope: QuotaScope { account: project.to_owned(), region: None }, name: name.to_owned(), used: resource.usage, limit, required }),
                None => Err(format!("project {name} limit is {}/{limit}, but the machine omits its {name} request", resource.usage)),
            })
        })
        .partition_result()
}
