use core::fmt::Display;
use core::time::Duration;
use std::path::PathBuf;

use futures::future::OptionFuture;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use zirbana::machine::assets::{Asset, Disk, DiskFilesystem};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Identity, ObjectReference, Observation};
use zirbana_compute::attachments::{GuestDevice, Placement};
use zirbana_compute::machines;
use zirbana_machine::Machine;
use zirbana_machine::facts::storage::BlockDevice;
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_volumes::mounts::{self, Expected, Format, Mount};

use super::AssetWork;
use super::attachments::Place;
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::paths::{EngineHome, Location};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::work::Infrastructure;
use crate::state::work::steps::StepKind;
use crate::state::work::storage::{self, AttachedServer, Attachment, Filesystem, MountedDisk};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

impl AttachedServer {
    pub(super) fn mounted<'state>(&self, state: &'state Snapshot, disk: &Address) -> Option<(&'state ObjectReference, &'state MountedDisk)> {
        state.work_of::<storage::Disk>(disk)?.filesystem?;
        let mounted = state.object(disk).zip(recorded(state, disk))?;
        Some(mounted).filter(|(object, mounted)| (&mounted.machine, &mounted.disk) == (&self.object.identity, &object.identity))
    }
}

impl MountedDisk {
    const fn filesystem(&self) -> Option<mounts::DiskFilesystem> { self.mount.source.try_as_device_ref().copied() }
}

// --- [GUESTS]

pub(crate) struct GuestDisk {
    address: Address,
    disk: Identity,
    machine: Identity,
    device: GuestDevice,
    bytes: Option<u64>,
}

impl GuestDisk {
    pub(crate) fn of(address: &Address, found: &Observation<AssetDetails>, machine: &Observation<machines::Machine>) -> Result<Option<Self>, DeploymentError> {
        let AssetDetails::Disk(disk) = &found.observed else { return Ok(None) };
        let filesystem = address.child(Segment::Filesystem);
        let attachment = match disk.attached.as_slice() {
            [attachment] if attachment.is_at(&Placement { machine, interface: None }.into()) => attachment,
            [] | [_] => return Ok(None),
            [_, _, ..] => return Err(refused(&filesystem, "an attached filesystem needs a disk used by only one machine")),
        };
        let place = Placement { machine, interface: attachment.interface.as_deref() };
        place.accepts(disk, &found.identity, &machine.location).map_err(|reason| refused(&filesystem, reason.to_string()))?;
        let device = attachment.device.clone().ok_or_else(|| refused(&filesystem, "the provider reported no guest block device identity for this attachment"))?;
        Ok(Some(Self { address: address.clone(), disk: found.identity.clone(), machine: machine.identity.clone(), device, bytes: disk.bytes }))
    }

    fn refuse(&self, reason: impl Display) -> DeploymentError { refused(&self.address.child(Segment::Filesystem), reason) }

    async fn device(&self, machine: &Machine) -> Result<Option<BlockDevice>, DeploymentError> {
        BlockDevice::find(machine, &self.device.links, &self.device.serials).await.map_err(|error| DeploymentError::from(error).at(self.address.child(Segment::Filesystem)))
    }

    fn expected(&self, state: &Snapshot, format: Format) -> Result<Expected, &'static str> {
        let recorded = recorded(state, &self.address);
        let is_same = recorded.is_none_or(|mounted| mounted.disk == self.disk && mounted.filesystem().is_some_and(|filesystem| filesystem.format == format));
        is_same.ok_or("the recorded disk or filesystem type changed. Restore the declaration or use a new address")?;
        let disk = state.outputs::<storage::Disk>(&self.address).filter(|disk| disk.object.identity == self.disk);
        let ordered = disk.and_then(|disk| disk.details.initialization).filter(|filesystem| filesystem.format == format);
        let recorded = recorded.and_then(MountedDisk::filesystem).map(Expected::Recorded);
        Ok(recorded.or(ordered.map(Expected::Ordered)).unwrap_or(Expected::Any(format)))
    }

    // --- [PREPARATION]

    pub(crate) async fn prepare(
        &self,
        context: &Context<'_>,
        machine: &Machine,
        state: &Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let &Filesystem { format, size, .. } = step.work::<Filesystem>()?;
        let expected = self.expected(state, format).map_err(|reason| self.refuse(reason))?;
        let bytes = self.bytes.max(size.map(|size| size.0.get()));
        let device = loop {
            let awaited = match step.bounded(self.device(machine)).await?? {
                Some(device) if bytes.is_none_or(|bytes| device.size_bytes >= bytes) => break device,
                Some(device) => {
                    step.bounded(device.rescan(machine)).await??;
                    "the machine still sees the former size of its disk"
                }
                None => "the machine does not see its disk yet",
            };
            step.pause(Duration::from_secs(1), awaited).await?;
        };
        let (path, within) = (mounted_path(context, &self.disk), step.remaining()?);
        let (mount, usage) = step.bounded(Mount::disk(machine, &device, &path, expected, within)).await??;
        let (disk, machine) = (self.disk.clone(), self.machine.clone());
        Ok(Outputs::of::<Filesystem>(MountedDisk { disk, machine, mount, device_bytes: device.size_bytes, capacity_bytes: usage.capacity_bytes }))
    }

    // --- [OBSERVATION]

    pub(crate) async fn require_mounted(&self, machine: &Machine, state: &Snapshot) -> Result<(), DeploymentError> {
        let (_, mounted) = state.mounted_disk(&self.address, None)?;
        let (path, changed) = (&mounted.mount.path, || self.refuse("the mounted filesystem is not on the recorded provider disk"));
        ((&self.disk, &self.machine) == (&mounted.disk, &mounted.machine)).ok_or_else(changed)?;
        let filesystem = mounted.filesystem().ok_or_else(changed)?;
        let device = self.device(machine).await?.filter(|device| device.mounts.contains(path)).ok_or_else(changed)?;
        Mount::review(machine, &device, path, Expected::Recorded(filesystem)).await?.map(|_| ()).map_err(|refusal| self.refuse(refusal))
    }

    pub(crate) async fn observe(&self, context: &Context<'_>, machine: &Machine, filesystem: DiskFilesystem, state: &Snapshot) -> Result<ResourceObservation, DeploymentError> {
        let (format, path) = (format(filesystem), mounted_path(context, &self.disk));
        let (recorded, expected) = (recorded(state, &self.address), self.expected(state, format));
        let device = &self.device(machine).await?;
        let reviewing = device.as_ref().zip(expected.ok()).map(|(device, expected)| Mount::review(machine, device, &path, expected));
        let reviewed = OptionFuture::from(reviewing).await.transpose()?;
        let is_mounted = |path: &PathBuf| device.as_ref().is_some_and(|device| device.mounts.contains(path));
        let seen = OptionFuture::from(recorded.filter(|mounted| is_mounted(&mounted.mount.path)).map(|mounted| mounted.mount.observe(machine))).await.transpose()?;
        let usage = seen.as_ref().map(|seen| seen.filesystem.as_ref());
        let refusal = expected.err().map(str::to_owned).or_else(|| Some(reviewed?.err()?.to_string()));
        let ordered = expected.ok().and_then(Expected::try_as_ordered);

        let filesystem = recorded.and_then(MountedDisk::filesystem);
        let capacities = recorded.zip(usage.and_then(Result::ok)).map(|(mounted, usage)| (mounted.capacity_bytes, usage.capacity_bytes));
        let (recorded_bytes, shrunk_bytes) = capacities.filter(|(recorded, observed)| observed < recorded).unzip();
        let device_bytes = device.as_ref().map(|device| device.size_bytes);
        let [present_format, uuid] = [device.as_ref().and_then(|device| device.filesystem.as_ref()), device.as_ref().and_then(|device| device.uuid.as_ref())].map(Reading::present);
        let fields = [
            Field::compared("format", [Reading::known(Some(format)), Reading::present(filesystem.map(|filesystem| filesystem.format)), present_format]),
            Field::compared("uuid", [Reading::known(ordered.map(|ordered| ordered.uuid)), Reading::present(filesystem.map(|filesystem| filesystem.uuid)), uuid]),
            Field::compared("mount", [Reading::known(Some(&path)), Reading::present(recorded.map(|mounted| &mounted.mount.path)), Reading::present(is_mounted(&path).then_some(&path))]),
            Field::compared("deviceBytes", [
                Reading::known(self.bytes.filter(|bytes| device_bytes.is_none_or(|size| size < *bytes))),
                Reading::present(recorded.map(|mounted| mounted.device_bytes)),
                Reading::present(device_bytes),
            ]),
            Field::of("machine", &self.machine, recorded.map(|mounted| &mounted.machine), ()),
            Field::of("readOnly", false, recorded.map(|_| false), device.as_ref().map(|device| device.read_only)),
            Field::of("persistent", true, true, seen.as_ref().map(|seen| seen.persists)),
            Field::of("capacityBytes", (), recorded_bytes, shrunk_bytes),
        ];
        let (compared, unread) = (ResourceObservation::compared(fields.into_iter().flatten()), usage.and_then(Result::err).map(|unread| ObservedState::Unread(unread.to_string())));
        Ok(ResourceObservation { state: unread.unwrap_or(compared.state), ..compared }.refused(refusal))
    }
}

impl AssetWork<'_> {
    pub(crate) async fn guest_disk(&self) -> Result<GuestDisk, DeploymentError> {
        let (machine, found) = tokio::join!(self.machine(), self.current());
        GuestDisk::of(&self.place.address, &found?, &machine?)?.ok_or_else(|| self.refuse("the disk has no settled attachment to its declared machine"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(super) fn change(disk: &Disk) -> Option<Desired<Infrastructure>> {
    let filesystem = disk.filesystem.filter(|_| !disk.detached)?;
    let address = Address::from(&disk.id);
    let work = Filesystem { on: disk.on.clone(), format: format(filesystem), size: disk.size };
    let needed = [address.child(Segment::Attachment), Address::from(&disk.on), Address::from(StepKind::Runtime(disk.on.name()))];
    Some(Desired::supplied(address.child(Segment::Filesystem), Action::Create, work.into()).needing(needed).needing([address]))
}

pub(super) fn undeclared(place: &Place<'_>, state: &Snapshot) -> Option<(Address, ResourceObservation)> {
    let Asset::Disk(Disk { filesystem: None, detached: false, .. }) = place.asset else { return None };
    place.recorded.as_ref()?.mounted(state, &place.address)?;
    Some((place.address.child(Segment::Filesystem), Err("a recorded filesystem stays mounted until its disk is detached".to_owned()).into()))
}

pub(super) const fn format(filesystem: DiskFilesystem) -> Format {
    match filesystem {
        DiskFilesystem::Ext4 => Format::Ext4,
        DiskFilesystem::Xfs => Format::Xfs,
    }
}

// --- [MOUNTS]

impl Snapshot {
    pub(crate) fn mounted_disk(&self, disk: &Address, on: Option<&Name>) -> Result<(&ObjectReference, &MountedDisk), DeploymentError> {
        let attached = self.outputs::<Attachment>(&disk.child(Segment::Attachment));
        let attached = attached.filter(|attached| on.is_none_or(|name| attached.machine.name() == name) && self.object(&(&attached.machine).into()) == Some(&attached.object));
        attached.and_then(|attached| attached.mounted(self, disk)).ok_or_else(|| refused(disk, "the disk has no recorded filesystem mounted on its current machine"))
    }
}

fn recorded<'state>(state: &'state Snapshot, disk: &Address) -> Option<&'state MountedDisk> { state.outputs::<Filesystem>(&disk.child(Segment::Filesystem)) }

fn mounted_path(context: &Context<'_>, disk: &Identity) -> PathBuf {
    let digest = Sha256::digest(format!("{}\0{}\0{}\0{}", context.document.backend, context.name(), disk.id, disk.immutable));
    EngineHome::System.path(Location::Disks).join(hex::encode(digest.split::<U16>().0))
}
