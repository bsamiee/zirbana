use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::incus::{Client, Project};
use zirbana_accounts::{ProviderError, Refusal};

use super::{Allowance, Order, Quota, QuotaScope};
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
    async fn quotas(&self, order: Order<'_>, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (counts, disk_bytes) = match order {
            Order::Machine(size) => {
                let (cpus, memory_bytes) = size.limits(PROVIDER)?;
                (vec![("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", cpus.map(|count| count.get().into())), ("memory", memory_bytes.map(NonZero::get))], None)
            }
            Order::Disk(disk) => (Vec::new(), Some(disk.bytes.get())),
            Order::Snapshot | Order::Address(_) => return Ok(Vec::new()),
        };
        let project = self.client.project();
        let usage = usage(&self.client).await?.ok_or_else(|| PROVIDER.refuse(project, Refusal::Absent))?;
        let pool = self.pool.as_ref().map(|pool| format!("disk.{pool}"));
        let disks = iter::once("disk").chain(pool.as_deref()).map(|name| (name, disk_bytes));
        let limited = counts.into_iter().chain(disks).filter_map(|(name, required)| {
            let resource = usage.get(name)?;
            let limit = u64::try_from(resource.limit).ok()?;
            let scope = QuotaScope { provider: PROVIDER, account: project.to_owned(), region: None };
            Some(Quota { scope, name: name.to_owned(), used: Some(resource.usage), limit: Some(limit), required, observed: None, counts_reservations: false }.complete())
        });
        Ok(limited.collect())
    }
}
