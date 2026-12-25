use core::iter;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
            unit: u64,
            total: u64,
            free: u64,
            available: i128,
            total_inodes: u64,
            free_inodes: i128,
        }
        const CAPACITY: &str = r#"exec stat -f -c '{"id":"%i","kind":"%T","unit":%S,"total":%b,"free":%f,"available":%a,"total_inodes":%c,"free_inodes":%d}' -- "$1""#;
        const MOUNTS: &str = r#"readlink -f -- "$1" && exec cat /proc/self/mountinfo"#;
        let subject = format!("filesystem at `{}`", path.display());
        let [capacity, mounts] = machine.batch([CAPACITY, MOUNTS], [path.as_os_str()]).await?.map(|output| machine.require_success(output, || format!("read the {subject}")));
        let Capacity { id, kind: named, unit, total, free, available, total_inodes, free_inodes } = machine.decode(&subject, &capacity?)?;
        let (kind, mount) = match mounts.and_then(|reply| mounted(&String::from_utf8_lossy(&reply)).ok_or_else(|| machine.malformed(format!("mount of the {subject}"), None))) {
            Ok((kind, mount)) => (kind, Ok(mount)),
            Err(failure) => (named, Err(failure)),
        };
        Ok(Self {
            id: u64::from_str_radix(&id, 16).map_err(|source| machine.malformed(&subject, Some(source.into())))?,
            kind,
            capacity_bytes: total.saturating_mul(unit),
            free_bytes: free.saturating_mul(unit),
            available_bytes: u64::try_from(available).unwrap_or(0).saturating_mul(unit),
            total_inodes,
            free_inodes: u64::try_from(free_inodes).map_or(total_inodes, |left| left.min(total_inodes)),
            mount: mount.into(),
        })
    }

    #[must_use]
    pub fn writable_bytes(&self) -> Option<u64> {
        let mount = self.mount.0.as_ref().ok()?;
        let refuses = mount.options.split(',').any(|option| option == "ro") || (self.total_inodes > 0 && self.free_inodes == 0);
        Some(if refuses { 0 } else { self.available_bytes })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockDevice {
    pub path: PathBuf,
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
        let reply = machine.exec(["lsblk", "--json", "--bytes", "--tree", "--output", COLUMNS], &[], Privilege::User).await?;
        machine.decode("Linux block devices", &reply).map(|Report { blockdevices }| blockdevices)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn mounted(reply: &str) -> Option<(String, Mount)> {
    struct Entry<'table> {
        id: &'table str,
        parent: &'table str,
        target: PathBuf,
        options: [&'table str; 2],
        kind: &'table str,
        source: &'table str,
    }
    let plain = |field: &str| [(r"\040", " "), (r"\011", "\t"), (r"\012", "\n"), (r"\134", "\\")].into_iter().fold(field.to_owned(), |text, (escape, character)| text.replace(escape, character));
    let (path, table) = reply.split_once('\n')?;
    let entries = table.lines().map(|line| {
        let (place, filesystem) = line.split_once(" - ")?;
        let [id, parent, _, _, target, options] = place.split(' ').next_chunk().ok()?;
        let [kind, source, shared] = filesystem.splitn(3, ' ').collect_array()?;
        Some(Entry { id, parent, target: plain(target).into(), options: [options, shared], kind, source })
    });
    let entries = entries.collect::<Option<Vec<_>>>()?;
    let root = entries.iter().find(|entry| entry.target == Path::new("/"))?;
    let entered = iter::successors(Some(root), |held| {
        let children = entries.iter().filter(|Entry { parent, .. }| *parent == held.id);
        children.filter(|entry| entry.target != root.target && Path::new(path).starts_with(&entry.target)).min_by_key(|entry| entry.target.as_os_str().len())
    });
    let Entry { target, options, kind, source, .. } = entered.last()?;
    let (access, rest) = options.iter().flat_map(|options| options.split(',')).partition::<Vec<_>, _>(|option| matches!(*option, "ro" | "rw"));
    let access = if access.contains(&"ro") { "ro" } else { "rw" };
    Some(((*kind).to_owned(), Mount { target: target.clone(), source: plain(source), options: iter::once(access).chain(rest).unique().join(",") }))
}
