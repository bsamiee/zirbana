use std::collections::BTreeMap;

use async_trait::async_trait;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, ProviderError, Refusal, Scope};

use crate::addresses::AddressFamily;
use crate::disks;
use crate::machines::Size;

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
    async fn quotas(&self, order: Order<'_>, _: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        Err(self.provider().refuse(order, Refusal::Unsupported("the provider reports no account quota")))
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
    #[display("an address")]
    Address(AddressFamily<'input>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{name} ({scope}) {used}/{limit} in use{}, {required} required", observed.map_or_default(|at| format!(" at {at}")))]
pub struct Quota {
    pub scope: QuotaScope,
    pub name: String,
    pub used: u64,
    pub limit: u64,
    pub required: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Timestamp>,
    #[serde(default)]
    pub counts_reservations: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[display("{provider} {account}{}", region.as_ref().map_or_default(|region| format!("/{region}")))]
pub struct QuotaScope {
    pub provider: Provider,
    pub account: String,
    pub region: Option<String>,
}

impl QuotaScope {
    pub fn quota(&self, name: &str, used: Option<u64>, limit: Option<u64>, required: Option<u64>) -> Result<Quota, ProviderError> {
        let unread = || {
            let [usage, ceiling, demand] = [used, limit, required].map(|count| count.map_or_else(|| "unreported".to_owned(), |count| count.to_string()));
            ProviderError::sdk(self.provider, "read a quota")(format!("{name} ({self}) has usage {usage}, limit {ceiling} and demand {demand}"))
        };
        let (used, limit, required) = (used.ok_or_else(unread)?, limit.ok_or_else(unread)?, required.ok_or_else(unread)?);
        Ok(Quota { scope: self.clone(), name: name.to_owned(), used, limit, required, observed: None, counts_reservations: false })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, derive_more::Display)]
#[display("reservation {id} ({account}) has {available} available in {zone} at {observed}")]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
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
    let fewest_first = orders.into_iter().sorted_by_key(|(_, _, reservations)| reservations.len());
    let charged = fewest_first.scan(BTreeMap::<_, u32>::new(), |taken, (id, quotas, reservations)| {
        let mut slots = reservations.iter().map(|held| ((&held.account, &held.zone, &held.id), held.available));
        let slot = slots.find_map(|(slot, available)| (taken.get(&slot).copied().unwrap_or_default() < available).then_some(slot));
        slot.into_iter().for_each(|slot| *taken.entry(slot).or_default() += 1);
        Some(quotas.iter().filter(move |quota| slot.is_none() || !quota.counts_reservations).map(move |quota| (id.clone(), quota)))
    });
    let charged = charged.flatten().sorted_by_key(|(_, quota)| (&quota.scope, &quota.name)).collect_vec();
    let totals = charged.chunk_by(|(_, left), (_, right)| (&left.scope, &left.name) == (&right.scope, &right.name)).filter_map(|readings| {
        let (_, Quota { scope, name, .. }) = readings.first()?;
        Some(Charge {
            scope,
            name,
            remaining: readings.iter().map(|(_, quota)| quota.limit.saturating_sub(quota.used)).min()?,
            is_steady: readings.iter().map(|(_, quota)| (quota.limit, quota.used)).all_equal(),
            required: readings.iter().map(|(id, quota)| (id.clone(), quota.required)).collect(),
        })
    });
    totals.collect()
}
