use core::{fmt, num::NonZero};

use futures::future::{OptionFuture, join, join3};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::{Declaration, ProviderError, Records, Resource, Supplier, Survey};

use crate::accounts::{Compute, Suppliers};
use crate::addresses::Address;
use crate::attachments::{Attachment, Change, Placement};
use crate::disks::{self, Disk, Image, Snapshot};
use crate::machines::{self, Machine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Declared<'input> {
    pub machines: Vec<Declaration<'input, machines::Change<'input>>>,
    pub disks: Vec<AttachmentDeclaration<'input>>,
    pub snapshots: Vec<Declaration<'input, !>>,
    pub images: Vec<Declaration<'input, !>>,
    pub addresses: Vec<AttachmentDeclaration<'input>>,
}

#[derive(Debug, Clone, Copy)]
pub struct AttachmentDeclaration<'input> {
    pub id: &'input str,
    pub attachment: Option<&'input Attachment> = None,
    pub bytes: Option<NonZero<u64>> = None,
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
        let Self { machines, disks, snapshots, images, addresses } = self;
        write!(out, "{machines}{}{}{}{}", disks.iter().format(""), snapshots.iter().format(""), images.iter().format(""), addresses.iter().format(""))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Compute + '_ {
    pub async fn survey<'input>(&self, records: &Records, declared: &Declared<'input>) -> Inventory {
        let (machines, provider): (&dyn Supplier<Machine>, _) = (self, self.provider());
        let Suppliers { disks, snapshots, images, addresses } = self.suppliers();
        let attachments = async {
            let machines = machines.survey(records, &declared.machines).await;
            let attach = |attachment: Option<&'input Attachment>| {
                let attachment = attachment?;
                let matches = machines.resources.iter().filter(|machine| {
                    attachment.is_on(&Placement { machine: &machine.found, interface: None }.into()) || machine.requested.as_deref().is_some_and(|id| id.eq_ignore_ascii_case(&attachment.machine))
                });
                let unread = || provider.refuse(&attachment.machine, "the survey read no such machine, so what attaches to it is not compared");
                let machine = provider.unique(&attachment.machine, matches).and_then(|machine| machine.ok_or_else(unread));
                Some(machine.map(|machine| Change::Attach { to: Placement { machine: &machine.found, interface: attachment.interface.as_deref() }, .. }))
            };
            let volumes = declared.disks.iter().map(|&AttachmentDeclaration { id, attachment, bytes }| {
                let attach = attach(attachment).map(|attach| attach.map(disks::Change::Attachment));
                (id, bytes.map(disks::Change::Grow).map(Ok).into_iter().chain(attach).collect())
            });
            let reserved = declared.addresses.iter().map(|&AttachmentDeclaration { id, attachment, .. }| (id, attach(attachment).into_iter().collect()));
            let (disks, addresses) = join(survey_attachments(disks, records, volumes), survey_attachments(addresses, records, reserved)).await;
            (machines, disks, addresses)
        };
        let snapshots = OptionFuture::from(snapshots.map(|supplier| supplier.survey(records, &declared.snapshots)));
        let images = OptionFuture::from(images.map(|supplier| supplier.survey(records, &declared.images)));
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
    C: Send + Sync,
{
    let resolved = declarations.into_iter().map(|(id, changes)| {
        let (changes, unplaced): (Vec<_>, Vec<_>) = changes.into_iter().partition_result();
        (Declaration { id, changes }, unplaced)
    });
    let (declared, unplaced): (Vec<_>, Vec<_>) = resolved.unzip();
    async move {
        let mut survey = supplier?.survey(records, &declared).await;
        survey.failures.extend(unplaced.into_iter().flatten());
        Some(survey)
    }
}
