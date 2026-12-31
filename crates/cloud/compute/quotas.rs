use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
use zirbana_accounts::ProviderError;
use zirbana_accounts::quotas::{Quota, QuotaScope};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READINGS]

#[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
pub(crate) struct Usage {
    pub(crate) scope: QuotaScope,
    pub(crate) limits: Vec<Limit>,
    pub(crate) observed: Timestamp,
}

#[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
pub(crate) struct Limit {
    pub(crate) name: String,
    pub(crate) used: Option<u64>,
    pub(crate) most: Option<u64>,
}

#[cfg(any(feature = "azure", feature = "google", feature = "incus"))]
impl Usage {
    pub(crate) fn find(&self, name: &str, required: Option<u64>) -> Option<Result<Quota, ProviderError>> {
        let Limit { name, used, most } = self.limits.iter().find(|limit| limit.name.eq_ignore_ascii_case(name))?;
        Some(self.scope.quota(name, *used, *most, required, self.observed))
    }

    #[cfg(any(feature = "azure", feature = "google"))]
    pub(crate) fn quota(&self, name: &str, required: Option<u64>) -> Result<Quota, ProviderError> {
        self.find(name, required).unwrap_or_else(|| self.scope.quota(name, None, None, required, self.observed))
    }
}

// --- [RESERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[display("reservation {id} ({account}) has {available} available in {zone} at {observed}")]
pub struct Reservation {
    pub id: String,
    pub account: String,
    pub zone: String,
    pub available: u32,
    #[schemars(with = "String")]
    pub observed: Timestamp,
}

// --- [DEMANDS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaDemand<'reading, Id> {
    pub scope: &'reading QuotaScope,
    pub name: &'reading str,
    pub remaining: u64,
    pub is_steady: bool,
    pub required: BTreeMap<Id, u64>,
    pub slots: Vec<Slots<Id>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slots<Id> {
    pub orders: BTreeSet<Id>,
    pub available: u64,
    pub units: u64,
}

impl<Id: Ord> QuotaDemand<'_, Id> {
    pub fn units(&self, is_ordered: impl Fn(&Id) -> bool) -> u64 {
        let required = self.required.iter().filter(|(order, _)| is_ordered(order)).map(|(_, units)| units).sum::<u64>();
        let reserved = self.slots.iter().map(|slots| slots.units * slots.available.min(slots.orders.iter().filter(|order| is_ordered(order)).count() as u64)).sum();
        required.saturating_sub(reserved)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn demands<'reading, Id: Ord + Clone>(orders: impl IntoIterator<Item = (Id, &'reading [Quota], &'reading [Reservation])>) -> Vec<QuotaDemand<'reading, Id>> {
    let readings = orders.into_iter().flat_map(|(id, quotas, reservations)| quotas.iter().map(move |quota| (id.clone(), quota, reservations)));
    let readings = readings.sorted_by_key(|(_, quota, _)| (&quota.scope, &quota.name)).collect_vec();
    readings
        .chunk_by(|(_, left, _), (_, right, _)| (&left.scope, &left.name) == (&right.scope, &right.name))
        .filter_map(|readings| {
            let (_, Quota { scope, name, .. }, _) = readings.first()?;
            Some(QuotaDemand {
                scope,
                name,
                remaining: readings.iter().map(|(_, quota, _)| quota.remaining()).min()?,
                is_steady: readings.iter().map(|(_, quota, _)| (quota.limit, quota.used)).all_equal(),
                required: readings.iter().map(|(id, quota, _)| (id.clone(), quota.required)).collect(),
                slots: slots(readings),
            })
        })
        .collect()
}

fn slots<Id: Ord + Clone>(readings: &[(Id, &Quota, &[Reservation])]) -> Vec<Slots<Id>> {
    let reservable = readings.iter().filter(|(_, quota, _)| quota.counts_reservations);
    let fitting = reservable.filter_map(|(id, quota, reservations)| Some((reservations.iter().map(|slots| (&slots.account, &slots.zone, &slots.id)).min()?, (id, quota.required, *reservations))));
    let shared = fitting.sorted_by_key(|(first, _)| *first).chunk_by(|(first, _)| *first);
    let slots = shared.into_iter().filter_map(|(_, orders)| {
        let orders = orders.map(|(_, order)| order).collect_vec();
        Some(Slots {
            orders: orders.iter().map(|(id, ..)| (*id).clone()).collect(),
            available: orders.iter().map(|(.., reservations)| reservations.iter().map(|slots| u64::from(slots.available)).sum::<u64>()).min()?,
            units: orders.iter().map(|(_, units, _)| *units).min()?,
        })
    });
    slots.filter(|slots| slots.available > 0).collect()
}
