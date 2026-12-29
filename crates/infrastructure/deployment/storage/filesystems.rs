use core::{str, time::Duration};
use std::path::{Path, PathBuf};

use bollard::models::{ContainerInspectResponse, ContainerState, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::digest::typenum::U16;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zirbana::machine::assets::{Disk, DiskFilesystem};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_accounts::{Identity, Observation, Provider, Recorded};
use zirbana_compute::{disks, machines};
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::facts::storage::{BlockDevice, Filesystem};
use zirbana_machine::mounts::{Format, Mount};
use zirbana_provisioning::execution::{Outputs, Step};
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::record::{Record, Request};

use crate::changes::{DesiredAction, DesiredChange, machine_address};
use crate::drift::{Field, Reading};
use crate::errors::both;
use crate::state::Snapshot;
use crate::{DeploymentError, storage::refused};

// --- [VALUES] --------------------------------------------------------------------------

const MOUNT: &str = "mount";
const INITIALIZATION: &str = "initialization";
const ROOT: &str = "/var/lib/zirbana/disks";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Mounted {
    disk: Identity,
    machine: Identity,
    mount: Mount,
    device_bytes: u64,
    capacity_bytes: u64,
}

pub(crate) struct GuestDisk {
    disk: Identity,
    machine: Identity,
    guest: disks::GuestDevice,
    bytes: Option<u64>,
}

impl GuestDisk {
    pub(crate) fn of(
        address: &Address,
        provider: Provider,
        identity: &Identity,
        name: Option<&str>,
        disk: &disks::Disk,
        machine: &Observation<machines::Machine>,
    ) -> Result<Option<Self>, DeploymentError> {
        let attachment = match disk.attached.as_slice() {
            [attachment] if attachment.is_at(provider, &machine.identity.id, None) => attachment,
            [] | [_] => return Ok(None),
            _ => return Err(refused(address, "an attached filesystem needs a disk used by only one machine")),
        };
        disks::Placement { machine, interface: attachment.interface.as_deref() }.accepts(provider, identity, &machine.location).map_err(|error| refused(address, error.to_string()))?;
        let guest =
            attachment.guest_device(provider, identity, name, disk.kind.as_ref()).ok_or_else(|| refused(address, "the provider reported no guest block device identity for this attachment"))?;
        Ok(Some(Self { disk: identity.clone(), machine: machine.identity.clone(), guest, bytes: disk.bytes }))
    }

    // --- [DEVICE]

    async fn device(&self, machine: &Machine, address: &Address) -> Result<Option<BlockDevice>, DeploymentError> {
        const LINKS: &str = r#"for name do readlink -e -- "$name" || :; done"#;
        let (paths, devices) = join(machine.exec(shell(LINKS, &self.guest.links), &[], Privilege::User), BlockDevice::observe(machine)).await;
        let (paths, devices) = both(paths.map_err(DeploymentError::from), devices.map_err(DeploymentError::from))?;
        let paths = str::from_utf8(&paths).map_err(|source| machine.malformed("block device path", Some(source.into())))?;
        let by_link = |device: &BlockDevice| paths.lines().any(|path| Path::new(path) == device.path);
        let found = devices.into_iter().filter(|device| match &device.serial {
            Some(serial) if !serial.is_empty() && !self.guest.serials.is_empty() => self.guest.serials.contains(serial),
            _ => by_link(device),
        });
        found.at_most_one().map_err(|_| refused(address, "the guest reported several devices with the same identity"))
    }

    pub(crate) async fn mounted(&self, machine: &Machine, state: &Snapshot, disk: &Id<{ Kind::Disk }>) -> Result<(Recorded, Mount), DeploymentError> {
        let address = &Address::from(disk);
        let (held, mounted) = current(state, disk, None)?;
        let changed = || refused(address, "the mounted filesystem is not on the recorded provider disk");
        (self.disk == mounted.disk && self.machine == mounted.machine).ok_or_else(changed)?;
        let mount = mounted.mount;
        let device = self.device(machine, address).await?.filter(|device| device.mounts.contains(&mount.path) && Mount::filesystem(device, &mount.path, mount.format).as_ref() == Some(&mount));
        let device = device.ok_or_else(changed)?;
        Mount::available(machine, &device, &mount.path).await?.then_some((held, mount)).ok_or_else(changed)
    }

    // --- [FILESYSTEM]

    fn initialization(&self, state: &Snapshot, address: &Address, wanted: Format) -> Result<Option<Uuid>, DeploymentError> {
        let disk = Address::from(address.root().clone());
        let held = state.held(&disk)?.filter(|held| held.identity == self.disk);
        Ok(held.map(|held| initialization(state, &disk, &held, None)).transpose()?.flatten().filter(|(_, format)| *format == wanted).map(|(order, _)| order))
    }

    pub(crate) async fn prepare(&self, machine: &Machine, project: (&Name, &Name), state: &Snapshot, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let wanted: DiskFilesystem = serde_path_to_error::deserialize(step.request.work.get("format").unwrap_or(&serde_json::Value::Null))?;
        let previous: Option<Mounted> = state.output(address, MOUNT)?;
        let wanted = format(wanted);
        self.retains(address, previous.as_ref(), wanted)?;
        let path = mounted_path(project, &self.disk);
        let declared: Option<Size> = step.request.work.get("size").map(serde_path_to_error::deserialize).transpose()?.flatten();
        let bytes = self.bytes.into_iter().chain(declared.map(|size| size.0.get())).max();
        let initialize = self.initialization(state, address, wanted)?;
        step.bounded(wanted.install(machine, step.remaining()?)).await??;
        let mut rescanned = None;
        let device = loop {
            match step.bounded(self.device(machine, address)).await?? {
                Some(device) if bytes.is_none_or(|bytes| device.size_bytes >= bytes) => break device,
                Some(device) if rescanned.as_ref() != Some(&device.path) => {
                    step.bounded(device.rescan(machine)).await??;
                    rescanned = Some(device.path);
                }
                _ => (),
            }
            step.pause(Duration::from_secs(1)).await?;
        };
        let (mount, filesystem) = step.bounded(Mount::prepare(machine, &device, &path, wanted, previous.as_ref().map(|held| &held.mount), initialize)).await??;
        let held = Mounted { disk: self.disk.clone(), machine: self.machine.clone(), mount, device_bytes: device.size_bytes, capacity_bytes: filesystem.capacity_bytes };
        Ok(Outputs::default().with(MOUNT, &held)?)
    }

    pub(crate) async fn observe(&self, machine: &Machine, project: (&Name, &Name), disk: &Disk, state: &Snapshot) -> Result<(Result<bool, DeploymentError>, Vec<Field>), DeploymentError> {
        let address = &Address::from(&disk.id).child(Segment::Filesystem);
        let wanted = format(disk.filesystem.ok_or_else(|| refused(address, "no filesystem is declared"))?);
        let previous: Option<Mounted> = state.output(address, MOUNT)?;
        let path = mounted_path(project, &self.disk);
        let block = self.device(machine, address).await?;
        let previous = previous.as_ref();
        let observed = block.as_ref();
        let initial = self.initialization(state, address, wanted)?;
        let is_mounted = observed.is_some_and(|device| device.mounts.contains(&path));
        let field = |name, declared, recorded: Option<serde_json::Value>, live: Option<serde_json::Value>| Field::compared(name, [declared, recorded.into(), live.into()]);
        let mut evidence = [
            field(
                "format",
                json!(wanted.to_string()).into(),
                previous.map(|held| json!(held.mount.format.to_string())),
                observed.and_then(|device| device.filesystem.as_ref()).map(|kind| json!(kind)),
            ),
            field("uuid", initial.map_or(Reading::Unknown, |id| json!(id).into()), previous.map(|held| json!(held.mount.uuid)), observed.and_then(|device| device.uuid.as_ref()).map(|id| json!(id))),
            field("mount", json!(path).into(), previous.map(|held| json!(held.mount.path)), is_mounted.then(|| json!(path))),
            field("deviceBytes", self.bytes.map_or(Reading::Unknown, |bytes| json!(bytes).into()), previous.map(|held| json!(held.device_bytes)), observed.map(|device| json!(device.size_bytes))),
            Field::compared("readOnly", [json!(false).into(), previous.map_or(Reading::Unknown, |_| json!(false).into()), observed.map_or(Reading::Unknown, |device| json!(device.read_only).into())]),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let standing = async {
            self.retains(address, previous, wanted)?;
            let Some(device) = observed else { return Ok(false) };
            Mount::available(machine, device, &path).await?.ok_or_else(|| refused(address, "the device must be a writable whole disk with no other root mounts"))?;
            let matched = match (Mount::filesystem(device, &path, wanted), previous) {
                (Some(now), Some(held)) if now == held.mount => held,
                (_, Some(_)) => return Err(refused(address, "the UUID or type of the recorded filesystem changed")),
                (Some(mount), None) if initial.is_none_or(|id| id == mount.uuid) => return Ok(false),
                (Some(_), None) => return Err(refused(address, "the filesystem UUID differs from the disk order")),
                (None, None) if device.filesystem.is_none() && initial.is_some() => return Ok(false),
                (None, None) => return Err(refused(address, "the disk needs an existing filesystem of the declared type")),
            };
            let same_device = (&self.machine, device.size_bytes) == (&matched.machine, matched.device_bytes);
            let persisted =
                (is_mounted && same_device && self.bytes.is_none_or(|bytes| device.size_bytes >= bytes)).then(|| join(Filesystem::observe(machine, &path), matched.mount.persists(machine, device)));
            let Some((mount, configured)) = OptionFuture::from(persisted).await else { return Ok(false) };
            let (mount, configured) = both(mount.map_err(DeploymentError::from), configured.map_err(DeploymentError::from))?;
            evidence.extend(Field::compared("persistent", [json!(true).into(), json!(true).into(), json!(configured).into()]));
            evidence.extend(
                (mount.capacity_bytes < matched.capacity_bytes)
                    .then(|| Field::compared("capacityBytes", [Reading::Unknown, json!(matched.capacity_bytes).into(), json!(mount.capacity_bytes).into()]))
                    .flatten(),
            );
            Ok(configured && mount.mount == path && !mount.read_only && mount.capacity_bytes >= matched.capacity_bytes)
        }
        .await;
        Ok((standing, evidence))
    }

    fn retains(&self, address: &Address, previous: Option<&Mounted>, format: Format) -> Result<(), DeploymentError> {
        previous
            .is_none_or(|held| held.disk == self.disk && held.mount.format == format)
            .ok_or_else(|| refused(address, "the recorded disk or filesystem type changed. Restore the declaration or use a new address"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ORDERS]

pub(super) fn record_initialization(state: &Snapshot, held: &Recorded, step: &Step<'_, Address, DeploymentError>, outputs: Outputs) -> Result<Outputs, DeploymentError> {
    let initial = initialization(state, &step.change.address, held, Some(&step.request))?;
    Ok(outputs.with(INITIALIZATION, &initial)?)
}

fn initialization(state: &Snapshot, disk: &Address, held: &Recorded, ordering: Option<&Request<Address>>) -> Result<Option<(Uuid, Format)>, DeploymentError> {
    let initial = state.output::<Option<(Uuid, Format)>>(disk, INITIALIZATION)?.flatten().filter(|(order, _)| Some(*order) == held.owner);
    let recorded = state.record(disk).into_iter().flat_map(Record::requests);
    let ordered = ordering.into_iter().chain(recorded).find(|order| Some(order.id) == held.owner);
    let format =
        ordered.filter(|order| order.action == Action::Create && order.work.get("snapshot").is_none_or(serde_json::Value::is_null)).and_then(|order| Some((order.id, order.work.get("filesystem")?)));
    Ok(initial.or(format.map(|(id, format)| serde_path_to_error::deserialize::<_, Option<Format>>(format).map(|format| format.map(|format| (id, format)))).transpose()?.flatten()))
}

pub(crate) fn change(disk: &Disk) -> Option<DesiredChange> {
    let format = disk.filesystem.filter(|_| !disk.detached)?;
    let address = Address::from(&disk.id);
    let work = json!({ "format": format, "size": disk.size, "on": disk.on });
    Some(DesiredChange::new(address.child(Segment::Filesystem), DesiredAction::Supplied(Action::Create), work).needing([
        address.clone(),
        address.child(Segment::Attachment),
        Address::from(&disk.on),
        machine_address(disk.on.name(), Some(Segment::Runtime)),
    ]))
}

// --- [MOUNTS]

fn on_machine(state: &Snapshot, address: &Address, machine: &Recorded) -> Result<Option<(Recorded, Mounted)>, DeploymentError> {
    let active = state.record(address).and_then(|record| record.standing.as_ref()).is_some_and(|order| order.work.get("filesystem").is_some_and(|format| !format.is_null()));
    let disk = state.held(address)?;
    let filesystem: Option<Mounted> = state.output(&address.child(Segment::Filesystem), MOUNT)?;
    Ok(disk.zip(filesystem).filter(|(disk, held)| active && held.machine == machine.identity && held.disk == disk.identity))
}

pub(super) fn boot_mount(state: &Snapshot, address: &Address, machine: &Recorded) -> Result<Option<Mount>, DeploymentError> { Ok(on_machine(state, address, machine)?.map(|(_, held)| held.mount)) }

pub(crate) fn volume_mount(state: &Snapshot, disk: &Id<{ Kind::Disk }>, on: &Name) -> Result<(Recorded, Mount), DeploymentError> {
    let (held, filesystem) = current(state, disk, Some(on))?;
    Ok((held, filesystem.mount))
}

fn current(state: &Snapshot, disk: &Id<{ Kind::Disk }>, on: Option<&Name>) -> Result<(Recorded, Mounted), DeploymentError> {
    let address = &Address::from(disk);
    let missing = || refused(address, "the disk has no recorded filesystem mounted on its current machine");
    let attached = super::attached(address, state)?.filter(|held| on.is_none_or(|name| held.machine.name() == name)).ok_or_else(missing)?;
    let machine = state.held(&(&attached.machine).into())?.filter(|held| held == &attached.object).ok_or_else(missing)?;
    on_machine(state, address, &machine)?.ok_or_else(missing)
}

fn mounted_path((backend, environment): (&Name, &Name), disk: &Identity) -> PathBuf {
    let digest = Sha256::digest(format!("{backend}\0{environment}\0{}\0{}", disk.id, disk.immutable));
    Path::new(ROOT).join(hex::encode(digest.split::<U16>().0))
}

pub(crate) fn retry(held: &ContainerInspectResponse, state: &ContainerState) -> bool {
    let restart = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    matches!(restart, Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED))
        && state.error.as_deref().is_some_and(|reason| reason.contains("failed to mount local volume") && reason.contains(ROOT))
}

const fn format(filesystem: DiskFilesystem) -> Format {
    match filesystem {
        DiskFilesystem::Ext4 => Format::Ext4,
        DiskFilesystem::Xfs => Format::Xfs,
    }
}
