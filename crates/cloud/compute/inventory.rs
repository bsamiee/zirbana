use core::fmt;
use core::num::NonZero;

use futures::future::{OptionFuture, join4};
use serde::Serialize;
use zirbana_accounts::{Declaration, Provider, ProviderError, Records, Supplier, Survey, is_same};

use crate::addresses::{self, Address};
use crate::disks::{self, Attachment, Disk, Placement, Snapshot};
use crate::images::Image;
use crate::machines::Machine;
use crate::offers::Catalog;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Stock<'account> {
    pub machines: &'account dyn Supplier<Machine>,
    pub disks: Option<&'account dyn Supplier<Disk>> = None,
    pub snapshots: Option<&'account dyn Supplier<Snapshot>> = None,
    pub images: Option<&'account dyn Supplier<Image>> = None,
    pub addresses: Option<&'account dyn Supplier<Address>> = None,
}

pub trait Compute: Catalog {
    fn stock(&self) -> Stock<'_>;
}

#[derive(Debug, Clone, Default)]
pub struct Declared<'input> {
    pub machines: Vec<Declaration<'input, Machine>>,
    pub disks: Vec<(Placed<'input>, Option<NonZero<u64>>)>,
    pub snapshots: Vec<&'input str>,
    pub images: Vec<&'input str>,
    pub addresses: Vec<Placed<'input>>,
}

#[derive(Debug, Clone, Copy)]
pub struct Placed<'input> {
    pub id: &'input str,
    pub attachment: Option<&'input Attachment> = None,
}

impl<'input> Placed<'input> {
    fn on<'place>(&self, machines: &'place Survey<Machine>, provider: Provider) -> Option<Placement<'place>>
    where 'input: 'place {
        let held = self.attachment?;
        let machine = machines.resources.iter().find(|machine| is_same(provider, &machine.found.identity.id, &held.machine))?;
        Some(Placement { machine: &machine.found, interface: held.interface.as_deref() })
    }
}

#[derive(Debug, Serialize)]
pub struct Inventory {
    pub machines: Survey<Machine>,
    pub disks: Option<Survey<Disk>>,
    pub snapshots: Option<Survey<Snapshot>>,
    pub images: Option<Survey<Image>>,
    pub addresses: Option<Survey<Address>>,
}

impl fmt::Display for Inventory {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{}", self.machines.lines("machine"))?;
        self.disks.iter().try_for_each(|held| write!(out, "{}", held.lines("disk")))?;
        self.snapshots.iter().try_for_each(|held| write!(out, "{}", held.lines("snapshot")))?;
        self.images.iter().try_for_each(|held| write!(out, "{}", held.lines("image")))?;
        self.addresses.iter().try_for_each(|held| write!(out, "{}", held.lines("address")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Compute + '_ {
    pub async fn survey(&self, records: &Records, declared: &Declared<'_>) -> Inventory {
        let (stock, provider) = (self.stock(), self.provider());
        let machines = stock.machines.survey(records, &declared.machines).await;
        let unplaced = |wanted: Vec<&Placed<'_>>| {
            let missing = wanted.into_iter().filter(|wanted| wanted.on(&machines, provider).is_none()).filter_map(|wanted| wanted.attachment);
            missing.map(|held| provider.refuse(&held.machine, "the survey read no such machine, so what attaches to it is not compared")).collect::<Vec<_>>()
        };
        let disks = declared
            .disks
            .iter()
            .map(|(wanted, bytes)| Declaration { id: wanted.id, changes: [bytes.map(disks::Change::Grow), wanted.on(&machines, provider).map(disks::Change::Attach)].into_iter().flatten().collect() });
        let addresses = declared.addresses.iter().map(|wanted| Declaration { id: wanted.id, changes: wanted.on(&machines, provider).map(addresses::Change::Assign).into_iter().collect() });
        let (disks, addresses) = (disks.collect::<Vec<_>>(), addresses.collect::<Vec<_>>());
        let (snapshots, images) = (unchanging(&declared.snapshots), unchanging(&declared.images));
        let (disks, snapshots, images, addresses) = join4(
            OptionFuture::from(stock.disks.map(|supplier| supplier.survey(records, &disks))),
            OptionFuture::from(stock.snapshots.map(|supplier| supplier.survey(records, &snapshots))),
            OptionFuture::from(stock.images.map(|supplier| supplier.survey(records, &images))),
            OptionFuture::from(stock.addresses.map(|supplier| supplier.survey(records, &addresses))),
        )
        .await;
        let disks = disks.map(|held| with(held, unplaced(declared.disks.iter().map(|(wanted, _)| wanted).collect())));
        let addresses = addresses.map(|held| with(held, unplaced(declared.addresses.iter().collect())));
        Inventory { machines, disks, snapshots, images, addresses }
    }
}

fn unchanging<'input, T>(ids: &[&'input str]) -> Vec<Declaration<'input, T>>
where T: zirbana_accounts::Resource {
    ids.iter().map(|id| Declaration { id, changes: Vec::new() }).collect()
}

fn with<T>(survey: Survey<T>, unplaced: Vec<ProviderError>) -> Survey<T> { Survey { failures: survey.failures.into_iter().chain(unplaced).collect(), ..survey } }

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! stocked {
    ($($feature:literal $account:path { $($kind:ident),* })+) => {$(
        #[cfg(feature = $feature)]
        impl Compute for $account {
            fn stock(&self) -> Stock<'_> { Stock { machines: self, $($kind: Some(self),)* .. } }
        }
    )+};
}

stocked! {
    "aws" zirbana_accounts::aws::Account { disks, snapshots, images, addresses }
    "azure" zirbana_accounts::azure::Subscription { disks, snapshots, images, addresses }
    "digitalocean" zirbana_accounts::digitalocean::Team { disks, snapshots, images, addresses }
    "google" zirbana_accounts::google::Project { disks, snapshots, images, addresses }
    "hostinger" crate::machines::hostinger::Account {}
    "incus" zirbana_accounts::incus::Project { disks, snapshots, images }
}
