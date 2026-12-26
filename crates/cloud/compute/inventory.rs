use core::{fmt, num::NonZero};

use async_trait::async_trait;
use futures::future::{OptionFuture, join, join3};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::{Declaration, Observation, ProviderError, Records, Resource, Supplier, Survey, is_same};

use crate::addresses::{self, Address};
use crate::disks::{self, Attachment, Disk, Image, Placement, Snapshot};
use crate::{machines::Machine, offers::Catalog};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Suppliers<'account> {
    pub machines: &'account dyn Supplier<Machine>,
    pub disks: Option<&'account dyn Supplier<Disk>> = None,
    pub snapshots: Option<&'account dyn Supplier<Snapshot>> = None,
    pub images: Option<&'account dyn Supplier<Image>> = None,
    pub addresses: Option<&'account dyn Supplier<Address>> = None,
}

#[async_trait]
pub trait Compute: Catalog {
    fn suppliers(&self) -> Suppliers<'_>;

    async fn user(&self, _: &Observation<Machine>, _: &str) -> Result<Option<String>, ProviderError> { Ok(None) }
}

#[derive(Debug, Clone, Default)]
pub struct Declared<'input> {
    pub machines: Vec<Declaration<'input, Machine>>,
    pub disks: Vec<(AttachmentDeclaration<'input>, Option<NonZero<u64>>)>,
    pub snapshots: Vec<Declaration<'input, Snapshot>>,
    pub images: Vec<Declaration<'input, Image>>,
    pub addresses: Vec<AttachmentDeclaration<'input>>,
}

#[derive(Debug, Clone, Copy)]
pub struct AttachmentDeclaration<'input> {
    pub id: &'input str,
    pub attachment: Option<&'input Attachment> = None,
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
    pub async fn survey<'input>(&self, records: &Records, declared: &Declared<'input>) -> Inventory {
        let (suppliers, provider) = (self.suppliers(), self.provider());
        let attachments = async {
            let machines = suppliers.machines.survey(records, &declared.machines).await;
            let place = |attachment: Option<&'input Attachment>| {
                let held = attachment?;
                let machine = machines.resources.iter().map(|machine| &machine.found).find(|machine| is_same(provider, &machine.identity.id, &held.machine));
                let unread = || provider.refuse(&held.machine, "the survey read no such machine, so what attaches to it is not compared");
                Some(machine.map(|machine| Placement { machine, interface: held.interface.as_deref() }).ok_or_else(unread))
            };
            let disks = declared.disks.iter().map(|(wanted, bytes)| {
                let attached = place(wanted.attachment).map(|place| place.map(disks::Change::Attach));
                (wanted.id, bytes.map(disks::Change::Grow).map(Ok).into_iter().chain(attached).collect())
            });
            let addresses = declared.addresses.iter().map(|wanted| (wanted.id, place(wanted.attachment).map(|place| place.map(addresses::Change::Assign)).into_iter().collect()));
            let (disks, addresses) = join(survey_attachments(suppliers.disks, records, disks), survey_attachments(suppliers.addresses, records, addresses)).await;
            (machines, disks, addresses)
        };
        let snapshots = OptionFuture::from(suppliers.snapshots.map(|supplier| supplier.survey(records, &declared.snapshots)));
        let images = OptionFuture::from(suppliers.images.map(|supplier| supplier.survey(records, &declared.images)));
        let ((machines, disks, addresses), snapshots, images) = join3(attachments, snapshots, images).await;
        Inventory { machines, disks, snapshots, images, addresses }
    }
}

async fn survey_attachments<'input, T: Resource>(
    supplier: Option<&dyn Supplier<T>>,
    records: &Records,
    wanted: impl IntoIterator<Item = (&'input str, Vec<Result<T::Change<'input>, ProviderError>>)>,
) -> Option<Survey<T>>
where
    T::Change<'input>: Copy + Into<&'static str>,
{
    let supplier = supplier?;
    let resolved = wanted.into_iter().map(|(id, changes)| {
        let (changes, unplaced): (Vec<_>, Vec<_>) = changes.into_iter().partition_result();
        (Declaration { id, changes }, unplaced)
    });
    let (declared, unplaced): (Vec<_>, Vec<_>) = resolved.unzip();
    let survey = supplier.survey(records, &declared).await;
    Some(Survey { failures: survey.failures.into_iter().chain(unplaced.into_iter().flatten()).collect(), ..survey })
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! suppliers {
    ($($feature:literal $account:path { $($kind:ident),* } $([$user:path])?)+) => {$(
        #[cfg(feature = $feature)]
        #[async_trait]
        impl Compute for $account {
            fn suppliers(&self) -> Suppliers<'_> { Suppliers { machines: self, $($kind: Some(self),)* .. } }

            $(async fn user(&self, machine: &Observation<Machine>, public_key: &str) -> Result<Option<String>, ProviderError> { $user(self, machine, public_key).await })?
        }
    )+};
}

suppliers! {
    "aws" zirbana_accounts::aws::Account { disks, snapshots, images, addresses }
    "azure" zirbana_accounts::azure::Subscription { disks, snapshots, images, addresses }
    "digitalocean" zirbana_accounts::digitalocean::Team { disks, snapshots, images, addresses }
    "google" zirbana_accounts::google::Project { disks, snapshots, images, addresses } [crate::machines::google::user]
    "hostinger" crate::machines::hostinger::Account {}
    "incus" zirbana_accounts::incus::Project { disks, snapshots, images }
}
