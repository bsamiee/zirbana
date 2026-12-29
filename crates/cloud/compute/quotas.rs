use core::future::ready;
use std::collections::BTreeMap;

use async_trait::async_trait;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};

use crate::{addresses::AddressFamily, disks, machines::Size};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
mod aws;
#[cfg(feature = "azure")]
mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
mod google;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Allowance: Scope {
    fn quotas<'order>(&'order self, order: Order<'order>, _: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        stream::once(ready(Err(self.provider().refuse(order, Refusal::Unsupported("the provider reports no account quota"))))).boxed()
    }

    async fn reservations(&self, _: &Size, _: Timestamp) -> Result<Vec<Reservation>, ProviderError> { Ok(Vec::new()) }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Order<'input> {
    #[display("{_0}")]
    Machine(&'input Size),
    #[display("a disk")]
    Disk(disks::Request<'input>),
    #[display("a snapshot")]
    Snapshot,
    #[display("an image")]
    Image,
    #[display("an address")]
    Address(AddressFamily<'input>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
#[display("{name} ({scope}) {used}/{limit} in use at {observed}, {required} required")]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
    #[schemars(with = "String")]
    pub observed: Timestamp,
    #[serde(default)]
    pub counts_reservations: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("{provider} {account}{}", region.as_ref().map_or_default(|region| format!("/{region}")))]
pub struct QuotaScope {
    pub provider: Provider,
    pub account: String,
    pub region: Option<String>,
}

impl QuotaScope {
    pub fn quota(&self, name: &str, used: Option<u64>, limit: Option<u64>, required: Option<u64>, observed: Timestamp) -> Result<Quota, ProviderError> {
        let (Some(used), Some(limit), Some(required)) = (used, limit, required) else {
            let [usage, ceiling, demand] = [used, limit, required].map(|count| count.map_or_else(|| "unreported".to_owned(), |count| count.to_string()));
            return Err(ProviderError::sdk(self.provider, "read a quota")(format!("{name} ({self}) has usage {usage}, limit {ceiling} and demand {demand}")));
        };
        Ok(Quota { scope: self.clone(), name: name.to_owned(), used, limit, required, observed, counts_reservations: false })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("reservation {id} ({account}) has {available} available in {zone} at {observed}")]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    #[schemars(with = "String")]
    pub observed: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Charge<'reading, Id> {
    pub scope: &'reading QuotaScope,
    pub name: &'reading str,
    pub remaining: u64,
    pub is_steady: bool,
    pub required: BTreeMap<Id, u64>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn charges<'reading, Id: Ord + Clone>(orders: impl IntoIterator<Item = (Id, &'reading [Quota], &'reading [Reservation])>) -> Vec<Charge<'reading, Id>> {
    let constrained_first = orders.into_iter().sorted_by_key(|(_, _, reservations)| reservations.len());
    let charged = constrained_first.scan(BTreeMap::<_, u32>::new(), |assigned, (id, quotas, reservations)| {
        let is_reserved = reservations.iter().any(|reservation| {
            let used = assigned.entry((&reservation.account, &reservation.zone, &reservation.id)).or_default();
            (*used < reservation.available).then(|| *used += 1).is_some()
        });
        Some(quotas.iter().filter(move |quota| !is_reserved || !quota.counts_reservations).map(move |quota| (id.clone(), quota)))
    });
    let charged = charged.flatten().sorted_by_key(|(_, quota)| (&quota.scope, &quota.name)).collect_vec();
    charged
        .chunk_by(|(_, left), (_, right)| (&left.scope, &left.name) == (&right.scope, &right.name))
        .filter_map(|readings| {
            let (_, Quota { scope, name, .. }) = readings.first()?;
            Some(Charge {
                scope,
                name,
                remaining: readings.iter().map(|(_, quota)| quota.limit.saturating_sub(quota.used)).min()?,
                is_steady: readings.iter().map(|(_, quota)| (quota.limit, quota.used)).all_equal(),
                required: readings.iter().map(|(id, quota)| (id.clone(), quota.required)).collect(),
            })
        })
        .collect()
}
