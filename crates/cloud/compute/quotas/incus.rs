use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::incus::{Client, Project};
use zirbana_accounts::{ProviderError, Refusal};

use super::{Allowance, Quota, QuotaScope};
use crate::machines::Size;
use crate::machines::incus::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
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
    client.find::<State>(&["projects", client.project(), "state"], &[]).await.map(|found| found.map(|state| state.resources))
}

#[async_trait]
impl Allowance for Project {
    async fn quotas(&self, size: &Size, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (cpus, memory_bytes) = size.limits(PROVIDER)?;
        let project = self.client.project();
        let usage = usage(&self.client).await?.ok_or_else(|| PROVIDER.refuse(project, Refusal::Absent))?;
        let pool = self.pool.as_ref().map(|pool| format!("disk.{pool}"));
        let demands = [("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", cpus.map(|count| count.get().into())), ("memory", memory_bytes.map(NonZero::get)), ("disk", None)];
        let limited = demands.into_iter().chain(pool.as_deref().map(|pool| (pool, None))).filter_map(|(name, required)| {
            let resource = usage.get(name)?;
            let limit = u64::try_from(resource.limit).ok()?;
            let scope = QuotaScope { account: project.to_owned(), region: None };
            Some(Quota { scope, name: name.to_owned(), used: Some(resource.usage), limit: Some(limit), required, observed: None }.complete(PROVIDER))
        });
        Ok(limited.collect())
    }
}
