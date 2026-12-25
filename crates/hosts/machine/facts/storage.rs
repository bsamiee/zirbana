use core::iter;
use core::time::Duration;
use std::path::{Path, PathBuf};

use futures::{StreamExt, TryStreamExt};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_with::{VecSkipError, serde_as};
use tokio::io::empty;
use tokio::time::{sleep, timeout};

use crate::commands::{Privilege, shell};
use crate::errors::MachineError;
use crate::machine::Machine;

// --- [VALUES] --------------------------------------------------------------------------

const ANSWERS_WITHIN: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Filesystem {
    pub device: String,
    pub kind: String,
    pub mount: PathBuf,
    pub options: String,
    pub capacity_bytes: u64,
    pub free_bytes: u64,
    pub available_bytes: u64,
    pub total_inodes: u64,
    pub free_inodes: u64,
}

impl Filesystem {
    pub async fn observe(machine: &Machine, path: &Path) -> Result<Self, MachineError> {
        const READ: &str = r#"
            sizes=$(stat -f -c '%S %b %f %a %c %d' -- "$1") && path=$(readlink -f -- "$1") || exit
            printf '%s\0' "$sizes" "$path" "$(cat /proc/self/mountinfo)""#;
        let subject = format!("filesystem at `{}`", path.display());
        let reading = machine.open(shell(READ, [path]), Privilege::User).await?.output(empty());
        let output = timeout(ANSWERS_WITHIN, reading).await.map_err(|_| MachineError::Timeout { host: machine.host().into_owned(), operation: format!("a look at the {subject}") })??;
        let reply = machine.require_success(output, || format!("read the {subject}"))?;
        let found = machine.records(&subject, &reply)?.into_iter().find_map(|record| {
            let [sizes, resolved, table] = record.map(String::from_utf8_lossy);
            let table = MountEntry::table(&table)?;
            MountEntry::holding(&table, Path::new(&*resolved))?.sized(&sizes)
        });
        found.ok_or_else(|| machine.malformed(subject, None))
    }

    pub async fn local(machine: &Machine) -> Result<Vec<Self>, MachineError> {
        const SIZES: &str = r#"
            index=0
            for path do
                stat -f -c "$index %S %b %f %a %c %d" -- "$path" 2>/dev/null &
                index=$((index + 1))
            done
            wait"#;
        let reply = machine.exec(["cat", "/proc/self/mountinfo"], &[], Privilege::User).await?;
        let table = String::from_utf8_lossy(&reply);
        let table = MountEntry::table(&table).ok_or_else(|| machine.malformed("mount table", None))?;
        let disks = MountEntry::disks(&table);
        let answers = machine.lines(shell(SIZES, disks.iter().map(|disk| &disk.target)), Privilege::User).await?;
        let answers = answers.take_until(sleep(ANSWERS_WITHIN)).try_collect::<Vec<_>>().await?;
        let held = answers.iter().filter_map(|line| {
            let (index, sizes) = str::from_utf8(line).ok()?.split_once(' ')?;
            disks.get(index.parse::<usize>().ok()?)?.sized(sizes)
        });
        let held = held.filter(|held| held.capacity_bytes > 0).sorted_by(|left, right| left.mount.cmp(&right.mount)).collect::<Vec<_>>();
        (!held.is_empty()).then_some(held).ok_or_else(|| machine.malformed("filesystem sizes", None))
    }

    #[must_use]
    pub fn is_read_only(&self) -> bool { refuses_writes([&self.options]) }

    #[must_use]
    pub fn writable_bytes(&self) -> u64 { if self.is_read_only() || (self.total_inodes > 0 && self.free_inodes == 0) { 0 } else { self.available_bytes } }
}

struct MountEntry<'table> {
    id: &'table str,
    parent: &'table str,
    device: &'table str,
    target: PathBuf,
    options: [&'table str; 2],
    kind: &'table str,
    source: &'table str,
}

impl<'table> MountEntry<'table> {
    fn table(text: &'table str) -> Option<Vec<Self>> {
        let entries = text.lines().map(|line| {
            let (place, filesystem) = line.split_once(" - ")?;
            let [id, parent, device, _, target, options] = place.split(' ').next_chunk().ok()?;
            let [kind, source, shared] = filesystem.splitn(3, ' ').collect_array()?;
            Some(Self { id, parent, device, target: unescaped(target).into(), options: [options, shared], kind, source })
        });
        entries.collect()
    }

    fn holding<'entries>(table: &'entries [Self], path: &Path) -> Option<&'entries Self> {
        let root = table.iter().find(|entry| entry.target == Path::new("/"));
        let entered = iter::successors(root, |held| {
            let children = table.iter().filter(|entry| entry.parent == held.id && entry.target != Path::new("/"));
            children.filter(|entry| path.starts_with(&entry.target)).min_by_key(|entry| entry.target.as_os_str().len())
        });
        entered.last()
    }

    fn disks(table: &[Self]) -> Vec<&Self> {
        let local = table.iter().filter(|entry| match entry.kind {
            "autofs" | "ceph" => false,
            "overlay" => entry.target == Path::new("/"),
            _ => entry.source.starts_with("/dev/") || !(entry.source.contains(':') || entry.source.starts_with("//")),
        });
        let visible = local.filter(|entry| Self::holding(table, &entry.target).is_some_and(|held| held.id == entry.id));
        visible.sorted_by_key(|entry| refuses_writes(entry.options)).unique_by(|entry| entry.device).collect()
    }

    fn sized(&self, sizes: &str) -> Option<Filesystem> {
        let [unit, capacity, free, available, total_inodes, free_inodes] = sizes.split(' ').map_while(|size| size.parse::<i128>().ok()).collect_array()?;
        let bytes = |count: i128| u64::try_from(count.max(0).saturating_mul(unit)).unwrap_or(u64::MAX);
        let total_inodes = u64::try_from(total_inodes).unwrap_or(0);
        let access = if refuses_writes(self.options) { "ro" } else { "rw" };
        let stated = self.options.iter().flat_map(|options| options.split(',')).filter(|option| !matches!(*option, "ro" | "rw"));
        Some(Filesystem {
            device: unescaped(self.source),
            kind: self.kind.to_owned(),
            mount: self.target.clone(),
            options: iter::once(access).chain(stated).unique().join(","),
            capacity_bytes: bytes(capacity),
            free_bytes: bytes(free),
            available_bytes: bytes(available),
            total_inodes,
            free_inodes: u64::try_from(free_inodes).map_or(total_inodes, |left| left.min(total_inodes)),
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
        const COLUMNS: &str = "PATH,TYPE,SIZE,RO,FSTYPE,UUID,PARTUUID,MOUNTPOINTS,SERIAL,WWN,HCTL";
        let reply = machine.exec(["lsblk", "--json", "--bytes", "--tree", "--output", COLUMNS], &[], Privilege::User).await?;
        machine.decode("Linux block devices", &reply).map(|Report { blockdevices }| blockdevices)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn refuses_writes(options: impl IntoIterator<Item: AsRef<str>>) -> bool { options.into_iter().any(|options| options.as_ref().split(',').any(|option| option == "ro")) }

fn unescaped(field: &str) -> String {
    [(r"\040", " "), (r"\011", "\t"), (r"\012", "\n"), (r"\043", "#"), (r"\134", "\\")].into_iter().fold(field.to_owned(), |text, (escape, character)| text.replace(escape, character))
}
