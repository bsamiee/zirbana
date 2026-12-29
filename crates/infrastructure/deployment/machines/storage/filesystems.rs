use core::iter::once;
use core::time::Duration;
use std::path::{Path, PathBuf};

use bollard::models::{ContainerInspectResponse, ContainerState, RestartPolicyNameEnum};
use futures::future::join;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::machine::assets::{Disk, DiskFilesystem};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{Identity, ObjectReference, Observation, Provider};
use zirbana_compute::disks::{GuestDevice, Placement};
use zirbana_compute::machines;
use zirbana_machine::Machine;
use zirbana_machine::facts::storage::{BlockDevice, Filesystem};
use zirbana_machine::mounts::{Expected, Format, Mount};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;

use super::attachments::{Attached, accepts};
use crate::DeploymentError;
use crate::accounts::AssetDetails;
use crate::changes::comparison::{Field, Reading};
use crate::changes::{DesiredAction, DesiredChange, machine_address};
use crate::errors::{both, refused};
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

const MOUNT: &str = "mount";
const INITIALIZATION: &str = "initialization";
const ROOT: &str = "/var/lib/zirbana/disks";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECORDS]

#[derive(Serialize, Deserialize)]
struct Preparation {
    format: Format,
    size: Option<Size>,
    on: Id<{ Kind::Machine }>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Initialization {
    order: Uuid,
    format: Format,
}

impl Initialization {
    fn recorded(state: &Snapshot, disk: &Address, object: &ObjectReference) -> Result<Option<Self>, DeploymentError> {
        Ok(state.output::<Option<Self>>(disk, INITIALIZATION)?.flatten().filter(|initial| Some(initial.order) == object.owner))
    }

    pub(super) fn record(state: &Snapshot, object: &ObjectReference, step: &Step<'_, Address, DeploymentError>, outputs: Outputs) -> Result<Outputs, DeploymentError> {
        let disk = &step.change.address;
        let mut orders = once(&step.request).chain(state.record(disk).into_iter().flat_map(Record::requests));
        let order = orders.find(|order| Some(order.id) == object.owner).filter(|order| order.action == Action::Create && order.work.get("snapshot").is_none_or(Value::is_null));
        let ordered = order.and_then(|order| Some((order.id, order.work.get("filesystem")?)));
        let ordered = ordered.map(|(order, format)| Ok::<_, DeploymentError>(serde_path_to_error::deserialize::<_, Option<Format>>(format)?.map(|format| Self { order, format })));
        let initial = Self::recorded(state, disk, object)?.or(ordered.transpose()?.flatten());
        Ok(outputs.with(INITIALIZATION, &initial)?)
    }
}

#[derive(Serialize, Deserialize)]
struct Mounted {
    disk: Identity,
    machine: Identity,
    mount: Mount,
    device_bytes: u64,
    capacity_bytes: u64,
}

impl Mounted {
    fn recorded(state: &Snapshot, disk: &Address) -> Result<Option<Self>, DeploymentError> { state.output(&disk.child(Segment::Filesystem), MOUNT) }
}

impl Attached {
    fn mounted(&self, state: &Snapshot, disk: &Address) -> Result<Option<(ObjectReference, Mounted)>, DeploymentError> {
        let order = state.record(disk).and_then(|record| record.current.as_ref());
        let object = state.held(disk)?.filter(|_| order.is_some_and(|order| order.work.get("filesystem").is_some_and(|format| !format.is_null())));
        Ok(object.zip(Mounted::recorded(state, disk)?).filter(|(object, mounted)| mounted.machine == self.object.identity && mounted.disk == object.identity))
    }

    pub(super) fn mount(&self, state: &Snapshot, disk: &Address) -> Result<Option<Mount>, DeploymentError> { Ok(self.mounted(state, disk)?.map(|(_, mounted)| mounted.mount)) }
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
        let attachment = match disk.attached.as_slice() {
            [attachment] if attachment.is_at(provider, &machine.identity.id, None) => attachment,
            [] | [_] => return Ok(None),
            [_, _, ..] => return Err(refused(address, "an attached filesystem needs a disk used by only one machine")),
        };
        accepts(address, provider, found, &machine.location, Placement { machine, interface: attachment.interface.as_deref() })?;
        let device = attachment.device.clone().ok_or_else(|| refused(address, "the provider reported no guest block device identity for this attachment"))?;
        Ok(Some(Self { address: address.clone(), disk: found.identity.clone(), machine: machine.identity.clone(), device, bytes: disk.bytes }))
    }

    fn refuse(&self, reason: &str) -> DeploymentError { refused(&self.address, reason) }

    async fn device(&self, machine: &Machine) -> Result<Option<BlockDevice>, DeploymentError> {
        BlockDevice::find(machine, &self.device.links, &self.device.serials).await.map_err(|error| DeploymentError::from(error).at(self.address.clone()))
    }

    fn initialization(&self, state: &Snapshot, format: Format) -> Result<Option<Uuid>, DeploymentError> {
        let object = state.held(&self.address)?.filter(|object| object.identity == self.disk);
        let initial = object.map(|object| Initialization::recorded(state, &self.address, &object)).transpose()?.flatten();
        Ok(initial.filter(|initial| initial.format == format).map(|initial| initial.order))
    }

    fn require_same(&self, recorded: Option<&Mounted>, format: Format) -> Result<(), DeploymentError> {
        let is_same = recorded.is_none_or(|mounted| mounted.disk == self.disk && mounted.mount.format == format);
        is_same.ok_or_else(|| self.refuse("the recorded disk or filesystem type changed. Restore the declaration or use a new address"))
    }

    // --- [PREPARATION]

    pub(crate) async fn prepare(&self, machine: &Machine, project: (&Name, &Name), state: &Snapshot, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let Preparation { format, size, .. } = serde_path_to_error::deserialize(&step.request.work)?;
        let recorded = Mounted::recorded(state, &self.address)?;
        self.require_same(recorded.as_ref(), format)?;
        let bytes = self.bytes.max(size.map(|size| size.0.get()));
        let initial = self.initialization(state, format)?;
        step.bounded(format.install(machine, step.remaining()?)).await??;
        let device = loop {
            match step.bounded(self.device(machine)).await?? {
                Some(device) if bytes.is_none_or(|bytes| device.size_bytes >= bytes) => break device,
                Some(device) => step.bounded(device.rescan(machine)).await??,
                None => (),
            }
            step.pause(Duration::from_secs(1)).await?;
        };
        let expected = recorded.map(|mounted| Expected::Recorded(mounted.mount)).or(initial.map(Expected::Ordered)).unwrap_or(Expected::Any);
        let (mount, filesystem) = step.bounded(Mount::prepare(machine, &device, &mounted_path(project, &self.disk), format, expected)).await??;
        let mounted = Mounted { disk: self.disk.clone(), machine: self.machine.clone(), mount, device_bytes: device.size_bytes, capacity_bytes: filesystem.capacity_bytes };
        Ok(Outputs::default().with(MOUNT, &mounted)?)
    }

    // --- [OBSERVATION]

    pub(crate) async fn require_mounted(&self, machine: &Machine, state: &Snapshot) -> Result<(), DeploymentError> {
        let (_, Mounted { disk, machine: server, mount, .. }) = current(state, &self.address, None)?;
        let changed = || self.refuse("the mounted filesystem is not on the recorded provider disk");
        (self.disk == disk && self.machine == server).ok_or_else(changed)?;
        let device = self.device(machine).await?.filter(|device| device.mounts.contains(&mount.path) && Mount::filesystem(device, &mount.path, mount.format).as_ref() == Some(&mount));
        Mount::available(machine, &device.ok_or_else(changed)?, &mount.path).await?.ok_or_else(changed)
    }

    pub(crate) async fn observe(
        &self,
        machine: &Machine,
        project: (&Name, &Name),
        filesystem: DiskFilesystem,
        state: &Snapshot,
    ) -> Result<(Result<bool, DeploymentError>, Vec<Field>), DeploymentError> {
        let format = format(filesystem);
        let path = mounted_path(project, &self.disk);
        let device = self.device(machine).await?;
        let recorded = Mounted::recorded(state, &self.address)?;
        let initial = self.initialization(state, format)?;
        let evidence = self.evidence(&path, format, initial, recorded.as_ref(), device.as_ref());
        let standing = async {
            self.require_same(recorded.as_ref(), format)?;
            let Some(device) = &device else { return Ok(None) };
            Mount::available(machine, device, &path).await?.ok_or_else(|| self.refuse("the device must be a writable whole disk with no other root mounts"))?;
            let Some(mounted) = self.confirmed(device, &path, format, initial, recorded.as_ref())? else { return Ok(None) };
            let (usage, persists) = join(Filesystem::observe(machine, &path), mounted.mount.persists(machine, device)).await;
            both(usage.map_err(DeploymentError::from), persists.map_err(DeploymentError::from)).map(|(usage, persists)| Some((mounted, usage, persists)))
        };
        match standing.await {
            Ok(Some((mounted, usage, persists))) => {
                let is_whole = usage.capacity_bytes >= mounted.capacity_bytes;
                let persistence = Field::compared("persistent", [json!(true).into(), json!(true).into(), json!(persists).into()]);
                let capacity = Field::compared("capacityBytes", [Reading::Unknown, json!(mounted.capacity_bytes).into(), json!(usage.capacity_bytes).into()]).filter(|_| !is_whole);
                let is_standing = persists && is_whole && usage.mount == path && !usage.read_only;
                Ok((Ok(is_standing), evidence.into_iter().chain(persistence).chain(capacity).collect()))
            }
            Ok(None) => Ok((Ok(false), evidence)),
            Err(refusal) => Ok((Err(refusal), evidence)),
        }
    }

    fn confirmed<'recorded>(
        &self,
        device: &BlockDevice,
        path: &Path,
        format: Format,
        initial: Option<Uuid>,
        recorded: Option<&'recorded Mounted>,
    ) -> Result<Option<&'recorded Mounted>, DeploymentError> {
        match (Mount::filesystem(device, path, format), recorded) {
            (Some(mount), Some(mounted)) if mount == mounted.mount => {
                let is_same_device = (&self.machine, device.size_bytes) == (&mounted.machine, mounted.device_bytes);
                Ok((is_same_device && device.mounts.iter().any(|mount| mount == path) && self.bytes.is_none_or(|bytes| device.size_bytes >= bytes)).then_some(mounted))
            }
            (_, Some(_)) => Err(self.refuse("the UUID or type of the recorded filesystem changed")),
            (Some(mount), None) if initial.is_none_or(|order| order == mount.uuid) => Ok(None),
            (Some(_), None) => Err(self.refuse("the filesystem UUID differs from the disk order")),
            (None, None) if device.filesystem.is_none() && initial.is_some() => Ok(None),
            (None, None) => Err(self.refuse("the disk needs an existing filesystem of the declared type")),
        }
    }

    fn evidence(&self, path: &Path, format: Format, initial: Option<Uuid>, recorded: Option<&Mounted>, device: Option<&BlockDevice>) -> Vec<Field> {
        let known = |value: Option<Value>| value.map_or(Reading::Unknown, Reading::from);
        let is_mounted = device.is_some_and(|device| device.mounts.iter().any(|mount| mount == path));
        let fields: [(&str, Reading, Reading, Reading); 5] = [
            ("format", json!(format).into(), recorded.map(|mounted| json!(mounted.mount.format)).into(), device.and_then(|device| device.filesystem.as_ref()).map(|kind| json!(kind)).into()),
            ("uuid", known(initial.map(|order| json!(order))), recorded.map(|mounted| json!(mounted.mount.uuid)).into(), device.and_then(|device| device.uuid.as_ref()).map(|uuid| json!(uuid)).into()),
            ("mount", json!(path).into(), recorded.map(|mounted| json!(mounted.mount.path)).into(), is_mounted.then(|| json!(path)).into()),
            ("deviceBytes", known(self.bytes.map(|bytes| json!(bytes))), recorded.map(|mounted| json!(mounted.device_bytes)).into(), device.map(|device| json!(device.size_bytes)).into()),
            ("readOnly", json!(false).into(), known(recorded.map(|_| json!(false))), known(device.map(|device| json!(device.read_only)))),
        ];
        fields.into_iter().filter_map(|(name, declared, recorded, observed)| Field::compared(name, [declared, recorded, observed])).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATIONS]

pub(super) fn change(disk: &Disk) -> Result<Option<DesiredChange>, serde_json::Error> {
    let Some(filesystem) = disk.filesystem.filter(|_| !disk.detached) else { return Ok(None) };
    let address = Address::from(&disk.id);
    let work = serde_json::to_value(Preparation { format: format(filesystem), size: disk.size, on: disk.on.clone() })?;
    let needed = [address.child(Segment::Attachment), Address::from(&disk.on), machine_address(disk.on.name(), Some(Segment::Runtime))];
    Ok(Some(DesiredChange::new(address.child(Segment::Filesystem), DesiredAction::Supplied(Action::Create), work).needing(needed).needing([address])))
}

const fn format(filesystem: DiskFilesystem) -> Format {
    match filesystem {
        DiskFilesystem::Ext4 => Format::Ext4,
        DiskFilesystem::Xfs => Format::Xfs,
    }
}

// --- [MOUNTS]

pub(crate) fn mounted(state: &Snapshot, disk: &Address, on: Option<&Name>) -> Result<(ObjectReference, Mount), DeploymentError> {
    let on = on.ok_or_else(|| refused(disk, "the volume on it has no recorded machine"))?;
    current(state, disk, Some(on)).map(|(object, mounted)| (object, mounted.mount))
}

fn current(state: &Snapshot, disk: &Address, on: Option<&Name>) -> Result<(ObjectReference, Mounted), DeploymentError> {
    let missing = || refused(disk, "the disk has no recorded filesystem mounted on its current machine");
    let attached = Attached::recorded(disk, state)?.filter(|attached| on.is_none_or(|name| attached.machine.name() == name)).ok_or_else(missing)?;
    (state.held(&(&attached.machine).into())?.as_ref() == Some(&attached.object)).ok_or_else(missing)?;
    attached.mounted(state, disk)?.ok_or_else(missing)
}

fn mounted_path((backend, environment): (&Name, &Name), disk: &Identity) -> PathBuf {
    let digest = Sha256::digest(format!("{backend}\0{environment}\0{}\0{}", disk.id, disk.immutable));
    Path::new(ROOT).join(hex::encode(digest.split::<U16>().0))
}

pub(crate) fn retry(container: &ContainerInspectResponse, state: &ContainerState) -> bool {
    let restart = container.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    matches!(restart, Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED))
        && state.error.as_deref().is_some_and(|reason| reason.contains("failed to mount local volume") && reason.contains(ROOT))
}
