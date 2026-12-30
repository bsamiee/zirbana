use core::{fmt, iter, net::IpAddr};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::commands::shell;
use zirbana_machine::files::Content;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::units::{DropIn, UnitOptions};

use super::{Access, SERVER, TRACKER, service};
use crate::errors::ServerError;
use crate::export::Authentication;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const RECORD: &str = concat!("/etc/exports.d/", env!("CARGO_PKG_NAME"), ".json");
pub(super) const EXPORTS: &str = concat!("/etc/exports.d/", env!("CARGO_PKG_NAME"), ".exports");
pub(super) const SETTINGS: &str = concat!("/etc/nfs.conf.d/", env!("CARGO_PKG_NAME"), ".conf");

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DISKS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Disk {
    pub(super) mount: PathBuf,
    pub(super) filesystem: Uuid,
}

impl Disk {
    pub(super) fn clients(&self) -> PathBuf { self.mount.join(".nfsd/clients") }

    fn scope(&self) -> PathBuf { self.clients().join("scope") }

    fn exclusions(&self) -> PathBuf { self.mount.join(".nfsd/exclusions.json") }

    pub(super) async fn attached<'disk>(root: &Machine, disks: impl IntoIterator<Item = &'disk Self>) -> Result<BTreeSet<Self>, MachineError> {
        const FIND: &str = r#"
            while test "$#" -gt 0; do
                timeout -s KILL 5 stat -- "$1/." >/dev/null 2>&1
                mounted=$(findmnt --noheadings --types noautofs --output UUID --mountpoint "$1" | tail -n 1)
                test "$mounted" != "$2" || printf '%s\0%s\0' "$1" "$2"
                shift 2
            done"#;
        let disks = disks.into_iter().collect::<BTreeSet<_>>();
        let arguments = disks.iter().flat_map(|disk| [disk.mount.clone().into_os_string(), disk.filesystem.to_string().into()]);
        let reply = root.exec(shell(FIND).args(arguments)).await?;
        let mounted = root.records::<2>("disks its NFS server exports", &reply)?;
        Ok(disks.into_iter().filter(|disk| mounted.contains(&[disk.mount.as_os_str().as_bytes(), disk.filesystem.to_string().as_bytes()])).cloned().collect())
    }

    pub(super) async fn excluded<'disk>(root: &Machine, disks: impl IntoIterator<Item = &'disk Self>) -> Result<BTreeMap<Uuid, Exclusion>, MachineError> {
        let files = disks.into_iter().map(Self::exclusions).collect::<Vec<_>>();
        let contents = root.contents::<Vec<u8>>(files.iter().map(PathBuf::as_path)).await?;
        contents.into_values().map(|content| root.decode::<BTreeMap<Uuid, Exclusion>>("excluded clients of its NFS server", &content)).flatten_ok().collect()
    }

    pub(super) fn exclude(&self, root: &Machine, exclusions: &BTreeMap<Uuid, Exclusion>) -> Result<(PathBuf, Content), MachineError> {
        Ok((self.exclusions(), Content::file(encoded(root, exclusions)?, 0o600)))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientRecords {
    pub(super) disk: Disk,
    scope: Uuid,
}

impl ClientRecords {
    async fn find<'disk>(root: &Machine, disks: impl IntoIterator<Item = &'disk Disk>) -> Result<Option<Self>, MachineError> {
        let disks = disks.into_iter().map(|disk| (disk.scope(), disk)).collect::<Vec<_>>();
        let mut scopes = root.contents::<Vec<u8>>(disks.iter().map(|(file, _)| file.as_path())).await?;
        Ok(disks.into_iter().find_map(|(file, disk)| Some(Self { disk: disk.clone(), scope: Uuid::try_parse_ascii(scopes.remove(&file)?.trim_ascii()).ok()? })))
    }

    pub(super) fn scope(&self) -> (PathBuf, Content) { (self.disk.scope(), Content::file(self.scope.to_string(), 0o600)) }
}

// --- [EXCLUSIONS]

#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Exclusion {
    pub(super) request: Uuid,
    pub(super) filesystem: Uuid,
    pub(super) directory: PathBuf,
    #[schemars(with = "BTreeSet<IpAddr>")]
    pub(super) clients: NEBTreeSet<IpAddr>,
}

impl Exclusion {
    #[must_use]
    pub const fn request(&self) -> Uuid { self.request }

    #[must_use]
    pub const fn filesystem(&self) -> Uuid { self.filesystem }

    #[must_use]
    pub fn directory(&self) -> &Path { &self.directory }

    #[must_use]
    pub const fn clients(&self) -> &NEBTreeSet<IpAddr> { &self.clients }

    fn applies_to(&self, Row { directory, client, disk, .. }: &Row<'_>) -> bool {
        self.filesystem == disk.filesystem && self.clients.contains(client) && directory.strip_prefix(&disk.mount).is_ok_and(|directory| overlap(directory, &self.directory))
    }
}

// --- [EXPORTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Exported {
    pub(super) authentication: Option<Authentication>,
    pub(super) directories: BTreeMap<PathBuf, Directory>,
}

impl Exported {
    pub(super) fn clients(&self) -> BTreeSet<IpAddr> { self.directories.values().flat_map(|directory| directory.clients.keys()).copied().collect() }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Directory {
    pub(super) disk: Disk,
    pub(super) clients: BTreeMap<IpAddr, Access>,
}

pub(super) struct Row<'record> {
    pub(super) directory: &'record Path,
    pub(super) client: IpAddr,
    pub(super) authentication: Option<Authentication>,
    access: Access,
    disk: &'record Disk,
}

impl Row<'_> {
    pub(super) fn rights(&self) -> BTreeSet<String> {
        let Self { authentication, access: Access { write, root }, disk, .. } = self;
        let access = [if *write { "rw" } else { "ro" }, if *root { "no_root_squash" } else { "root_squash" }].map(str::to_owned);
        access.into_iter().chain([format!("fsid={}", disk.filesystem)]).chain(authentication.map(|authentication| format!("xprtsec={authentication}"))).collect()
    }
}

impl fmt::Display for Row<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { directory, client, disk, .. } = self;
        write!(formatter, "{} {client}({},no_subtree_check,mountpoint={})", escaped(directory), self.rights().iter().format(","), escaped(&disk.mount))
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) clients: ClientRecords,
    pub(super) owners: BTreeMap<Uuid, Exported>,
    pub(super) exclusions: BTreeMap<Uuid, Exclusion>,
}

impl Record {
    pub(super) async fn read(root: &Machine) -> Result<Option<Self>, MachineError> { root.read(Path::new(RECORD)).await?.map(|record| root.decode("exports of its NFS server", &record)).transpose() }

    pub(super) async fn derive(root: &Machine, former: Option<&Self>, owners: BTreeMap<Uuid, Exported>) -> Result<(Self, BTreeSet<Disk>), ServerError> {
        let disks = owners.values().flat_map(|exported| exported.directories.values()).map(|directory| directory.disk.clone()).collect::<BTreeSet<_>>();
        let records = former.map(|former| &former.clients);
        let attached = Disk::attached(root, iter::chain(&disks, records.map(|records| &records.disk))).await?;
        let clients = match (records, disks.intersection(&attached).next()) {
            (Some(records), None) => records.clone(),
            (Some(records), Some(_)) if disks.contains(&records.disk) => records.clone(),
            (Some(records), Some(disk)) if attached.contains(&records.disk) => ClientRecords { disk: disk.clone(), ..records.clone() },
            (Some(_) | None, Some(disk)) => ClientRecords::find(root, disks.intersection(&attached)).await?.unwrap_or_else(|| ClientRecords { disk: disk.clone(), scope: Uuid::new_v4() }),
            (None, None) => return Err(ServerError::Detached { mount: disks.first().map_or_default(|disk| disk.mount.clone()), owners: owners.keys().copied().collect() }),
        };
        let current = Disk::excluded(root, &attached).await?;
        let recorded = former.into_iter().flat_map(|former| former.exclusions.clone()).filter(|(_, exclusion)| !attached.iter().any(|disk| disk.filesystem == exclusion.filesystem));
        Ok((Self { clients, owners, exclusions: recorded.chain(current).collect() }, attached))
    }

    pub(super) fn directory(&self, directory: &Path) -> Option<&Directory> { self.owners.values().find_map(|exported| exported.directories.get(directory)) }

    pub(super) fn detached(&self, disk: &Disk) -> ServerError {
        let owners = self.owners.iter().filter(|(_, exported)| exported.directories.values().any(|directory| directory.disk == *disk));
        ServerError::Detached { mount: disk.mount.clone(), owners: owners.map(|(owner, _)| *owner).collect() }
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        let directories = self.owners.values().flat_map(|Exported { authentication, directories }| directories.iter().map(move |(path, directory)| (*authentication, path, directory)));
        let rows = directories.flat_map(|(authentication, path, Directory { disk, clients })| {
            clients.iter().map(move |(client, access)| Row { directory: path, client: *client, authentication, access: *access, disk })
        });
        rows.filter(|row| !self.exclusions.values().any(|exclusion| exclusion.applies_to(row)))
    }

    // --- [FILES]

    pub(super) fn file(&self, root: &Machine) -> Result<(PathBuf, Content), MachineError> { Ok((RECORD.into(), Content::file(encoded(root, self)?, 0o600))) }

    pub(super) fn exports(&self) -> (PathBuf, Content) { (EXPORTS.into(), Content::file(format!("{}\n", self.rows().format("\n")), 0o644)) }

    pub(super) fn settings(&self) -> (PathBuf, Content) {
        let ClientRecords { disk, scope } = &self.clients;
        let settings = format!("[nfsd]\nscope={scope}\nvers3=n\nvers4=y\nvers4.0=n\nvers4.1=n\nvers4.2=y\n\n[nfsdcld]\nstoragedir={}\n", disk.clients().display());
        (SETTINGS.into(), Content::file(settings, 0o644))
    }

    pub(super) fn drop_ins(&self) -> [DropIn; 2] {
        let [server, tracker] = [SERVER, TRACKER].map(service);
        let records = BTreeSet::from([self.clients.disk.mount.clone()]);
        let mounts = self.owners.values().flat_map(|exported| exported.directories.values()).map(|directory| directory.disk.mount.clone()).collect();
        let options = UnitOptions { requires: [tracker.clone()].into(), after: [tracker.clone(), service("tlshd")].into(), requires_mounts_for: records.clone(), wants_mounts_for: mounts, .. };
        [DropIn { unit: server, options, .. }, DropIn { unit: tracker, options: UnitOptions { requires_mounts_for: records, .. }, .. }]
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn overlap(left: &Path, right: &Path) -> bool { left.starts_with(right) || right.starts_with(left) }

fn encoded(root: &Machine, records: &impl Serialize) -> Result<Vec<u8>, MachineError> {
    serde_json::to_vec(records).map_err(|source| root.failed("encode the records of its NFS server", Some(source.into())))
}

fn escaped(path: &Path) -> impl fmt::Display {
    fmt::from_fn(move |formatter| {
        path.as_os_str().as_bytes().iter().try_for_each(|byte| match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'.' | b'-' | b'_' => write!(formatter, "{}", char::from(*byte)),
            _ => write!(formatter, "\\{byte:03o}"),
        })
    })
}
