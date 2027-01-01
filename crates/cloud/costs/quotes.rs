use core::fmt;
use core::future::ready;

use futures::FutureExt;
use futures::future::{BoxFuture, join};
use itertools::Itertools;
use zirbana_accounts::ProviderError;
use zirbana_accounts::quotas::{Quota, Reservation};

use crate::prices::Price;
use crate::quotas::{QuotaDemand, Slots};
use crate::{Gap, Partial};

// --- [TYPES] ---------------------------------------------------------------------------

pub struct Quote<'account> {
    pub estimate: BoxFuture<'account, Partial<Price>>,
    pub limits: BoxFuture<'account, Partial<Quota>>,
}

impl<'account> Quote<'account> {
    pub fn new(estimate: impl Future<Output: Into<Partial<Price>>> + Send + 'account, limits: impl Future<Output: Into<Partial<Quota>>> + Send + 'account) -> Self {
        Self { estimate: estimate.map(Into::into).boxed(), limits: limits.map(Into::into).boxed() }
    }

    pub fn unknown(reason: &ProviderError) -> Self {
        let gap = Gap::from(reason);
        Self::new(ready(gap.clone()), ready(gap))
    }

    pub async fn read(self) -> (Partial<Price>, Partial<Quota>) { join(self.estimate, self.limits).await }
}

impl fmt::Debug for Quote<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Quote").finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LIMITS]

impl Partial<Quota> {
    pub fn headroom(&self) -> Option<(u64, &Quota)> { self.items.iter().filter_map(|quota| Some((quota.headroom()?, quota))).min_by_key(|(orders, _)| *orders) }

    pub fn reserved(self, reservations: Result<Vec<Reservation>, ProviderError>) -> Self {
        match reservations {
            Ok(reservations) => Self { items: self.items.into_iter().map(|quota| Quota { reservations: reservations.clone(), ..quota }).collect(), ..self },
            Err(error) => [self, Gap::from(error).into()].into_iter().collect(),
        }
    }
}

impl From<Quota> for Partial<Quota> {
    fn from(quota: Quota) -> Self { Self { items: vec![quota], ..Self::default() } }
}

// --- [DEMAND]

impl<Id: Ord + Clone> QuotaDemand<Id> {
    pub fn of<'reading>(orders: impl IntoIterator<Item = (Id, &'reading [Quota])>) -> Vec<Self> {
        let readings = orders.into_iter().flat_map(|(id, quotas)| quotas.iter().map(move |quota| (id.clone(), quota)));
        let key = |(_, quota): &(Id, &'reading Quota)| (&quota.scope, &quota.name);
        let readings = readings.sorted_by_key(key);
        let demands = readings.as_slice().chunk_by(|left, right| key(left) == key(right)).filter_map(|readings| {
            let (scope, name) = key(readings.first()?);
            Some(Self {
                scope: scope.to_string(),
                name: name.clone(),
                remaining: readings.iter().map(|(_, quota)| quota.remaining()).min()?,
                is_steady: readings.iter().map(|(_, quota)| (quota.limit, quota.used)).all_equal(),
                required: readings.iter().map(|(id, quota)| (id.clone(), quota.required)).collect(),
                slots: Slots::shared(readings),
            })
        });
        demands.collect()
    }
}

impl<Id: Ord + Clone> Slots<Id> {
    fn shared(readings: &[(Id, &Quota)]) -> Vec<Self> {
        let fitting = readings.iter().filter_map(|order| Some((order.1.reservations.iter().map(|slots| (&slots.account, &slots.zone, &slots.id)).min()?, order)));
        let shared = fitting.sorted_by_key(|(first, _)| *first);
        let slots = shared.as_slice().chunk_by(|(left, _), (right, _)| left == right).filter_map(|orders| {
            Some(Self {
                orders: orders.iter().map(|(_, (id, _))| id.clone()).collect(),
                available: orders.iter().map(|(_, (_, quota))| quota.slots()).min()?,
                units: orders.iter().map(|(_, (_, quota))| quota.required).min()?,
            })
        });
        slots.filter(|slots| slots.available > 0).collect()
    }
}
