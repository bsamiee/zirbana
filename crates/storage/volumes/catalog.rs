use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{EitherOrBoth, Itertools};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_machine::Machine;
use zirbana_machine::commands::shell;

use crate::data::Data;
use crate::directory::{CATALOG, Directory};
use crate::errors::{MountRefusal, VolumeError, VolumeRefusal};
use crate::folders::{Contents, Folders, Permissions, Record};
use crate::ledger::{Access, Ledger, Page, look};
use crate::mounts::{Mount, Source};
use crate::versions::Versions;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VOLUMES]

#[derive(Debug, Clone, strum::EnumTryAs)]
pub enum Volume {
    Data(Data),
    Versions(Versions),
}

impl Volume {
    const fn new(directory: Directory, folders: &Folders) -> Self {
        match folders {
            Folders::Data(folders) => Self::Data(Data { directory, folder: folders.current }),
            Folders::Versions(_) => Self::Versions(Versions { directory }),
        }
    }

    pub fn directory(&self) -> PathBuf {
        match self {
            Self::Data(Data { directory, .. }) | Self::Versions(Versions { directory }) => directory.path(),
        }
    }

    pub async fn permit(&self, permissions: &Permissions) -> Result<(), VolumeError> {
        match self {
            Self::Data(data) => data.permit(permissions).await,
            Self::Versions(versions) => versions.permit(permissions).await,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing<T> {
    pub name: String,
    pub owner: Option<T>,
    pub folders: Result<Folders, VolumeRefusal>,
    pub is_filling: bool,
}

// --- [CATALOGS]

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Listed<T> {
    id: Uuid,
    owner: Option<T>,
}

#[derive(Debug)]
pub struct Catalog<T> {
    machine: Machine,
    mount: PathBuf,
    volumes: BTreeMap<String, Listed<T>>,
    ledger: Ledger,
}

impl<T> Catalog<T> {
    pub fn owners(&self) -> impl Iterator<Item = (&str, &T)> { self.volumes.iter().filter_map(|(name, listed)| Some((name.as_str(), listed.owner.as_ref()?))) }

    pub fn owner(&self, name: &str) -> Option<&T> { self.volumes.get(name)?.owner.as_ref() }

    pub fn unrecorded(&self) -> impl Iterator<Item = &str> { self.volumes.iter().filter(|(_, listed)| listed.owner.is_none()).map(|(name, _)| name.as_str()) }

    pub async fn entry(self, name: impl Into<String>) -> Result<Entry<T>, VolumeError> {
        let name = name.into();
        let listed = self.volumes.get(&name).map(|listed| (self.directory(listed.id, &name), listed.owner.is_some()));
        let Some((directory, is_owned)) = listed else { return Ok(Entry::Vacant(VacantEntry { catalog: self, name })) };
        match directory.read(Some, |folders| Volume::new(directory.clone(), &folders)).await {
            Ok(volume) if is_owned => Ok(Entry::Owned(OwnedEntry { catalog: self, directory, volume })),
            Ok(volume) => Ok(Entry::Unrecorded(UnrecordedEntry { catalog: self, directory, volume })),
            Err(VolumeError::Volume { refusal, .. }) => Ok(Entry::Lost(LostEntry { refusal, catalog: self, directory })),
            Err(failure) => Err(failure),
        }
    }

    fn directory(&self, id: Uuid, name: &str) -> Directory { Directory { machine: self.machine.clone(), mount: self.mount.clone(), id, name: name.to_owned() } }
}

impl<T: Serialize + DeserializeOwned> Catalog<T> {
    async fn record(mut self, directory: &Directory, owner: T) -> Result<(), VolumeError> {
        self.volumes.insert(directory.name.clone(), Listed { id: directory.id, owner: Some(owner) });
        self.save().await
    }

    async fn save(self) -> Result<(), VolumeError> { self.ledger.save(&self.volumes, false).await }
}

// --- [ENTRIES]

#[derive(Debug)]
pub enum Entry<T> {
    Vacant(VacantEntry<T>),
    Owned(OwnedEntry<T>),
    Lost(LostEntry<T>),
    Unrecorded(UnrecordedEntry<T>),
}

impl<T> Entry<T> {
    pub fn owned(self) -> Result<OwnedEntry<T>, VolumeError> {
        match self {
            Self::Owned(entry) => Ok(entry),
            Self::Vacant(VacantEntry { catalog, name }) => Err(catalog.directory(Uuid::nil(), &name).refused(VolumeRefusal::Vacant)),
            Self::Lost(LostEntry { refusal, directory, .. }) => Err(directory.refused(refusal)),
            Self::Unrecorded(UnrecordedEntry { directory, .. }) => Err(directory.refused(VolumeRefusal::Unrecorded)),
        }
    }

    pub async fn removal(self) -> Result<Removal<T>, VolumeError> {
        match self {
            Self::Vacant(VacantEntry { catalog, name }) => Ok(Removal { catalog, name, directory: None }),
            Self::Lost(LostEntry { refusal: VolumeRefusal::Missing, catalog, directory }) => Ok(Removal { catalog, name: directory.name, directory: None }),
            Self::Lost(LostEntry { refusal: VolumeRefusal::Removing, catalog, directory }) => Ok(Removal { catalog, name: directory.name.clone(), directory: Some(directory) }),
            Self::Lost(LostEntry { refusal, directory, .. }) => Err(directory.refused(refusal)),
            Self::Owned(OwnedEntry { catalog, directory, .. }) => {
                directory.require_idle().await?;
                Ok(Removal { catalog, name: directory.name.clone(), directory: Some(directory) })
            }
            Self::Unrecorded(UnrecordedEntry { directory, .. }) => Err(directory.refused(VolumeRefusal::Unrecorded)),
        }
    }
}

#[derive(Debug)]
pub struct VacantEntry<T> {
    catalog: Catalog<T>,
    name: String,
}

impl<T: Serialize + DeserializeOwned> VacantEntry<T> {
    pub async fn create(self, id: Uuid, contents: Contents, permissions: &Permissions, owner: T) -> Result<Volume, VolumeError> {
        let Self { catalog, name } = self;
        let directory = catalog.directory(id, &name);
        let folders = directory.create(contents, permissions).await?;
        catalog.record(&directory, owner).await?;
        Ok(Volume::new(directory, &folders))
    }
}

#[derive(Debug)]
pub struct OwnedEntry<T> {
    catalog: Catalog<T>,
    directory: Directory,
    volume: Volume,
}

impl<T> OwnedEntry<T> {
    pub fn volume(self) -> Volume { self.volume }
}

impl<T: Serialize + DeserializeOwned> OwnedEntry<T> {
    pub async fn rename(self, name: impl Into<String>) -> Result<Volume, VolumeError> {
        let Self { catalog, directory: Directory { name: former, .. }, .. } = &self;
        let name = name.into();
        if name != *former && catalog.volumes.contains_key(&name) {
            return Err(self.directory.refused(VolumeRefusal::Taken { name }));
        }
        let directory = Directory { name: name.clone(), ..self.directory.clone() };
        let renaming = async |record: &mut Record| {
            record.name.clone_from(&name);
            Ok(record.folders.clone())
        };
        let folders = directory.edit(renaming).await?.ok_or_else(|| directory.refused(VolumeRefusal::Removing))?;
        let Self { mut catalog, directory: former, .. } = self;
        let listed = catalog.volumes.remove(&former.name);
        catalog.volumes.extend(listed.map(|listed| (name, listed)));
        catalog.save().await?;
        Ok(Volume::new(directory, &folders))
    }

    pub async fn assign(self, owner: T) -> Result<Volume, VolumeError> { self.catalog.record(&self.directory, owner).await.map(|()| self.volume) }
}

#[derive(Debug)]
pub struct LostEntry<T> {
    pub refusal: VolumeRefusal,
    catalog: Catalog<T>,
    directory: Directory,
}

#[derive(Debug)]
pub struct UnrecordedEntry<T> {
    catalog: Catalog<T>,
    directory: Directory,
    volume: Volume,
}

impl<T: Serialize + DeserializeOwned> UnrecordedEntry<T> {
    pub async fn adopt(self, owner: T) -> Result<Volume, VolumeError> { self.catalog.record(&self.directory, owner).await.map(|()| self.volume) }
}

#[derive(Debug)]
#[must_use = "a volume stays until its removal runs"]
pub struct Removal<T> {
    catalog: Catalog<T>,
    name: String,
    directory: Option<Directory>,
}

impl<T: Serialize + DeserializeOwned> Removal<T> {
    pub async fn run(self) -> Result<(), VolumeError> {
        let Self { mut catalog, name, directory } = self;
        if let Some(directory) = directory {
            directory.remove().await?;
        }
        catalog.volumes.remove(&name);
        catalog.save().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Mount {
    pub async fn catalog<T, R, E>(&self, machine: &Machine, work: impl AsyncFnOnce(Catalog<T>) -> Result<R, E>) -> Result<R, E>
    where
        T: Serialize + DeserializeOwned,
        E: From<VolumeError>,
    {
        let machine = &machine.root();
        self.filesystem(machine).await?;
        self.require_lockable(machine).await?;
        let working = async |volumes: Result<BTreeMap<String, Listed<T>>, VolumeRefusal>, ledger: Ledger| {
            let volumes = match volumes {
                Ok(volumes) => volumes,
                Err(_) => self.survivors(machine, &ledger.folders).await?,
            };
            work(Catalog { machine: machine.clone(), mount: self.path.clone(), volumes, ledger }).await
        };
        Ledger::while_locked(machine, &self.path.join(CATALOG), Access::Create, working).await
    }

    pub async fn volume(&self, machine: &Machine, id: Uuid) -> Result<Option<Volume>, VolumeError> {
        let machine = machine.root();
        self.filesystem(&machine).await?;
        let place = Directory { machine, mount: self.path.clone(), id, name: id.to_string() };
        let opening = async |Record { name, folders, .. }: Record, _: Ledger| {
            let directory = Directory { name, ..place.clone() };
            let folders = folders.ok_or_else(|| directory.refused(VolumeRefusal::Removing))?;
            Ok::<_, VolumeError>(Volume::new(directory, &folders))
        };
        match place.while_locked(Access::Read, opening).await {
            Err(VolumeError::Volume { refusal: VolumeRefusal::Missing, .. }) => Ok(None),
            opened => opened.map(Some),
        }
    }

    pub async fn volumes<T: DeserializeOwned>(&self, machine: &Machine) -> Result<BTreeMap<Uuid, Listing<T>>, VolumeError> {
        let machine = &machine.root();
        self.filesystem(machine).await?;
        let reply = look(machine, &self.path.join(CATALOG)).await?;
        let mut pages = Page::read_all(&reply).into_iter();
        let catalog = pages.next().map(|page| page.decode::<BTreeMap<String, Listed<T>>>(machine)).transpose()?.and_then(Result::ok).unwrap_or_default();
        let listed = catalog.into_iter().map(|(name, Listed { id, owner })| (id, (name, owner))).collect::<BTreeMap<_, _>>();
        let records = pages.filter_map(|page| Some((page.id?, page))).map(|(id, page)| Ok((id, page.decode::<Record>(machine)?))).collect::<Result<BTreeMap<_, _>, VolumeError>>()?;
        let listings = listed.into_iter().merge_join_by(records, |(id, _), (other, _)| id.cmp(other)).filter_map(|pair| {
            let (id, listed, record) = match pair {
                EitherOrBoth::Both((id, listed), (_, record)) => (id, Some(listed), record),
                EitherOrBoth::Left((id, listed)) => (id, Some(listed), Err(VolumeRefusal::Missing)),
                EitherOrBoth::Right((id, record)) => (id, None, record),
            };
            let (own, folders, is_filling) = match record {
                Ok(Record { name, folders, transfer, .. }) => (name, folders.ok_or(VolumeRefusal::Removing), transfer.is_some()),
                Err(refusal) => (id.to_string(), Err(refusal), false),
            };
            let (name, owner) = listed.or_else(|| matches!(folders, Ok(_) | Err(VolumeRefusal::Unreadable)).then_some((own, None)))?;
            Some((id, Listing { name, owner, folders, is_filling }))
        });
        Ok(listings.collect())
    }

    async fn survivors<T>(&self, machine: &Machine, ids: &BTreeSet<Uuid>) -> Result<BTreeMap<String, Listed<T>>, VolumeError> {
        let reading = stream::iter(ids).then(async |&id| {
            let directory = Directory { machine: machine.clone(), mount: self.path.clone(), id, name: id.to_string() };
            match directory.while_locked(Access::Read, async |record: Record, _: Ledger| Ok(record.folders.is_some().then_some((record.created, record.name, id)))).await {
                Err(VolumeError::Volume { refusal: VolumeRefusal::Missing, .. }) => Ok(None),
                read => read,
            }
        });
        let volumes = reading.try_collect::<Vec<_>>().await?.into_iter().flatten().sorted();
        Ok(volumes.map(|(_, name, id)| (name, Listed { id, owner: None })).collect())
    }

    async fn require_lockable(&self, machine: &Machine) -> Result<(), VolumeError> {
        const EXPORTED: &str = r#"
            test ! -e /var/lib/nfs/etab || cut -f 1 /var/lib/nfs/etab | while IFS= read -r path; do
                printf '%b\000' "$path"
            done"#;
        let exports = match &self.source {
            Source::Device(_) => machine.records::<1>("exports of a machine", shell(EXPORTED)).await?,
            Source::Nfs(_) => Vec::new(),
        };
        let is_exported = exports.iter().any(|[path]| self.path.starts_with(OsStr::from_bytes(path)));
        (!is_exported).ok_or_else(|| VolumeError::Mount { host: machine.host().into_owned(), path: self.path.clone(), refusal: MountRefusal::Exported })
    }
}
