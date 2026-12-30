use core::future::ready;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use bytesize::GIB;
use futures::{StreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use crate::addresses::AddressFamily;
use crate::hardware::DiskKind;
use crate::machines::{BootDisk, Launch, NetworkAttachment, Request, Size};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub(crate) mod aws;
#[cfg(feature = "azure")]
pub(crate) mod azure;
#[cfg(feature = "digitalocean")]
mod digitalocean;
#[cfg(feature = "google")]
pub(crate) mod google;
#[cfg(feature = "incus")]
pub(crate) mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

#[async_trait]
pub trait Allowance: Scope {
    fn quotas<'order>(&'order self, order: Order<'order>, _: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        stream::once(ready(Err(self.provider().refuse(order, Refusal::Unsupported("the provider reports no account quota"))))).boxed()
    }

    async fn reservations(&self, _: &MachineOrder<'_>, _: Timestamp) -> Result<Vec<Reservation>, ProviderError> { Ok(Vec::new()) }
}

// --- [ORDERS]

#[derive(Debug, Clone, Copy)]
pub struct MachineOrder<'input> {
    pub size: &'input Size,
    pub boot: BootDisk<'input> = BootDisk { bytes: None, kind: None },
    pub network: Option<&'input NetworkAttachment> = None,
    pub launch: Option<&'input dyn Launch> = None,
}

#[cfg(any(feature = "aws", feature = "azure", feature = "google", feature = "hostinger"))]
impl<'input> MachineOrder<'input> {
    pub(crate) fn launch<Settings: Launch>(&self) -> Option<&'input Settings> { (self.launch? as &dyn core::any::Any).downcast_ref() }
}

impl<'input> From<Request<'input>> for MachineOrder<'input> {
    fn from(Request { size, boot, network, launch, .. }: Request<'input>) -> Self { Self { size, boot, network, launch: Some(launch) } }
}

#[derive(Debug, Clone, Copy, derive_more::Display)]
pub enum Order<'input> {
    #[display("{}", _0.size)]
    Server(&'input MachineOrder<'input>),
    #[display("a disk")]
    Disk(DiskOrder<'input>),
    #[display("a snapshot")]
    Snapshot,
    #[display("an image")]
    Image,
    #[display("a public address")]
    PublicAddress,
    #[display("a reserved address")]
    Address(AddressFamily<'input>),
}

#[derive(Debug, Clone, Copy)]
pub struct DiskOrder<'input> {
    pub bytes: NonZero<u64>,
    pub kind: Option<&'input DiskKind> = None,
    pub current: Option<CurrentDisk<'input>> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CurrentDisk<'input> {
    pub id: &'input str,
    pub bytes: u64,
}

impl DiskOrder<'_> {
    #[must_use]
    pub fn added_bytes(&self) -> u64 { self.bytes.get().saturating_sub(self.current.map_or(0, |disk| disk.bytes)) }

    #[must_use]
    pub fn added_gibibytes(&self) -> u64 { self.bytes.get().div_ceil(GIB).saturating_sub(self.current.map_or(0, |disk| disk.bytes.div_ceil(GIB))) }
}

// --- [RESERVATIONS]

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

// --- [CHARGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Charge<'reading, Id> {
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

impl<Id: Ord> Charge<'_, Id> {
    #[must_use]
    pub fn units(&self, is_ordered: impl Fn(&Id) -> bool) -> u64 {
        let required = self.required.iter().filter(|(order, _)| is_ordered(order)).map(|(_, units)| units).sum::<u64>();
        let reserved = self.slots.iter().map(|slots| slots.units * slots.available.min(slots.orders.iter().filter(|order| is_ordered(order)).count() as u64)).sum();
        required.saturating_sub(reserved)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn charges<'reading, Id: Ord + Clone>(orders: impl IntoIterator<Item = (Id, &'reading [Quota], &'reading [Reservation])>) -> Vec<Charge<'reading, Id>> {
    let readings = orders.into_iter().flat_map(|(id, quotas, reservations)| quotas.iter().map(move |quota| (id.clone(), quota, reservations)));
    let readings = readings.sorted_by_key(|(_, quota, _)| (&quota.scope, &quota.name)).collect_vec();
    readings
        .chunk_by(|(_, left, _), (_, right, _)| (&left.scope, &left.name) == (&right.scope, &right.name))
        .filter_map(|readings| {
            let (_, Quota { scope, name, .. }, _) = readings.first()?;
            Some(Charge {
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
