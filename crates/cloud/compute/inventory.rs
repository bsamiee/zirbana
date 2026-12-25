use core::fmt;
use core::num::NonZero;

use async_trait::async_trait;
use futures::future::{OptionFuture, join};
use serde::Serialize;
use zirbana_accounts::{Declaration, Observation, Provider, ProviderError, Records, Supplier, Survey, is_same};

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

#[async_trait]
pub trait Compute: Catalog {
    fn stock(&self) -> Stock<'_>;

    async fn user(&self, _: &Observation<Machine>, _: &str) -> Result<Option<String>, ProviderError> { Ok(None) }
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
        let placed = async {
            let machines = stock.machines.survey(records, &declared.machines).await;
            let disks = declared.disks.iter().map(|(wanted, bytes)| {
                let changes = [bytes.map(disks::Change::Grow), wanted.on(&machines, provider).map(disks::Change::Attach)];
                Declaration { id: wanted.id, changes: changes.into_iter().flatten().collect() }
            });
            let addresses = declared.addresses.iter().map(|wanted| Declaration { id: wanted.id, changes: wanted.on(&machines, provider).map(addresses::Change::Assign).into_iter().collect() });
            let (grown, assigned) = (disks.collect::<Vec<_>>(), addresses.collect::<Vec<_>>());
            let surveyed =
                join(OptionFuture::from(stock.disks.map(|supplier| supplier.survey(records, &grown))), OptionFuture::from(stock.addresses.map(|supplier| supplier.survey(records, &assigned))));
            let (volumes, reserved) = surveyed.await;
            let volumes = volumes.map(|held| unplaced(held, declared.disks.iter().map(|(wanted, _)| wanted), &machines, provider));
            let reserved = reserved.map(|held| unplaced(held, &declared.addresses, &machines, provider));
            (machines, volumes, reserved)
        };
        let named = (unchanging(&declared.snapshots), unchanging(&declared.images));
        let taken = join(OptionFuture::from(stock.snapshots.map(|supplier| supplier.survey(records, &named.0))), OptionFuture::from(stock.images.map(|supplier| supplier.survey(records, &named.1))));
        let ((machines, disks, addresses), (snapshots, images)) = join(placed, taken).await;
        Inventory { machines, disks, snapshots, images, addresses }
    }
}

fn unchanging<'input, T>(ids: &[&'input str]) -> Vec<Declaration<'input, T>>
where T: zirbana_accounts::Resource {
    ids.iter().map(|id| Declaration { id, changes: Vec::new() }).collect()
}

fn unplaced<'input, T>(survey: Survey<T>, wanted: impl IntoIterator<Item = &'input Placed<'input>>, machines: &Survey<Machine>, provider: Provider) -> Survey<T> {
    let missing = wanted.into_iter().filter(|wanted| wanted.on(machines, provider).is_none()).filter_map(|wanted| wanted.attachment);
    let failures = missing.map(|held| provider.refuse(&held.machine, "the survey read no such machine, so what attaches to it is not compared"));
    Survey { failures: survey.failures.into_iter().chain(failures).collect(), ..survey }
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! stocked {
    ($($feature:literal $account:path { $($kind:ident),* } $([$user:path])?)+) => {$(
        #[cfg(feature = $feature)]
        #[async_trait]
        impl Compute for $account {
            fn stock(&self) -> Stock<'_> { Stock { machines: self, $($kind: Some(self),)* .. } }

            $(async fn user(&self, machine: &Observation<Machine>, public_key: &str) -> Result<Option<String>, ProviderError> { $user(self, machine, public_key).await })?
        }
    )+};
}

stocked! {
    "aws" zirbana_accounts::aws::Account { disks, snapshots, images, addresses }
    "azure" zirbana_accounts::azure::Subscription { disks, snapshots, images, addresses }
    "digitalocean" zirbana_accounts::digitalocean::Team { disks, snapshots, images, addresses }
    "google" zirbana_accounts::google::Project { disks, snapshots, images, addresses } [crate::machines::google::user]
    "hostinger" crate::machines::hostinger::Account {}
    "incus" zirbana_accounts::incus::Project { disks, snapshots, images }
}
