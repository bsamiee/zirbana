use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use serde::Serialize;
use serde_json::json;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use zirbana::machine::assets::{Asset, Disk, DiskFilesystem};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Identity, ObjectReference, Observation, Provider};
use zirbana_compute::attachments::{GuestDevice, Placement};
use zirbana_compute::machines;
use zirbana_machine::Machine;
use zirbana_machine::facts::storage::BlockDevice;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_volumes::mounts::{self, Expected, Format, Mount};

use super::attachments::{Place, accepts};
use super::{AssetWork, observation};
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange, machine_address};
use crate::errors::refused;
use crate::state::Snapshot;
use crate::state::work::storage::{self, AttachedServer, Attachment, DiskMount, Filesystem, MountedDisk};
use crate::state::work::{Infrastructure, Resource};

// --- [VALUES] --------------------------------------------------------------------------

const ROOT: &str = "/var/lib/zirbana/disks";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

impl AttachedServer {
    pub(super) fn mounted<'state>(&self, state: &'state Snapshot, disk: &Address) -> Option<(&'state ObjectReference, &'state MountedDisk)> {
        storage::Disk::work(state.work(disk)?)?.filesystem?;
        let mounted = state.object(disk).zip(recorded(state, disk))?;
        Some(mounted).filter(|(object, mounted)| (&mounted.machine, &mounted.disk) == (&self.object.identity, &object.identity))
    }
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
    pub(crate) fn of(address: &Address, provider: Provider, found: &Observation<AssetDetails>, machine: &Observation<machines::Machine>) -> Result<Option<Self>, DeploymentError> {
        let AssetDetails::Disk(disk) = &found.observed else { return Ok(None) };
        let filesystem = address.child(Segment::Filesystem);
        let attachment = match disk.attached.as_slice() {
            [attachment] if attachment.is_at(provider, Placement { machine, interface: None }.slot()) => attachment,
            [] | [_] => return Ok(None),
            [_, _, ..] => return Err(refused(&filesystem, "an attached filesystem needs a disk used by only one machine")),
        };
        accepts(&filesystem, provider, found, &machine.location, Placement { machine, interface: attachment.interface.as_deref() })?;
        let device = attachment.device.clone().ok_or_else(|| refused(&filesystem, "the provider reported no guest block device identity for this attachment"))?;
        Ok(Some(Self { address: address.clone(), disk: found.identity.clone(), machine: machine.identity.clone(), device, bytes: disk.bytes }))
    }

    fn refuse(&self, reason: impl Into<String>) -> DeploymentError { refused(&self.address.child(Segment::Filesystem), reason) }

    async fn device(&self, machine: &Machine) -> Result<Option<BlockDevice>, DeploymentError> {
        BlockDevice::find(machine, &self.device.links, &self.device.serials).await.map_err(|error| DeploymentError::from(error).at(self.address.child(Segment::Filesystem)))
    }

    fn ordered(&self, state: &Snapshot, format: Format) -> Option<mounts::DiskFilesystem> {
        let disk = state.outputs::<storage::Disk>(&self.address).filter(|disk| disk.object.identity == self.disk)?;
        disk.details.initialization.filter(|filesystem| filesystem.format == format)
    }

    fn require_same(&self, recorded: Option<&MountedDisk>, format: Format) -> Result<(), &'static str> {
        let is_same = recorded.is_none_or(|mounted| mounted.disk == self.disk && mounted.mount.filesystem.format == format);
        is_same.ok_or("the recorded disk or filesystem type changed. Restore the declaration or use a new address")
    }

    // --- [PREPARATION]

    pub(crate) async fn prepare(
        &self,
        machine: &Machine,
        project: (&Name, &Name),
        state: &Snapshot,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let &Filesystem { format, size, .. } = Filesystem::work(&step.change.work).ok_or_else(|| self.refuse("has no recorded filesystem to mount"))?;
        let recorded = recorded(state, &self.address);
        self.require_same(recorded, format).map_err(|reason| self.refuse(reason))?;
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
        let recorded = recorded.map(|mounted| Expected::Recorded(mounted.mount.filesystem));
        let expected = recorded.or_else(|| self.ordered(state, format).map(Expected::Ordered)).unwrap_or(Expected::Any(format));
        let (path, within) = (mounted_path(project, &self.disk), step.remaining()?);
        let (mount, usage) = step.bounded(Mount::disk(machine, &device, &path, expected, within)).await??;
        let filesystem = mount.source.try_as_device_ref().copied().ok_or_else(|| self.refuse("the mounted filesystem is not on a disk"))?;
        let (disk, machine) = (self.disk.clone(), self.machine.clone());
        Ok(Filesystem::complete(MountedDisk { disk, machine, mount: DiskMount { path, filesystem }, device_bytes: device.size_bytes, capacity_bytes: usage.capacity_bytes }, ()))
    }

    // --- [OBSERVATION]

    pub(crate) async fn require_mounted(&self, machine: &Machine, state: &Snapshot) -> Result<(), DeploymentError> {
        let (_, MountedDisk { disk, machine: server, mount: DiskMount { path, filesystem }, .. }) = current(state, &self.address, None)?;
        let changed = || self.refuse("the mounted filesystem is not on the recorded provider disk");
        ((&self.disk, &self.machine) == (disk, server)).ok_or_else(changed)?;
        let device = self.device(machine).await?.filter(|device| device.mounts.contains(path) && mounts::DiskFilesystem::read(device, filesystem.format) == Some(*filesystem));
        mounts::is_available(machine, &device.ok_or_else(changed)?, path).await?.ok_or_else(changed)
    }

    pub(crate) async fn observe(&self, machine: &Machine, project: (&Name, &Name), filesystem: DiskFilesystem, state: &Snapshot) -> Result<ResourceObservation, DeploymentError> {
        let (format, path) = (format(filesystem), mounted_path(project, &self.disk));
        let (recorded, ordered) = (recorded(state, &self.address), self.ordered(state, format));
        let device = self.device(machine).await?;
        let is_available = OptionFuture::from(device.as_ref().map(|device| mounts::is_available(machine, device, &path))).await.transpose()?;
        let is_usable = is_available.unwrap_or(true).ok_or("the device must be a writable whole disk with no other root mounts");
        let reviewed = is_usable.and_then(|()| self.review(&path, format, ordered, recorded, device.as_ref()));
        let mount = reviewed.ok().flatten().map(|mounted| Mount::from(mounted.mount.clone()));
        let seen = OptionFuture::from(mount.as_ref().map(|mount| mount.observe(machine))).await.transpose()?;
        let capacity = seen.as_ref().and_then(|seen| Some([recorded?.capacity_bytes, seen.filesystem.as_ref().ok()?.capacity_bytes])).filter(|[recorded, observed]| observed < recorded);
        let persists = seen.as_ref().map(|seen| seen.persists);
        let differing = [("mount", seen.is_none()), ("persistent", persists == Some(false)), ("capacityBytes", capacity.is_some())].into_iter().filter(|(_, differs)| *differs);
        let differing = differing.map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>();
        let standing = reviewed.map_err(str::to_owned).and_then(|_| seen.as_ref().map_or(Ok(()), |seen| seen.filesystem.as_ref().map(drop).map_err(ToString::to_string)));
        let fields = self.fields(&path, format, ordered, recorded, device.as_ref());
        let drifted = [
            persists.and_then(|persists| Field::compared("persistent", [present(Some(true)), present(Some(true)), present(Some(persists))])),
            capacity.and_then(|[recorded, observed]| Field::compared("capacityBytes", [Reading::Unknown, present(Some(recorded)), present(Some(observed))])),
        ];
        Ok(observation(standing.map(|()| differing), fields.into_iter().chain(drifted).flatten()))
    }

    fn review<'recorded>(
        &self,
        path: &Path,
        format: Format,
        ordered: Option<mounts::DiskFilesystem>,
        recorded: Option<&'recorded MountedDisk>,
        device: Option<&BlockDevice>,
    ) -> Result<Option<&'recorded MountedDisk>, &'static str> {
        self.require_same(recorded, format)?;
        let Some(device) = device else { return Ok(None) };
        match (mounts::DiskFilesystem::read(device, format), recorded) {
            (Some(filesystem), Some(mounted)) if mounted.mount.filesystem == filesystem && mounted.mount.path == path => {
                let is_same_device = (&self.machine, device.size_bytes) == (&mounted.machine, mounted.device_bytes);
                Ok((is_same_device && is_mounted(device, path) && self.bytes.is_none_or(|bytes| device.size_bytes >= bytes)).then_some(mounted))
            }
            (_, Some(_)) => Err("the UUID or type of the recorded filesystem changed"),
            (Some(filesystem), None) if ordered.is_none_or(|ordered| ordered == filesystem) => Ok(None),
            (Some(_), None) => Err("the filesystem UUID differs from the disk order"),
            (None, None) if device.filesystem.is_none() && ordered.is_some() => Ok(None),
            (None, None) => Err("the disk needs an existing filesystem of the declared type"),
        }
    }

    fn fields(&self, path: &Path, format: Format, ordered: Option<mounts::DiskFilesystem>, recorded: Option<&MountedDisk>, device: Option<&BlockDevice>) -> [Option<Field>; 5] {
        let filesystem = recorded.map(|mounted| mounted.mount.filesystem);
        let observed = device.and_then(|device| device.filesystem.as_deref());
        let uuid = device.and_then(|device| device.uuid.as_deref());
        let (is_writable, stands) = (recorded.map(|_| false), device.is_some_and(|device| is_mounted(device, path)).then_some(path));
        [
            Field::compared("format", [present(Some(format)), present(filesystem.map(|filesystem| filesystem.format)), present(observed)]),
            Field::compared("uuid", [Reading::known(ordered.map(|ordered| ordered.uuid)), present(filesystem.map(|filesystem| filesystem.uuid)), present(uuid)]),
            Field::compared("mount", [present(Some(path)), present(recorded.map(|mounted| &mounted.mount.path)), present(stands)]),
            Field::compared("deviceBytes", [Reading::known(self.bytes), present(recorded.map(|mounted| mounted.device_bytes)), present(device.map(|device| device.size_bytes))]),
            Field::compared("readOnly", [present(Some(false)), Reading::known(is_writable), Reading::known(device.map(|device| device.read_only))]),
        ]
    }
}

impl AssetWork<'_> {
    pub(crate) async fn guest_disk(&self) -> Result<GuestDisk, DeploymentError> {
        let (machine, found) = tokio::join!(self.machine(), self.current());
        GuestDisk::of(&self.place.address, self.provider(), &found?, &machine?)?.ok_or_else(|| self.refuse("the disk has no settled attachment to its declared machine"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(super) fn change(disk: &Disk) -> Option<DesiredChange> {
    let filesystem = disk.filesystem.filter(|_| !disk.detached)?;
    let address = Address::from(&disk.id);
    let work = Filesystem { on: disk.on.clone(), format: format(filesystem), size: disk.size };
    let needed = [address.child(Segment::Attachment), Address::from(&disk.on), machine_address(disk.on.name(), Some(Segment::Runtime))];
    Some(DesiredChange::new(address.child(Segment::Filesystem), DesiredAction::Supplied(Action::Create), work.into()).needing(needed).needing([address]))
}

pub(super) fn undeclared(place: &Place<'_>, state: &Snapshot) -> Option<(Address, ResourceObservation)> {
    let Asset::Disk(Disk { filesystem: None, detached: false, .. }) = place.asset else { return None };
    place.recorded.as_ref()?.mounted(state, &place.address)?;
    Some((place.address.child(Segment::Filesystem), ObservedState::Unread("a recorded filesystem stays mounted until its disk is detached".to_owned()).into()))
}

pub(super) const fn format(filesystem: DiskFilesystem) -> Format {
    match filesystem {
        DiskFilesystem::Ext4 => Format::Ext4,
        DiskFilesystem::Xfs => Format::Xfs,
    }
}

// --- [MOUNTS]

pub(crate) fn mounted(state: &Snapshot, disk: &Address, on: &Name) -> Result<(ObjectReference, Mount), DeploymentError> {
    current(state, disk, Some(on)).map(|(object, mounted)| (object.clone(), mounted.mount.clone().into()))
}

fn current<'state>(state: &'state Snapshot, disk: &Address, on: Option<&Name>) -> Result<(&'state ObjectReference, &'state MountedDisk), DeploymentError> {
    let attached = state.outputs::<Attachment>(&disk.child(Segment::Attachment));
    let attached = attached.filter(|attached| on.is_none_or(|name| attached.machine.name() == name) && state.object(&(&attached.machine).into()) == Some(&attached.object));
    attached.and_then(|attached| attached.mounted(state, disk)).ok_or_else(|| refused(disk, "the disk has no recorded filesystem mounted on its current machine"))
}

fn recorded<'state>(state: &'state Snapshot, disk: &Address) -> Option<&'state MountedDisk> { state.outputs::<Filesystem>(&disk.child(Segment::Filesystem)) }

fn is_mounted(device: &BlockDevice, path: &Path) -> bool { device.mounts.iter().any(|mount| mount == path) }

fn mounted_path((backend, environment): (&Name, &Name), disk: &Identity) -> PathBuf {
    let digest = Sha256::digest(format!("{backend}\0{environment}\0{}\0{}", disk.id, disk.immutable));
    Path::new(ROOT).join(hex::encode(digest.split::<U16>().0))
}

// --- [FIELDS]

fn present(value: Option<impl Serialize>) -> Reading { value.map(|value| json!(value)).into() }
