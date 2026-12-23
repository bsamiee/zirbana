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
        const CAPACITY: &str = r#"exec stat -f -c '%i %S %b %f %a %c %d %T' -- "$1""#;
        const MOUNT: &str = r#"exec findmnt --first-only --json --target "$1" --output TARGET,SOURCE,OPTIONS"#;
        let [capacity, mount_output] = machine.batch([CAPACITY, MOUNT], [path.as_os_str()]).await?;
        let subject = format!("filesystem at `{}`", path.display());
        let capacity = machine.require_success(capacity, || format!("stat -f -- {}", path.display()))?;
        let text = str::from_utf8(&capacity.stdout).map_err(|source| machine.malformed(&subject, Some(Box::new(source))))?;
        let mut fields = text.split_ascii_whitespace();
        let invalid = || machine.malformed(&subject, None);
        let [id, unit, total, free, available, total_inodes, free_inodes, kind] = fields.next_chunk().map_err(|_| invalid())?;
        let kind = core::iter::once(kind).chain(fields).collect::<Vec<_>>().join(" ");
        let number = |source| machine.malformed(&subject, Some(Box::new(source)));
        let unit = unit.parse::<NonZero<u64>>().map_err(number)?.get();
        let bytes = |count: &str| count.parse::<u64>().map_err(number)?.checked_mul(unit).ok_or_else(invalid);
        let mount = machine.require_success(mount_output, || format!("find mount of {}", path.display())).and_then(|output| {
            #[derive(Deserialize)]
            struct Report {
                filesystems: [Mount; 1],
            }
            let Report { filesystems: [mount] } = machine.decode(&subject, &output.stdout)?;
            Ok(mount)
        });
        let (capacity_bytes, free_bytes, available_bytes) =
            (bytes(total)?, bytes(free)?, available.strip_prefix('-').map_or_else(|| bytes(available), |_| available.parse::<i64>().map(|_| 0).map_err(number))?);
        (available_bytes <= free_bytes && free_bytes <= capacity_bytes).ok_or_else(invalid)?;
        let (total_inodes, free_inodes) = (total_inodes.parse().map_err(number)?, free_inodes.parse().map_err(number)?);
        (free_inodes <= total_inodes).ok_or_else(invalid)?;
        Ok(Self { id: u64::from_str_radix(id, 16).map_err(number)?, kind, capacity_bytes, free_bytes, available_bytes, total_inodes, free_inodes, mount: Fact::from(mount) })
    }

    #[must_use]
    pub fn writable_bytes(&self) -> Option<u64> {
        self.mount.0.as_ref().ok().and_then(|mount| {
            let options = || mount.options.split(',');
            match (options().any(|option| option == "ro"), options().any(|option| option == "rw"), self.total_inodes, self.free_inodes) {
                (true, _, _, _) | (false, true, 1.., 0) => Some(0),
                (false, true, _, _) => Some(self.available_bytes),
                (false, false, _, _) => None,
            }
        })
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
        let Report { blockdevices } = machine.decode("Linux block devices", &reply)?;
        Ok(blockdevices)
    }
}
