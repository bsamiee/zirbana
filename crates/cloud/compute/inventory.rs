use futures::future::{OptionFuture, join5};
use itertools::Itertools;
use serde::Serialize;
use zirbana_accounts::{Records, Supplier, Survey};

use crate::accounts::{Compute, Suppliers};
use crate::addresses::Address;
use crate::disks::{Disk, Image, Snapshot};
use crate::machines::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Requested<'input> {
    pub machines: Vec<&'input str> = Vec::new(),
    pub disks: Vec<&'input str> = Vec::new(),
    pub snapshots: Vec<&'input str> = Vec::new(),
    pub images: Vec<&'input str> = Vec::new(),
    pub addresses: Vec<&'input str> = Vec::new(),
}

#[derive(Debug, Serialize, derive_more::Display, schemars::JsonSchema)]
#[display("{machines}{}{}{}{}", disks.iter().format(""), snapshots.iter().format(""), images.iter().format(""), addresses.iter().format(""))]
pub struct Inventory {
    pub machines: Survey<Machine>,
    pub disks: Option<Survey<Disk>>,
    pub snapshots: Option<Survey<Snapshot>>,
    pub images: Option<Survey<Image>>,
    pub addresses: Option<Survey<Address>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl dyn Compute + '_ {
    pub async fn survey(&self, records: &Records, requested: &Requested<'_>) -> Inventory {
        let (machines, Suppliers { disks, snapshots, images, addresses }): (&dyn Supplier<Machine>, _) = (self, self.suppliers());
        let (machines, disks, snapshots, images, addresses) = join5(
            machines.survey(records, &requested.machines),
            OptionFuture::from(disks.map(|disks| disks.survey(records, &requested.disks))),
            OptionFuture::from(snapshots.map(|snapshots| snapshots.survey(records, &requested.snapshots))),
            OptionFuture::from(images.map(|images| images.survey(records, &requested.images))),
            OptionFuture::from(addresses.map(|addresses| addresses.survey(records, &requested.addresses))),
        )
        .await;
        Inventory { machines, disks, snapshots, images, addresses }
    }
}
