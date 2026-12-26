use core::iter;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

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
        let table = machine.exec(["cat", "/proc/self/mountinfo"], &[], Privilege::User).await?;
        let mounts = parse_mount_table(&table).map_err(|source| machine.malformed("mount table", Some(source.into())))?;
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

    pub(crate) async fn mounted_at(&self, machine: &Machine, path: &Path) -> Result<bool, MachineError> {
        let table = machine.exec(["cat", "/proc/self/mountinfo"], &[], Privilege::User).await?;
        let mounts = parse_mount_table(&table).map_err(|source| machine.malformed("mount table", Some(source.into())))?;
        let Some(root) = mounts.get(path) else { return Ok(false) };
        let same = |mount: &MountInfo| mount.majmin == root.majmin;
        Ok(root.root == "/"
            && root.majmin == self.device_number
            && !is_read_only(root)
            && self.mounts.iter().all(|target| mounts.get(target).is_some_and(same))
            && mounts.values().filter(|mounted| same(mounted) && mounted.root == "/").all(|mounted| mounted.mount_point == path))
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

fn parse_mount_table(table: &[u8]) -> ProcResult<BTreeMap<PathBuf, MountInfo>> {
    Ok(MountInfos::from_buf_read(table)?.0.into_iter().map(|mount| (mount.mount_point.display().to_string().replace(r"\040", " ").into(), mount)).collect())
}

fn is_read_only(MountInfo { mount_options, super_options, .. }: &MountInfo) -> bool { [mount_options, super_options].iter().any(|options| options.contains_key("ro")) }
