use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::facts::storage::{BlockDevice, MountInfo};
use zirbana_machine::{Machine, MachineError};

use super::refused;
use crate::errors::{MountRefusal, VolumeError};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Format {
    Ext4,
    Xfs,
}

impl Format {
    const fn package(self) -> (&'static str, &'static str) {
        match self {
            Self::Ext4 => ("mkfs.ext4", "e2fsprogs"),
            Self::Xfs => ("mkfs.xfs", "xfsprogs"),
        }
    }

    const fn creation(self) -> &'static str {
        match self {
            Self::Ext4 => r#"exec mkfs.ext4 -U "$1" -- "$2""#,
            Self::Xfs => r#"exec mkfs.xfs -m uuid="$1" -- "$2""#,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expected {
    Any(Format),
    Ordered(DiskFilesystem),
    Recorded(DiskFilesystem),
}

impl Expected {
    pub(super) const fn format(self) -> Format {
        match self {
            Self::Any(format) | Self::Ordered(DiskFilesystem { format, .. }) | Self::Recorded(DiskFilesystem { format, .. }) => format,
        }
    }
}

struct Device {
    path: PathBuf,
    number: String,
    format: String,
    is_linked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskFilesystem {
    pub uuid: Uuid,
    pub format: Format,
}

impl DiskFilesystem {
    #[must_use]
    pub fn read(device: &BlockDevice, format: Format) -> Option<Self> {
        let uuid = device.uuid.as_deref()?.parse().ok()?;
        (device.filesystem.as_deref()? == format.to_string()).then_some(Self { uuid, format })
    }

    pub(super) fn path(self) -> PathBuf { Path::new("/dev/disk/by-uuid").join(self.uuid.to_string()) }

    pub(super) fn is_source_of(self, mount: &MountInfo) -> bool { mount.root == "/" && mount.fs_type == self.format.to_string() }

    async fn devices(self, machine: &Machine) -> Result<Vec<Device>, MachineError> {
        const DEVICES: &str = r#"
            blkid -c /dev/null -t "UUID=$1" -o device | while read -r device; do
                number=$(mountpoint -x -- "$device") || exit
                format=$(blkid -p -s TYPE -o value -- "$device")
                linked=$(test ! "/dev/disk/by-uuid/$1" -ef "$device" || echo linked)
                printf '%s\0' "$device" "$number" "$format" "$linked"
            done"#;
        let reply = machine.exec(shell(DEVICES).args([self.uuid.to_string()])).await?;
        let devices = machine.records::<4>("devices of a filesystem", &reply)?.into_iter().map(|[path, number, format, linked]| Device {
            path: OsStr::from_bytes(path).into(),
            number: String::from_utf8_lossy(number).into_owned(),
            format: String::from_utf8_lossy(format).into_owned(),
            is_linked: !linked.is_empty(),
        });
        Ok(devices.collect())
    }

    async fn device(self, machine: &Machine) -> Result<Result<Option<Device>, MountRefusal>, MachineError> {
        Ok(match <[Device; 1]>::try_from(self.devices(machine).await?) {
            Ok([device]) => Ok(Some(device).filter(|device| device.format == self.format.to_string())),
            Err(devices) => devices.into_iter().last().map_or(Ok(None), |device| Err(MountRefusal::Duplicate(device.path))),
        })
    }

    pub(super) async fn is_on(self, machine: &Machine, number: &str) -> Result<Result<bool, MountRefusal>, MachineError> {
        Ok(self.device(machine).await?.map(|device| device.is_some_and(|device| device.number == number)))
    }

    pub(super) async fn is_linked(self, machine: &Machine) -> Result<bool, MachineError> { Ok(self.device(machine).await?.is_ok_and(|device| device.is_some_and(|device| device.is_linked))) }

    pub(super) async fn create(self, machine: &Machine, device: &BlockDevice, path: &Path, within: Duration) -> Result<(), VolumeError> {
        const SIGNATURES: &str = r#"exec wipefs --noheadings --output TYPE -- "$1""#;
        let refused = |refusal| Err(refused(machine, path, refusal));
        let (program, package) = self.format.package();
        machine.ensure_program(program, package, within).await?;
        let creating = async {
            let holders = self.devices(machine).await?.into_iter().map(|holder| holder.path).collect::<Vec<_>>();
            match holders.iter().find(|holder| **holder != device.path).or(holders.first()) {
                Some(holder) if *holder == device.path => return Ok(()),
                Some(holder) => return refused(MountRefusal::Duplicate(holder.clone())),
                None => (),
            }
            match (BlockDevice::observe(machine).await?.contains(device), machine.exec(shell(SIGNATURES).args([&device.path])).await?.trim_ascii()) {
                (false, _) => refused(MountRefusal::Unavailable),
                (true, []) => Ok(machine.exec(shell(self.format.creation()).args([Path::new(&self.uuid.to_string()), &device.path])).await.map(drop)?),
                (true, signatures) => refused(MountRefusal::Signed(String::from_utf8_lossy(signatures).lines().collect::<Vec<_>>().join(", "))),
            }
        };
        machine.while_locked(&device.path, creating, VolumeError::from).await
    }

    pub(super) async fn link(self, machine: &Machine, device: &BlockDevice, path: &Path) -> Result<(), VolumeError> {
        match self.device(machine).await?.map_err(|refusal| refused(machine, path, refusal))? {
            Some(Device { number, is_linked: true, .. }) if number == device.device_number => Ok(()),
            Some(Device { number, .. }) if number == device.device_number => Ok(machine.exec(["udevadm", "trigger", "--settle", &format!("/sys/dev/block/{number}")]).await.map(drop)?),
            Some(_) | None => Err(refused(machine, path, MountRefusal::Changed(self.uuid))),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const fn is_blank(device: &BlockDevice) -> bool { device.filesystem.is_none() && device.uuid.is_none() && device.mounts.is_empty() }
