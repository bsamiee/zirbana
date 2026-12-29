use core::{convert::identity, time::Duration};
use std::path::{Path, PathBuf};

use futures::future::join;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_terminal::process::ExitStatus;

use crate::commands::{Privilege, shell};
use crate::facts::storage::{BlockDevice, Filesystem, mount_table};
use crate::files::Node;
use crate::units::{Unit, Units};
use crate::{Machine, MachineError};

// --- [MODULES] -------------------------------------------------------------------------

mod directories;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Format {
    Ext4,
    Xfs,
}

impl Format {
    pub async fn install(self, machine: &Machine, within: Duration) -> Result<(), MachineError> {
        let (package, program) = match self {
            Self::Ext4 => ("e2fsprogs", "resize2fs"),
            Self::Xfs => ("xfsprogs", "xfs_growfs"),
        };
        machine.ensure_program(program, package, within).await
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expected {
    Any,
    Ordered(Uuid),
    Recorded(Mount),
}

struct Device {
    number: String,
    format: String,
    is_linked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub path: PathBuf,
    pub uuid: Uuid,
    pub format: Format,
}

impl Mount {
    // --- [SELECTION]

    #[must_use]
    pub fn filesystem(device: &BlockDevice, path: &Path, format: Format) -> Option<Self> {
        let uuid = device.uuid.as_deref()?.parse().ok()?;
        (device.filesystem.as_deref()? == format.to_string()).then(|| Self { path: path.to_owned(), uuid, format })
    }

    pub async fn available(machine: &Machine, device: &BlockDevice, path: &Path) -> Result<bool, MachineError> {
        Ok(device.kind == "disk"
            && !device.read_only
            && device.children.is_empty()
            && (device.mounts.is_empty() || device.mounts.iter().any(|mounted| mounted == path) && device.mounted_at(machine, path).await?))
    }

    // --- [PREPARATION]

    pub async fn prepare(machine: &Machine, device: &BlockDevice, path: &Path, format: Format, expected: Expected) -> Result<(Self, Filesystem), MachineError> {
        let refuse = |reason| machine.failed(format!("mount `{}` at `{}`: {reason}", device.path.display(), path.display()), None);
        Self::available(machine, device, path).await?.ok_or_else(|| refuse("the device must be a writable whole disk with no other root mounts"))?;
        let is_blank = device.filesystem.is_none() && device.uuid.is_none() && device.mounts.is_empty();
        let mount = match (Self::filesystem(device, path, format), expected) {
            (Some(mount), Expected::Any) => mount,
            (Some(mount), Expected::Ordered(uuid)) if mount.uuid == uuid => mount,
            (Some(mount), Expected::Recorded(recorded)) if mount == recorded => mount,
            (None, Expected::Ordered(uuid)) if is_blank => {
                let mount = Self { path: path.to_owned(), uuid, format };
                mount.create(machine, device).await?;
                mount
            }
            (Some(_), Expected::Ordered(_)) => return Err(refuse("the filesystem UUID differs from the disk order")),
            (Some(_) | None, Expected::Recorded(_)) => return Err(refuse("the recorded filesystem is missing or has changed")),
            (None, Expected::Any | Expected::Ordered(_)) => return Err(refuse("the disk needs an existing filesystem of the declared type")),
        };
        mount.attach(machine, device).await?;
        device.mounted_at(machine, path).await?.ok_or_else(|| refuse("the mount points to another device"))?;
        let grow = match format {
            Format::Ext4 => shell(r#"exec resize2fs -- "$1""#, [&device.path]),
            Format::Xfs => shell(r#"exec xfs_growfs -- "$1""#, [path]),
        };
        machine.exec(grow, &[], Privilege::Root).await?;
        let mounted = Filesystem::observe(machine, path).await?;
        (!mounted.read_only && mounted.mount == path).ok_or_else(|| refuse("the filesystem is not mounted read-write"))?;
        Ok((mount, mounted))
    }

    async fn create(&self, machine: &Machine, device: &BlockDevice) -> Result<(), MachineError> {
        let refuse = |reason: &str| machine.failed(format!("create a filesystem on `{}`: {reason}", device.path.display()), None);
        let creating = async {
            let reply = machine.run(shell(r#"exec blkid -c /dev/null -t "UUID=$1" -o device"#, [self.uuid.to_string()]), &[], Privilege::Root).await?;
            match reply.status {
                ExitStatus::Exited(2) => (),
                _ => {
                    let devices = machine.require_success(reply, || format!("find filesystem `{}`", self.uuid))?;
                    let holder = String::from_utf8_lossy(devices.trim_ascii());
                    return (Path::new(&*holder) == device.path).ok_or_else(|| refuse(&format!("`{holder}` already has UUID {}", self.uuid)));
                }
            }
            BlockDevice::observe(machine).await?.contains(device).ok_or_else(|| refuse("the device changed"))?;
            let signatures = machine.exec(shell(r#"exec wipefs --noheadings --output TYPE -- "$1""#, [&device.path]), &[], Privilege::Root).await?;
            signatures.trim_ascii().is_empty().ok_or_else(|| refuse(&format!("it has signatures of {}", String::from_utf8_lossy(signatures.trim_ascii()))))?;
            let make = match self.format {
                Format::Ext4 => r#"exec mkfs.ext4 -U "$1" -- "$2""#,
                Format::Xfs => r#"exec mkfs.xfs -m uuid="$1" -- "$2""#,
            };
            machine.exec(shell(make, [Path::new(&self.uuid.to_string()), &device.path]), &[], Privilege::Root).await.map(drop)
        };
        machine.while_locked(&device.path, Privilege::Root, creating, identity).await
    }

    async fn attach(&self, machine: &Machine, device: &BlockDevice) -> Result<(), MachineError> {
        let refuse = |reason| machine.failed(format!("mount a filesystem at `{}`: {reason}", self.path.display()), None);
        let (units, _) = self.units(machine).await?;
        match self.device_on(machine, device).await? {
            Device { is_linked: true, .. } => (),
            Device { number, .. } => drop(machine.exec(["udevadm", "trigger", "--settle", &format!("/sys/dev/block/{number}")], &[], Privilege::Root).await?),
        }
        match mount_table(machine).await?.get(&self.path) {
            Some(mounted) if mounted.fs_type == "autofs" || mounted.majmin == device.device_number => (),
            Some(_) => return Err(refuse("another filesystem is mounted there")),
            None => match machine.observe::<()>([self.path.as_path()], Privilege::Root).await?.remove(&self.path) {
                None => (),
                Some(Node::Folder) => {
                    let entry = machine.exec(shell(r#"exec find "$1" -mindepth 1 -maxdepth 1 -print -quit"#, [&self.path]), &[], Privilege::Root).await?;
                    entry.is_empty().ok_or_else(|| refuse("the folder has contents"))?;
                }
                Some(Node::File(_) | Node::Link { .. } | Node::Other) => return Err(refuse("the path is no folder")),
            },
        }
        units.install(machine).await?;
        units.start(machine).await
    }

    // --- [BOOT]

    pub async fn persists(&self, machine: &Machine, device: &BlockDevice) -> Result<bool, MachineError> {
        let (device, units) = join(self.device_on(machine, device), self.units(machine)).await;
        Ok(device?.is_linked && units?.0.are_installed(machine).await?)
    }

    pub async fn release(&self, machine: &Machine) -> Result<(), MachineError> {
        match self.units(machine).await? {
            (units, true) => {
                units.remove(machine).await?;
                machine.remove_empty([self.path.as_path()], Privilege::Root).await
            }
            (_, false) => Ok(()),
        }
    }

    pub async fn disable(&self, machine: &Machine) -> Result<(), MachineError> {
        match self.units(machine).await? {
            (units, true) => units.disable(machine).await,
            (_, false) => Ok(()),
        }
    }

    async fn units(&self, machine: &Machine) -> Result<(Units, bool), MachineError> {
        let path = self.path.to_str().filter(|path| self.path.is_absolute() && !path.contains(['\n', '\r'])).ok_or_else(|| machine.malformed("absolute mount path", None))?;
        let name = machine.exec(["systemd-escape", "--path", "--", path], &[], Privilege::User).await?;
        let name = str::from_utf8(&name).map_err(|source| machine.malformed("mount unit name", Some(source.into())))?.trim_ascii();
        let path = path.replace('%', "%%");
        let units = vec![
            Unit { name: format!("{name}.automount"), settings: format!("[Unit]\nBefore=docker.service\n\n[Automount]\nWhere={path}\n"), targets: &["local-fs.target", "docker.service"] },
            Unit {
                name: format!("{name}.mount"),
                settings: format!("[Mount]\nWhat=/dev/disk/by-uuid/{}\nWhere={path}\nType={}\nOptions=nofail\n", self.uuid, self.format),
                targets: &["local-fs.target"],
            },
        ];
        let paths = units.iter().map(Unit::path).collect::<Vec<_>>();
        let nodes = machine.observe::<[u8; 32]>(paths.iter().map(PathBuf::as_path), Privilege::Root).await?;
        let foreign = units.iter().find(|unit| nodes.get(&unit.path()).is_some_and(|node| !node.matches(&unit.content())));
        foreign.map_or(Ok(()), |unit| Err(machine.failed(format!("change `{}`, which holds other settings", unit.path().display()), None)))?;
        Ok((Units(units), !nodes.is_empty()))
    }

    // --- [DEVICE]

    async fn device(&self, machine: &Machine) -> Result<Device, MachineError> {
        const DEVICE: &str = r#"
            set -e
            device=$(blkid -c /dev/null -t "UUID=$1" -o device)
            mountpoint -x -- "$device"
            blkid -p -s TYPE -o value -- "$device"
            test ! "/dev/disk/by-uuid/$1" -ef "$device" || echo linked"#;
        let reply = machine.exec(shell(DEVICE, [self.uuid.to_string()]), &[], Privilege::Root).await;
        let reply = reply.map_err(|source| machine.failed(format!("find the sole device with filesystem UUID {}", self.uuid), Some(source.into())))?;
        match str::from_utf8(&reply).map_or_default(|reply| reply.lines().collect::<Vec<_>>()).as_slice() {
            [number, format, linked @ ..] => Ok(Device { number: (*number).to_owned(), format: (*format).to_owned(), is_linked: !linked.is_empty() }),
            [] | [_] => Err(machine.malformed("device of a filesystem", None)),
        }
    }

    async fn device_on(&self, machine: &Machine, expected: &BlockDevice) -> Result<Device, MachineError> {
        let device = self.device(machine).await?;
        (device.number == expected.device_number && device.format == self.format.to_string())
            .then_some(device)
            .ok_or_else(|| machine.failed(format!("find filesystem {} at `{}`", self.uuid, expected.path.display()), None))
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use directories::Directories;
