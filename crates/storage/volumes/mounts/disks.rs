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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, strum::Display, strum::EnumString)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Format {
    Ext4,
    Xfs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumTryAs)]
pub enum Expected {
    Any(Format),
    Ordered(DiskFilesystem),
    Recorded(DiskFilesystem),
}

impl Expected {
    pub(super) fn on(self, device: &BlockDevice) -> Result<DiskFilesystem, MountRefusal> {
        let is_blank = device.filesystem.is_none() && device.uuid.is_none() && device.mounts.is_empty();
        match (self, DiskFilesystem::read(device)) {
            (Self::Any(format), Some(present)) if present.format == format => Ok(present),
            (Self::Ordered(filesystem) | Self::Recorded(filesystem), Some(present)) if present == filesystem => Ok(present),
            (Self::Ordered(filesystem), None) if is_blank => Ok(filesystem),
            (Self::Any(format), _) | (Self::Ordered(DiskFilesystem { format, .. }), None) => Err(MountRefusal::Unformatted(format)),
            (Self::Ordered(filesystem), Some(_)) | (Self::Recorded(filesystem), _) => Err(MountRefusal::Changed(filesystem.uuid)),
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
    fn read(device: &BlockDevice) -> Option<Self> { Some(Self { uuid: device.uuid.as_deref()?.parse().ok()?, format: device.filesystem.as_deref()?.parse().ok()? }) }

    pub(super) fn path(self) -> PathBuf { Path::new("/dev/disk/by-uuid").join(self.uuid.to_string()) }

    async fn devices(self, machine: &Machine) -> Result<Vec<Device>, MachineError> {
        const DEVICES: &str = r#"
            blkid -c /dev/null -t "UUID=$1" -o device | while read -r device; do
                number=$(mountpoint -x -- "$device") || exit
                format=$(blkid -p -s TYPE -o value -- "$device")
                linked=$(test ! "/dev/disk/by-uuid/$1" -ef "$device" || echo linked)
                printf '%s\0' "$device" "$number" "$format" "$linked"
            done"#;
        let devices = machine.records::<4>("devices of a filesystem", shell(DEVICES).args([self.uuid.to_string()])).await?.into_iter().map(|[path, number, format, linked]| Device {
            path: OsStr::from_bytes(&path).into(),
            number: String::from_utf8_lossy_owned(number),
            format: String::from_utf8_lossy_owned(format),
            is_linked: !linked.is_empty(),
        });
        Ok(devices.collect())
    }

    async fn device(self, machine: &Machine, path: &Path) -> Result<Option<Device>, VolumeError> {
        match <[Device; 1]>::try_from(self.devices(machine).await?) {
            Ok([device]) => Ok(Some(device).filter(|device| device.format == self.format.to_string())),
            Err(devices) => devices.into_iter().last().map_or(Ok(None), |device| Err(refused(machine, path, MountRefusal::Duplicate(device.path)))),
        }
    }

    pub(super) async fn is_source_of(self, machine: &Machine, mount: &MountInfo) -> Result<bool, VolumeError> {
        let is_whole = mount.root == "/" && mount.fs_type == self.format.to_string();
        Ok(is_whole && self.device(machine, &mount.mount_point).await?.is_some_and(|device| device.number == mount.majmin))
    }

    pub(super) async fn is_linked(self, machine: &Machine) -> Result<bool, MachineError> { Ok(matches!(self.devices(machine).await?.as_slice(), [Device { is_linked: true, .. }])) }

    pub(super) async fn create(self, machine: &Machine, device: &BlockDevice, path: &Path, within: Duration) -> Result<(), VolumeError> {
        const SIGNATURES: &str = r#"exec wipefs --noheadings --output TYPE -- "$1""#;
        if Self::read(device) == Some(self) {
            return Ok(());
        }
        let refused = |refusal| Err(refused(machine, path, refusal));
        let (package, [option, uuid]) = match self.format {
            Format::Ext4 => ("e2fsprogs", ["-U".to_owned(), self.uuid.to_string()]),
            Format::Xfs => ("xfsprogs", ["-m".to_owned(), format!("uuid={}", self.uuid)]),
        };
        let program = format!("mkfs.{}", self.format);
        machine.ensure_program(&program, package, within).await?;
        let creating = async {
            let holders = self.devices(machine).await?.into_iter().map(|holder| holder.path).collect::<Vec<_>>();
            match holders.iter().find(|holder| **holder != device.path).or(holders.first()) {
                Some(holder) if *holder == device.path => return Ok(()),
                Some(holder) => return refused(MountRefusal::Duplicate(holder.clone())),
                None => (),
            }
            match (BlockDevice::observe(machine).await?.contains(device), machine.exec(shell(SIGNATURES).args([&device.path])).await?.trim_ascii()) {
                (false, _) => refused(MountRefusal::Unavailable),
                (true, []) => Ok(machine.exec([program.as_str(), &option, &uuid, "--"].map(Path::new).into_iter().chain([device.path.as_path()])).await.map(drop)?),
                (true, signatures) => refused(MountRefusal::Signed(String::from_utf8_lossy(signatures).lines().collect::<Vec<_>>().join(", "))),
            }
        };
        machine.while_locked(&device.path, creating).await?
    }

    pub(super) async fn link(self, machine: &Machine, device: &BlockDevice, path: &Path) -> Result<(), VolumeError> {
        let found = self.device(machine, path).await?.filter(|found| found.number == device.device_number);
        match found.ok_or_else(|| refused(machine, path, MountRefusal::Changed(self.uuid)))? {
            Device { is_linked: true, .. } => Ok(()),
            Device { number, .. } => Ok(machine.exec(["udevadm", "trigger", "--settle", &format!("/sys/dev/block/{number}")]).await.map(drop)?),
        }
    }
}
