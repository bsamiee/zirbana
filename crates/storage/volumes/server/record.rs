use core::{fmt, iter, net::IpAddr};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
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

    pub(super) async fn attached<'disk>(root: &Machine, disks: impl IntoIterator<Item = &'disk Self>) -> Result<BTreeMap<Self, DiskRecords>, MachineError> {
        const READ: &str = r#"
            while test "$#" -gt 0; do
                timeout -s KILL 5 stat -- "$1/." >/dev/null 2>&1
                mounted=$(findmnt --noheadings --types noautofs --output UUID --mountpoint "$1" | tail -n 1)
                test "$mounted" != "$2" || {
                    scope=$(cat -- "$1/.nfsd/clients/scope" 2>/dev/null)
                    exclusions=$(test ! -e "$1/.nfsd/exclusions.json" || cat -- "$1/.nfsd/exclusions.json") || exit
                    printf '%s\0%s\0%s\0%s\0' "$1" "$2" "$scope" "$exclusions"
                }
                shift 2
            done"#;
        let arguments = disks.into_iter().flat_map(|disk| [disk.mount.clone().into_os_string(), disk.filesystem.to_string().into()]);
        let attached = root.records::<4>("disks its NFS server exports", shell(READ).args(arguments)).await?.into_iter().map(|[mount, filesystem, scope, exclusions]| {
            let filesystem = Uuid::try_parse_ascii(&filesystem).map_err(|source| root.malformed("filesystem of an exported disk", Some(source.into())))?;
            let exclusions = Some(exclusions).filter(|exclusions| !exclusions.is_empty()).map(|exclusions| root.decode("excluded clients of its NFS server", &exclusions)).transpose()?;
            Ok((Self { mount: OsString::from_vec(mount).into(), filesystem }, DiskRecords { scope: Uuid::try_parse_ascii(scope.trim_ascii()).ok(), exclusions }))
        });
        attached.collect()
    }

    pub(super) fn exclude(&self, root: &Machine, exclusions: &[Exclusion]) -> Result<(PathBuf, Content), MachineError> { Ok((self.exclusions(), Content::file(encoded(root, &exclusions)?, 0o600))) }
}

pub(super) struct DiskRecords {
    scope: Option<Uuid>,
    pub(super) exclusions: Option<Vec<Exclusion>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientRecords {
    pub(super) disk: Disk,
    scope: Uuid,
}

impl ClientRecords {
    pub(super) fn scope(&self) -> (PathBuf, Content) { (self.disk.scope(), Content::file(self.scope.to_string(), 0o600)) }
}

// --- [EXCLUSIONS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Exclusion {
    pub(super) owner: Uuid,
    pub(super) client: String,
    pub(super) addresses: NEBTreeSet<IpAddr>,
}

// --- [EXPORTS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Directory {
    pub(super) owner: Uuid,
    pub(super) disk: Disk,
    pub(super) authentication: Option<Authentication>,
    pub(super) clients: BTreeMap<IpAddr, Access>,
}

pub(super) struct Row<'record> {
    pub(super) path: &'record Path,
    pub(super) directory: &'record Directory,
    pub(super) client: IpAddr,
    access: Access,
}

impl Row<'_> {
    pub(super) fn rights(&self) -> BTreeSet<String> {
        let Self { directory: Directory { disk, authentication, .. }, access: Access { write, root }, .. } = self;
        let access = [if *write { "rw" } else { "ro" }, if *root { "no_root_squash" } else { "root_squash" }].map(str::to_owned);
        access.into_iter().chain([format!("fsid={}", disk.filesystem)]).chain(authentication.map(|authentication| format!("xprtsec={authentication}"))).collect()
    }
}

impl fmt::Display for Row<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { path, directory, client, .. } = self;
        write!(formatter, "{} {client}({},no_subtree_check,mountpoint={})", escaped(path), self.rights().iter().format(","), escaped(&directory.disk.mount))
    }
}

// --- [RECORDS]

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub(super) clients: ClientRecords,
    pub(super) directories: BTreeMap<PathBuf, Directory>,
    pub(super) exclusions: BTreeMap<Uuid, Vec<Exclusion>>,
}

impl Record {
    pub(super) async fn read(root: &Machine) -> Result<Option<Self>, MachineError> { root.read(RECORD).await?.map(|record| root.decode("exports of its NFS server", &record)).transpose() }

    pub(super) async fn derive(root: &Machine, former: Option<&Self>, directories: BTreeMap<PathBuf, Directory>) -> Result<(Self, BTreeSet<Disk>), ServerError> {
        let disks = directories.values().map(|directory| &directory.disk).collect::<BTreeSet<_>>();
        let records = former.map(|former| &former.clients);
        let attached = Disk::attached(root, iter::chain(disks.iter().copied(), records.map(|records| &records.disk))).await?;
        let served = attached.iter().filter(|(disk, _)| disks.contains(disk)).collect::<Vec<_>>();
        let clients = match (records, served.as_slice()) {
            (Some(records), []) => records.clone(),
            (Some(records), _) if disks.contains(&records.disk) => records.clone(),
            (Some(records), [(disk, _), ..]) if attached.contains_key(&records.disk) => ClientRecords { disk: (*disk).clone(), ..records.clone() },
            (_, [(first, _), ..]) => {
                let former = served.iter().find_map(|(disk, records)| Some(ClientRecords { disk: (*disk).clone(), scope: records.scope? }));
                former.unwrap_or_else(|| ClientRecords { disk: (*first).clone(), scope: Uuid::new_v4() })
            }
            (None, []) =>
                return Err(ServerError::Detached { mount: disks.first().map_or_default(|disk| disk.mount.clone()), owners: directories.values().map(|directory| directory.owner).collect() }),
        };
        let recorded = former.map_or_default(|former| former.exclusions.clone());
        let exclusions = iter::chain(recorded, attached.iter().filter_map(|(disk, records)| Some((disk.filesystem, records.exclusions.clone()?)))).collect();
        Ok((Self { clients, directories, exclusions }, attached.into_keys().collect()))
    }

    pub(super) fn detached(&self, disk: &Disk) -> ServerError {
        let owners = self.directories.values().filter(|directory| directory.disk == *disk).map(|directory| directory.owner);
        ServerError::Detached { mount: disk.mount.clone(), owners: owners.collect() }
    }

    pub(super) fn exported_by(&self, owner: Uuid) -> impl Iterator<Item = (&PathBuf, &Directory)> { self.directories.iter().filter(move |(_, directory)| directory.owner == owner) }

    pub(super) fn excluded_by(&self, owner: Uuid) -> BTreeMap<String, NEBTreeSet<IpAddr>> {
        let own = self.exclusions.values().flatten().filter(|exclusion| exclusion.owner == owner);
        own.map(|exclusion| (exclusion.client.clone(), exclusion.addresses.clone())).collect()
    }

    pub(super) fn rows(&self) -> impl Iterator<Item = Row<'_>> {
        let rows = self.directories.iter().flat_map(|(path, directory)| directory.clients.iter().map(move |(client, access)| Row { path, directory, client: *client, access: *access }));
        rows.filter(move |row| !self.is_excluded(row))
    }

    fn is_excluded(&self, Row { path, directory, client, .. }: &Row<'_>) -> bool {
        let excluding = self.exclusions.get(&directory.disk.filesystem).into_iter().flatten().filter(|exclusion| exclusion.addresses.contains(client));
        excluding.flat_map(|exclusion| self.exported_by(exclusion.owner)).any(|(closed, _)| overlap(closed, path))
    }

    // --- [FILES]

    pub(super) fn file(&self, root: &Machine) -> Result<(PathBuf, Content), MachineError> {
        let content = if self.directories.is_empty() { Content::Absent } else { Content::file(encoded(root, self)?, 0o600) };
        Ok((RECORD.into(), content))
    }

    pub(super) fn exports(&self) -> (PathBuf, Content) { (EXPORTS.into(), Content::file(format!("{}\n", self.rows().format("\n")), 0o644)) }

    pub(super) fn settings(&self) -> (PathBuf, Content) {
        let ClientRecords { disk, scope } = &self.clients;
        let settings = format!("[nfsd]\nscope={scope}\nvers3=n\nvers4=y\nvers4.0=n\nvers4.1=n\nvers4.2=y\n\n[nfsdcld]\nstoragedir={}\n", disk.clients().display());
        (SETTINGS.into(), Content::file(settings, 0o644))
    }

    pub(super) fn drop_ins(&self) -> [DropIn; 2] {
        let [server, tracker] = [SERVER, TRACKER].map(service);
        let records = BTreeSet::from([self.clients.disk.mount.clone()]);
        let mounts = self.directories.values().map(|directory| directory.disk.mount.clone()).collect();
        let options = UnitOptions { requires: [tracker.clone()].into(), after: [tracker.clone(), service("tlshd")].into(), requires_mounts_for: records.clone(), wants_mounts_for: mounts, .. };
        [(server, options), (tracker, UnitOptions { requires_mounts_for: records, .. })].map(|(unit, options)| DropIn { name: env!("CARGO_PKG_NAME").to_owned(), unit, options, .. })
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
