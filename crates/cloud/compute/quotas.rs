use core::fmt;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Quota<Count = u64> {
    pub scope: QuotaScope,
    pub name: String,
    pub used: Count,
    pub limit: Count,
    pub required: Count,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed: Option<Timestamp>,
    #[serde(default)]
    pub counts_reservations: bool,
}

impl Quota<Option<u64>> {
    pub fn complete(self) -> Result<Quota, ProviderError> {
        let Self { scope, name, used, limit, required, observed, counts_reservations } = self;
        match (used, limit, required) {
            (Some(used), Some(limit), Some(required)) => Ok(Quota { scope, name, used, limit, required, observed, counts_reservations }),
            _ => {
                let count = |held: Option<u64>| held.map_or_else(|| "unreported".to_owned(), |count| count.to_string());
                let evidence = format!("{name} ({scope}) has usage {}, limit {} and demand {}", count(used), count(limit), count(required));
                Err(ProviderError::sdk(scope.provider, "read a quota")(evidence))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuotaScope {
    pub provider: Provider,
    pub account: String,
    pub region: Option<String>,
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

impl fmt::Display for Quota {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} ({}) {}/{} in use", self.name, self.scope, self.used, self.limit)?;
        self.observed.iter().try_for_each(|at| write!(formatter, " at {at}"))?;
        write!(formatter, ", {} required", self.required)
    }
}

impl fmt::Display for QuotaScope {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} {}", self.provider, self.account)?;
        self.region.iter().try_for_each(|region| write!(formatter, "/{region}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn charges<'reading, Id: Ord + Clone>(orders: impl IntoIterator<Item = (Id, &'reading [Quota], &'reading [Reservation])>) -> Vec<Charge<'reading, Id>> {
    let fewest_first = orders.into_iter().sorted_by_key(|(_, _, reservations)| reservations.len());
    let charged = fewest_first.scan(BTreeMap::<_, u32>::new(), |taken, (id, quotas, reservations)| {
        let mut slots = reservations.iter().map(|held| ((&held.account, &held.zone, &held.id), held.available));
        let slot = slots.find_map(|(slot, available)| (taken.get(&slot).copied().unwrap_or_default() < available).then_some(slot));
        slot.into_iter().for_each(|slot| *taken.entry(slot).or_default() += 1);
        let charged = quotas.iter().filter(move |quota| slot.is_none() || !quota.counts_reservations);
        Some(charged.map(move |quota| ((&quota.scope, quota.name.as_str()), (id.clone(), quota))))
    });
    let readings = charged.flatten().fold(BTreeMap::<_, Vec<_>>::new(), |mut readings, (quota, reading)| {
        readings.entry(quota).or_default().push(reading);
        readings
    });
    let totals = readings.into_iter().map(|((scope, name), readings)| Charge {
        scope,
        name,
        remaining: readings.iter().map(|(_, quota)| quota.limit.saturating_sub(quota.used)).min().unwrap_or_default(),
        is_steady: readings.iter().map(|(_, quota)| (quota.limit, quota.used)).all_equal(),
        required: readings.into_iter().map(|(id, quota)| (id, quota.required)).collect(),
    });
    totals.collect()
}
