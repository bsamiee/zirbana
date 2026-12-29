use core::{fmt, num::NonZero};

use async_trait::async_trait;
use futures::future::{OptionFuture, join, join3};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::{Declaration, Fixed, Observation, ProviderError, Records, Resource, Supplier, Survey, is_same};

use crate::addresses::{self, Address};
use crate::disks::{self, Attachment, Disk, Image, Placement, Snapshot};
use crate::machines::{self, Machine};
use crate::offers::Catalog;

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

    async fn key_authority(&self, _: &Observation<Machine>, _: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { Ok(KeyAuthority::Guest) }

    async fn place_key(&self, machine: &Observation<Machine>, _: LoginKey<'_>, _: bool) -> Result<(), ProviderError> {
        Err(self.provider().refuse(&machine.identity.id, "no supplier operation manages this machine's SSH login keys"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAuthority {
    Guest,
    Machine,
    Shared,
}

#[derive(Debug, Clone, Copy)]
pub struct LoginKey<'key> {
    pub user: &'key str,
    pub public: &'key str,
}

#[derive(Debug, Clone, Default)]
pub struct Declared<'input> {
    pub machines: Vec<Declaration<'input, machines::Change<'input>>>,
    pub disks: Vec<(AttachmentDeclaration<'input>, Option<NonZero<u64>>)>,
    pub snapshots: Vec<Declaration<'input, Fixed>>,
    pub images: Vec<Declaration<'input, Fixed>>,
    pub addresses: Vec<AttachmentDeclaration<'input>>,
}

#[derive(Debug, Clone, Copy)]
pub struct AttachmentDeclaration<'input> {
    pub id: &'input str,
    pub attachment: Option<&'input Attachment> = None,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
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
        self.disks.iter().try_for_each(|survey| write!(out, "{}", survey.lines("disk")))?;
        self.snapshots.iter().try_for_each(|survey| write!(out, "{}", survey.lines("snapshot")))?;
        self.images.iter().try_for_each(|survey| write!(out, "{}", survey.lines("image")))?;
        self.addresses.iter().try_for_each(|survey| write!(out, "{}", survey.lines("address")))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Compute + '_ {
    pub async fn survey<'input>(&self, records: &Records, declared: &Declared<'input>) -> Inventory {
        let (suppliers, provider) = (self.suppliers(), self.provider());
        let attachments = async {
            let machines = suppliers.machines.survey(records, &declared.machines).await;
            let place = |attachment: Option<&'input Attachment>| {
                let attachment = attachment?;
                let matches = machines
                    .resources
                    .iter()
                    .filter(|machine| is_same(provider, &machine.found.identity.id, &attachment.machine) || machine.requested.as_deref().is_some_and(|id| is_same(provider, id, &attachment.machine)));
                let unread = || provider.refuse(&attachment.machine, "the survey read no such machine, so what attaches to it is not compared");
                Some(
                    provider
                        .unique(&attachment.machine, matches)
                        .and_then(|machine| machine.ok_or_else(unread))
                        .map(|machine| Placement { machine: &machine.found, interface: attachment.interface.as_deref() }),
                )
            };
            let disks = declared.disks.iter().map(|(declaration, bytes)| {
                let attach = place(declaration.attachment).map(|place| place.map(disks::Change::Attach));
                (declaration.id, bytes.map(disks::Change::Grow).map(Ok).into_iter().chain(attach).collect())
            });
            let addresses = declared.addresses.iter().map(|declaration| (declaration.id, place(declaration.attachment).map(|place| place.map(addresses::Change::Assign)).into_iter().collect()));
            let (disks, addresses) = join(survey_attachments(suppliers.disks, records, disks), survey_attachments(suppliers.addresses, records, addresses)).await;
            (machines, disks, addresses)
        };
        let snapshots = OptionFuture::from(suppliers.snapshots.map(|supplier| supplier.survey(records, &declared.snapshots)));
        let images = OptionFuture::from(suppliers.images.map(|supplier| supplier.survey(records, &declared.images)));
        let ((machines, disks, addresses), snapshots, images) = join3(attachments, snapshots, images).await;
        Inventory { machines, disks, snapshots, images, addresses }
    }
}

fn survey_attachments<'input, T, C>(
    supplier: Option<&'input dyn Supplier<T>>,
    records: &'input Records,
    declarations: impl IntoIterator<Item = (&'input str, Vec<Result<C, ProviderError>>)>,
) -> impl Future<Output = Option<Survey<T>>> + Send
where
    T: Resource<Change<'input> = C>,
    C: Copy + Into<&'static str> + Send + Sync,
{
    OptionFuture::from(supplier.map(|supplier| {
        let resolved = declarations.into_iter().map(|(id, changes)| {
            let (changes, unplaced): (Vec<_>, Vec<_>) = changes.into_iter().partition_result();
            (Declaration::new(id, changes), unplaced)
        });
        let (declared, unplaced): (Vec<_>, Vec<_>) = resolved.unzip();
        async move {
            let mut survey = supplier.survey(records, &declared).await;
            survey.failures.extend(unplaced.into_iter().flatten());
            survey
        }
    }))
}

// --- [COMPOSITION] ---------------------------------------------------------------------

macro_rules! suppliers {
    ($($feature:literal $account:path { $($kind:ident),* } $([$user:path, $authority:path, $key:path])?)+) => {$(
        #[cfg(feature = $feature)]
        #[async_trait]
        impl Compute for $account {
            fn suppliers(&self) -> Suppliers<'_> { Suppliers { machines: self, $($kind: Some(self),)* .. } }

            $(
                async fn user(&self, machine: &Observation<Machine>, public_key: &str) -> Result<Option<String>, ProviderError> { $user(self, machine, public_key).await }
                async fn key_authority(&self, machine: &Observation<Machine>, key: LoginKey<'_>) -> Result<KeyAuthority, ProviderError> { $authority(self, machine, key).await }
                async fn place_key(&self, machine: &Observation<Machine>, key: LoginKey<'_>, present: bool) -> Result<(), ProviderError> { $key(self, machine, key, present).await }
            )?
        }
    )+};
}

suppliers! {
    "aws" zirbana_accounts::aws::Account { disks, snapshots, images, addresses }
    "azure" zirbana_accounts::azure::Subscription { disks, snapshots, images, addresses }
    "digitalocean" zirbana_accounts::digitalocean::Team { disks, snapshots, images, addresses }
    "google" zirbana_accounts::google::Project { disks, snapshots, images, addresses } [machines::google::user, machines::google::key_authority, machines::google::place_key]
    "hostinger" machines::hostinger::Account {}
    "incus" zirbana_accounts::incus::Project { disks, snapshots, images }
}
