use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind};
use zirbana_machine::Machine;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts::Mount;

use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::each;
use crate::machines::hosts::Reached;
use crate::network::connectivity::Connectivity;
use crate::state::Snapshot;
use crate::state::work::filesystems::{DiskExport, ExportedDisk, FilesystemMount, MountStage};
use crate::state::work::steps::StepKind;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod exports;
pub(crate) mod hosted;
pub(crate) mod mounts;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) struct Export<'state> {
    pub(crate) address: &'state Address,
    pub(crate) work: &'state DiskExport,
    pub(crate) disk: &'state ExportedDisk,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

impl Snapshot {
    pub(crate) fn export(&self, filesystem: &Address) -> Option<Export<'_>> {
        let (address, record) = self.records.get_key_value(filesystem)?;
        Some(Export { address, work: record.work_of::<DiskExport>()?, disk: record.outputs_of::<DiskExport>()? })
    }

    pub(crate) fn exports(&self) -> impl Iterator<Item = Export<'_>> { self.records.keys().filter_map(|address| self.export(address)) }

    pub(crate) fn exports_on(&self, server: &Name) -> impl Iterator<Item = Export<'_>> { self.exports().filter(move |export| export.work.on.name() == server) }

    pub(crate) fn mounts_on(&self, on: &Name) -> impl Iterator<Item = &Mount> { self.mounts().filter(move |(_, client, _)| *client == on).map(|(.., mount)| mount) }

    fn mounts(&self) -> impl Iterator<Item = (&Address, &Name, &Mount)> {
        self.records.iter().filter_map(|(address, record)| {
            let StepKind::Mount(_, on) = StepKind::of(address)? else { return None };
            Some((address, on, &record.outputs_of::<FilesystemMount>()?.mount))
        })
    }

    pub(crate) fn shared_mount(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name) -> Result<&Mount, DeploymentError> {
        let address = Address::from(StepKind::Mount(filesystem.name(), on));
        self.outputs::<FilesystemMount>(&address).map(|mounted| &mounted.mount).ok_or_else(|| refused(&address, "has no recorded mount yet. A whole `apply` makes it"))
    }

    pub(crate) fn file_server(&self, filesystem: &Id<{ Kind::SharedFilesystem }>) -> Option<&Id<{ Kind::Machine }>> { self.export(&filesystem.into()).map(|export| &export.work.on) }

    pub(crate) fn is_mounted(&self, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name) -> bool {
        let [address, release] = [StepKind::Mount(filesystem.name(), on), StepKind::MountRelease(filesystem.name(), on)].map(Address::from);
        let record = self.record(&address);
        match record.and_then(Record::stage) {
            Some(MountStage::Stopping(_) | MountStage::Remounting(_)) => false,
            Some(MountStage::Starting { .. }) => true,
            Some(MountStage::Mounting) | None => {
                let is_leaving = record.and_then(Record::open).is_some_and(|open| open.action == Action::Remove);
                let is_released = self.record(&release).is_some_and(|release| !release.is_vacant());
                self.outputs::<FilesystemMount>(&address).is_some() && !is_leaving && !is_released
            }
        }
    }
}

// --- [OBSERVATION]

pub(crate) async fn observe(connectivity: &Connectivity<'_>, machines: &BTreeMap<Name, Reached>, bound: NonZero<usize>) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
    let host = |name: &Name| machines.get(name).map(|reached| Machine::from(reached.connection.clone()));
    let served = connectivity.served_disks().filter_map(|(filesystem, disk)| Some((filesystem, disk, host(disk.on.name())?)));
    let mounted = connectivity.environment.shared_filesystems.iter().flat_map(|filesystem| {
        let clients = connectivity.mounting(&filesystem.id).into_iter();
        clients.filter_map(|client| Some((StepKind::Mount(filesystem.id.name(), client.name()).into(), host(client.name())?))).collect_vec()
    });
    let (exports, mounts) = tokio::join!(
        each(served, bound, async |(filesystem, disk, host)| (Address::from(&filesystem.id), exports::observe(connectivity, filesystem, disk, &host).await)),
        each(mounted, bound, async |(address, host): (Address, _)| {
            let found = mounts::observe(connectivity, &address, &host).await;
            (address, found)
        }),
    );
    exports.into_iter().chain(mounts).collect()
}
