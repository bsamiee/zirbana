use core::iter;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use futures::future::join;
use itertools::Itertools;
use procfs_core::process::{MountInfo, MountInfos};
use procfs_core::{FromBufRead, ProcResult};
use serde::{Deserialize, Serialize};
use serde_with::{VecSkipError, serde_as};

use crate::commands::{Privilege, shell};
use crate::{errors::MachineError, machine::Machine};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
    pub device: String,
    pub kind: String,
    pub mount: PathBuf,
    pub read_only: bool,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
}

impl Filesystem {
    pub async fn observe(machine: &Machine, path: &Path) -> Result<Self, MachineError> {
        const READ: &str = r#"timeout -s KILL 5 stat -f -c '%S %b %f %a %c %d' -- "$1" && readlink -f -- "$1" && exec cat /proc/self/mountinfo"#;
        let reply = machine.exec(shell(READ, [path]), &[], Privilege::User).await?;
        let reply = String::from_utf8_lossy(&reply);
        reply
            .splitn(3, '\n')
            .collect_array()
            .and_then(|[sizes, resolved, table]| {
                let mut mounts = parse_mount_table(table.as_bytes()).ok()?;
                Self::from_mount_and_stat(Path::new(resolved).ancestors().find_map(|folder| mounts.remove_entry(folder))?, sizes)
            })
            .ok_or_else(|| machine.malformed(format!("filesystem at `{}`", path.display()), None))
    }

    pub async fn local(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        const SIZES: &str = r#"for path do timeout -s KILL 5 stat -f -c '%S %b %f %a %c %d' -- "$path" 2>/dev/null || echo; done"#;
        let mounts = mount_table(machine).await?;
        let is_disk = |(path, mount): &(PathBuf, MountInfo)| path == Path::new("/") || mount.fs_type == "zfs" || mount.mount_source.as_ref().is_some_and(|source| source.starts_with("/dev/"));
        let disks = mounts.into_iter().filter(is_disk).sorted_by_key(|(_, mount)| is_read_only(mount)).unique_by(|(_, mount)| mount.majmin.clone()).collect::<Vec<_>>();
        let sizes = machine.exec(shell(SIZES, disks.iter().map(|(path, _)| path)), &[], Privilege::User).await?;
        let filesystems = iter::zip(disks, String::from_utf8_lossy(&sizes).lines()).filter_map(|(disk, sizes)| Self::from_mount_and_stat(disk, sizes)).collect::<Vec<_>>();
        (!filesystems.is_empty()).then_some(filesystems).ok_or_else(|| machine.malformed("filesystem sizes", None))
    }

    #[must_use]
    pub const fn writable_bytes(&self) -> u64 { if self.read_only || (self.total_inodes > 0 && self.free_inodes == 0) { 0 } else { self.available_bytes } }

    fn from_mount_and_stat((path, mount): (PathBuf, MountInfo), sizes: &str) -> Option<Self> {
        let sizes = sizes.split(' ').map_while(|size| size.parse::<i128>().ok()).map(|size| u64::try_from(size).ok());
        let [Some(unit), Some(capacity), Some(free), available, Some(total_inodes), free_inodes] = sizes.collect_array()? else { return None };
        let read_only = is_read_only(&mount);
        Some(Self {
            device: mount.mount_source.unwrap_or_default(),
            kind: mount.fs_type,
            mount: path,
            read_only,
            capacity_bytes: capacity.saturating_mul(unit),
            free_bytes: free.saturating_mul(unit),
            available_bytes: available.unwrap_or(0).saturating_mul(unit),
            total_inodes,
            free_inodes: free_inodes.unwrap_or(total_inodes),
        })
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDevice {
    pub path: PathBuf,
    #[serde(rename(deserialize = "maj:min"))]
    pub device_number: String,
    #[serde(rename(deserialize = "type"))]
    pub kind: String,
    #[serde(rename(deserialize = "size"))]
    pub size_bytes: u64,
    #[serde(rename(deserialize = "ro"))]
    pub read_only: bool,
    #[serde(rename(deserialize = "fstype"))]
    pub filesystem: Option<String>,
    pub uuid: Option<String>,
    #[serde(rename(deserialize = "partuuid"))]
    pub partition_uuid: Option<String>,
    #[serde_as(deserialize_as = "VecSkipError<_>")]
    #[serde(rename(deserialize = "mountpoints"))]
    pub mounts: Vec<PathBuf>,
    pub serial: Option<String>,
    pub wwn: Option<String>,
    pub hctl: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Self>,
}

impl BlockDevice {
    pub async fn observe(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        #[derive(Deserialize)]
        struct Report {
            blockdevices: Vec<BlockDevice>,
        }
        const COLUMNS: &str = "PATH,MAJ:MIN,TYPE,SIZE,RO,FSTYPE,UUID,PARTUUID,MOUNTPOINTS,SERIAL,WWN,HCTL";
        let reply = machine.exec(["lsblk", "--json", "--bytes", "--tree", "--output", COLUMNS], &[], Privilege::User).await?;
        machine.decode("Linux block devices", &reply).map(|Report { blockdevices }| blockdevices)
    }

    pub async fn find(machine: &Machine, links: &[PathBuf], serials: &[String]) -> Result<Option<Self>, MachineError> {
        const LINKS: &str = r#"for name do readlink -e -- "$name" || :; done"#;
        let (targets, devices) = join(machine.exec(shell(LINKS, links), &[], Privilege::User), Self::observe(machine)).await;
        let targets = targets?;
        let is_linked = |device: &Self| targets.split(|byte| *byte == b'\n').any(|target| Path::new(OsStr::from_bytes(target)) == device.path);
        let found = devices?.into_iter().filter(|device| match &device.serial {
            Some(serial) if !serial.is_empty() && !serials.is_empty() => serials.contains(serial),
            Some(_) | None => is_linked(device),
        });
        found.at_most_one().map_err(|_| machine.malformed("block devices, as several have the same identity", None))
    }

    pub(crate) async fn mounted_at(&self, machine: &Machine, path: &Path) -> Result<bool, MachineError> {
        let mounts = mount_table(machine).await?;
        let Some(root) = mounts.get(path) else { return Ok(false) };
        let is_on_device = |mount: &MountInfo| mount.majmin == self.device_number;
        Ok(root.root == "/"
            && is_on_device(root)
            && !is_read_only(root)
            && self.mounts.iter().all(|target| mounts.get(target).is_some_and(is_on_device))
            && mounts.iter().filter(|(_, mounted)| is_on_device(mounted) && mounted.root == "/").all(|(target, _)| target == path))
    }

    pub async fn rescan(&self, machine: &Machine) -> Result<(), MachineError> {
        const RESCAN: &str = r#"
            for control in "$1"/rescan "$1"/rescan_controller; do
                test -w "$control" && { printf '1\n' > "$control"; exit "$?"; }
            done
            exit 0"#;
        let device = Path::new("/sys/class/block").join(self.path.file_name().unwrap_or_default()).join("device");
        machine.exec(shell(RESCAN, [&device]), &[], Privilege::Root).await.map(drop)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn mount_table(machine: &Machine) -> Result<BTreeMap<PathBuf, MountInfo>, MachineError> {
    let table = machine.exec(["cat", "/proc/self/mountinfo"], &[], Privilege::User).await?;
    parse_mount_table(&table).map_err(|source| machine.malformed("mount table", Some(source.into())))
}

fn parse_mount_table(table: &[u8]) -> ProcResult<BTreeMap<PathBuf, MountInfo>> {
    const ESCAPES: [(&str, &str); 4] = [(r"\040", " "), (r"\011", "\t"), (r"\012", "\n"), (r"\134", r"\")];
    let target = |mount: &MountInfo| ESCAPES.iter().fold(mount.mount_point.display().to_string(), |path, (escape, character)| path.replace(escape, character));
    Ok(MountInfos::from_buf_read(table)?.0.into_iter().map(|mount| (target(&mount).into(), mount)).collect())
}

fn is_read_only(MountInfo { mount_options, super_options, .. }: &MountInfo) -> bool { [mount_options, super_options].iter().any(|options| options.contains_key("ro")) }
