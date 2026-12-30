use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, TryFutureExt, stream, stream::BoxStream};
use jiff::Timestamp;
use serde::Deserialize;
use zirbana_accounts::incus::{Client, Project};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, Order};
use crate::machines::incus::PROVIDER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct ProjectResource {
    limit: i64,
    usage: u64,
}

impl ProjectResource {
    pub(crate) const fn is_limited(&self) -> bool { self.limit >= 0 }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Project {
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let pool = self.pool.as_ref().map(|pool| format!("disk.{pool}"));
            let counts = match order {
                Order::Server(machine) => {
                    let (cpus, memory_bytes) = machine.size.limits(PROVIDER)?;
                    vec![("instances", Some(1)), ("virtual-machines", Some(1)), ("cpu", cpus.map(|count| count.get().into())), ("memory", memory_bytes.map(NonZero::get))]
                }
                Order::Disk(disk) => iter::once("disk").chain(pool.as_deref()).map(|name| (name, Some(disk.added_bytes()))).collect(),
                Order::Snapshot | Order::Image | Order::PublicAddress | Order::Address(_) => return Ok(Vec::new()),
            };
            let project = self.client.project();
            let usage = usage(&self.client).await?.ok_or_else(|| PROVIDER.refuse(project, Refusal::Absent))?;
            let scope = QuotaScope { provider: PROVIDER, account: self.account().await?.ok_or_else(|| ProviderError::incomplete(PROVIDER, project))?, region: None };
            let limited = counts.into_iter().filter_map(|(name, required)| {
                let resource = usage.get(name)?;
                Some(scope.quota(name, Some(resource.usage), Some(resource.limit.try_into().ok()?), required, at))
            });
            Ok::<_, ProviderError>(limited.collect())
        };
        read.map_ok(stream::iter::<Vec<_>>).try_flatten_stream().boxed()
    }
}

pub(crate) async fn usage(client: &Client) -> Result<Option<BTreeMap<String, ProjectResource>>, ProviderError> {
    #[derive(Deserialize)]
    struct State {
        resources: BTreeMap<String, ProjectResource>,
    }
    client.find::<State>(&["projects", client.project(), "state"], &[]).await.map(|state| state.map(|state| state.resources))
}
