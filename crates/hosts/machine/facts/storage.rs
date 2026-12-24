use core::num::NonZero;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_with::json::JsonString;
use serde_with::{BoolFromInt, DisplayFromStr, PickFirst, serde_as};

use super::Fact;
use crate::commands::Privilege;
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
    pub id: u64,
    pub kind: String,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
    pub mount: Fact<Mount>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mount {
    pub target: PathBuf,
    pub source: String,
    pub options: String,
}

impl Filesystem {
    pub async fn observe(machine: &Machine, path: &Path) -> Result<Self, MachineError> {
        #[derive(Deserialize)]
        struct Capacity {
            id: String,
            kind: String,
            unit: NonZero<u64>,
            total: u64,
            free: u64,
            available: i128,
            total_inodes: u64,
            free_inodes: u64,
        }
        #[derive(Deserialize)]
        struct Report {
            filesystems: [Mount; 1],
        }
        const CAPACITY: &str = r#"exec stat -f -c '{"id":"%i","kind":"%T","unit":%S,"total":%b,"free":%f,"available":%a,"total_inodes":%c,"free_inodes":%d}' -- "$1""#;
        const MOUNT: &str = r#"exec findmnt --first-only --json --target "$1" --output TARGET,SOURCE,OPTIONS"#;
        let subject = format!("filesystem at `{}`", path.display());
        let [capacity, mount] = machine.batch([CAPACITY, MOUNT], [path.as_os_str()]).await?.map(|output| machine.require_success(output, || format!("read the {subject}")));
        let Capacity { id, kind, unit, total, free, available, total_inodes, free_inodes } = machine.decode(&subject, &capacity?)?;
        let invalid = || machine.malformed(&subject, None);
        let available = u64::try_from(available.max(0)).ok().filter(|&available| available <= free && free <= total && free_inodes <= total_inodes).ok_or_else(invalid)?;
        let bytes = |count: u64| count.checked_mul(unit.get()).ok_or_else(invalid);
        Ok(Self {
            id: u64::from_str_radix(&id, 16).map_err(|source| machine.malformed(&subject, Some(source.into())))?,
            kind,
            capacity_bytes: bytes(total)?,
            free_bytes: bytes(free)?,
            available_bytes: bytes(available)?,
            total_inodes,
            free_inodes,
            mount: mount.and_then(|output| machine.decode(&subject, &output)).map(|Report { filesystems: [mount] }| mount).into(),
        })
    }

    #[must_use]
    pub fn writable_bytes(&self) -> Option<u64> {
        let access = self.mount.0.as_ref().ok()?.options.split(',').find(|option| matches!(*option, "ro" | "rw"))?;
        Some(if access == "ro" || (self.total_inodes > 0 && self.free_inodes == 0) { 0 } else { self.available_bytes })
    }
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDevice {
    pub path: PathBuf,
    #[serde(rename(deserialize = "type"))]
    pub kind: String,
    #[serde_as(deserialize_as = "PickFirst<(_, DisplayFromStr)>")]
    #[serde(rename(deserialize = "size"))]
    pub size_bytes: u64,
    #[serde_as(deserialize_as = "PickFirst<(_, BoolFromInt, DisplayFromStr, JsonString<BoolFromInt>)>")]
    #[serde(rename(deserialize = "ro"))]
    pub read_only: bool,
    #[serde(rename(deserialize = "fstype"))]
    pub filesystem: Option<String>,
    pub uuid: Option<String>,
    #[serde(rename(deserialize = "partuuid"))]
    pub partition_uuid: Option<String>,
    #[serde(rename(deserialize = "mountpoints"))]
    pub mounts: Vec<Option<PathBuf>>,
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
        const COLUMNS: &str = "PATH,TYPE,SIZE,RO,FSTYPE,UUID,PARTUUID,MOUNTPOINTS,SERIAL,WWN,HCTL";
        let reply = machine.exec(["env", "LC_ALL=C", "lsblk", "--json", "--bytes", "--tree", "--output", COLUMNS], &[], Privilege::User).await?;
        machine.decode("Linux block devices", &reply).map(|Report { blockdevices }| blockdevices)
    }
}
