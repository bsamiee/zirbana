use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_machine::Machine;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::Record;
use zirbana_volumes::mounts::Mount;

use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::machines::hosts::Reached;
use crate::network::connectivity::Connectivity;
use crate::plan::inventory::each;
use crate::state::Snapshot;
use crate::state::work::Resource;
use crate::state::work::filesystems::{DiskExport, FilesystemMount, MountStage};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod exports;
pub(crate) mod hosted;
pub(crate) mod mounts;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECORDS]

pub(crate) fn mounted<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name) -> Result<&'state Mount, DeploymentError> {
    let address = mount_address(filesystem, on);
    state.outputs::<FilesystemMount>(&address).map(|mounted| &mounted.mount).ok_or_else(|| refused(&address, "has no recorded mount yet. A whole `apply` makes it"))
}

pub(crate) fn server<'state>(state: &'state Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>) -> Option<&'state Id<{ Kind::Machine }>> {
    let address = Address::from(filesystem);
    state.outputs::<DiskExport>(&address)?;
    DiskExport::work(state.work(&address)?).map(|export| &export.on)
}

pub(crate) fn stands(state: &Snapshot, filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name) -> bool {
    let address = mount_address(filesystem, on);
    let record = state.record(&address);
    match record.and_then(Record::stage) {
        Some(MountStage::Stopping(_) | MountStage::Remounting(_)) => false,
        Some(MountStage::Starting { .. }) => true,
        Some(MountStage::Mounting) | None => {
            let is_leaving = record.and_then(Record::open).is_some_and(|open| open.action == Action::Remove);
            let is_released = state.record(&address.child(Segment::Release)).is_some_and(|release| !release.is_vacant());
            state.outputs::<FilesystemMount>(&address).is_some() && !is_leaving && !is_released
        }
    }
}

// --- [OBSERVATION]

pub(crate) async fn observe(connectivity: &Connectivity<'_>, machines: &BTreeMap<Name, Reached>, bound: NonZero<usize>) -> Vec<(Address, Result<ResourceObservation, DeploymentError>)> {
    let host = |name: &Name| machines.get(name).map(|reached| Machine::from(reached.connection.clone()));
    let served = connectivity.served_disks().filter_map(|(filesystem, disk)| Some((&filesystem.id, host(disk.on.name())?)));
    let mounted = connectivity.environment.shared_filesystems.iter().flat_map(|filesystem| {
        let clients = connectivity.mounting(&filesystem.id).into_iter();
        clients.filter_map(|client| Some((mount_address(&filesystem.id, client.name()), host(client.name())?))).collect_vec()
    });
    let (exports, mounts) = tokio::join!(
        each(served, bound, async |(filesystem, host)| (Address::from(filesystem), exports::observe(connectivity, filesystem, &host).await)),
        each(mounted, bound, async |(address, host)| {
            let found = mounts::observe(connectivity, &address, &host).await;
            (address, found)
        }),
    );
    exports.into_iter().chain(mounts).collect()
}

fn mount_address(filesystem: &Id<{ Kind::SharedFilesystem }>, on: &Name) -> Address { Address::from(filesystem).child(Segment::Machine(on.clone())) }
