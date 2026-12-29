use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use futures::FutureExt;
use futures::future::join_all;
use itertools::{EitherOrBoth, Itertools};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_with::base64::Base64;
use serde_with::{As, DisplayFromStr};
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Entry, Node, Owner, Placement, Source};

use crate::errors::ServiceError;
use crate::manager::{Folders, ServiceManager};
use crate::plan::Change;
use crate::service::{FileKind, Service, ServiceId, grouped};
use crate::supervision::{Field, OnChange, Scope};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct File {
    #[serde(with = "As::<Base64>")]
    pub bytes: Vec<u8>,
    pub mode: u32 = 0o600,
    #[serde(with = "As::<Option<DisplayFromStr>>")]
    pub owner: Option<Owner> = None,
    pub on_change: OnChange = OnChange::Restart,
}

impl fmt::Debug for File {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { bytes, mode, owner, on_change } = self;
        formatter.debug_struct("File").field("length", &bytes.len()).field("mode", &format_args!("{mode:#o}")).field("owner", owner).field("on_change", on_change).finish_non_exhaustive()
    }
}

impl From<&File> for Content {
    fn from(File { bytes, mode, owner, .. }: &File) -> Self { Self::File { source: Source::Bytes(bytes.clone().into()), mode: *mode, owner: owner.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub file: Option<File>,
    pub needs: Option<OnChange>,
    pub readers: BTreeSet<ServiceId>,
}

#[serde_with::serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct Fingerprint {
    content: [u8; 32],
    mode: u32,
    #[serde_as(as = "Option<DisplayFromStr>")]
    owner: Option<Owner>,
}

impl From<&File> for Fingerprint {
    fn from(File { bytes, mode, owner, .. }: &File) -> Self { Self { content: Sha256::digest(bytes).0, mode: *mode, owner: owner.clone() } }
}

impl Fingerprint {
    fn is_at(&self, node: &Node<[u8; 32]>) -> bool { matches!(node, Node::File(file) if file.content == self.content && file.mode == self.mode && file.owners.contains(&self.owner)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Record {
    file: Fingerprint,
    on_change: OnChange,
}

impl From<&File> for Record {
    fn from(file: &File) -> Self { Self { file: file.into(), on_change: file.on_change } }
}

#[derive(Debug)]
pub(crate) struct Claims<'observed> {
    records: BTreeMap<ServiceId, Option<BTreeMap<PathBuf, Record>>>,
    nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>,
}

impl Claims<'_> {
    pub(crate) fn paths(&self) -> impl Iterator<Item = (Scope, &PathBuf)> { self.records.iter().flat_map(|(id, files)| files.iter().flatten().map(move |(path, _)| (id.scope, path))) }

    pub(crate) fn changes(&self, id: &ServiceId, files: BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, FileChange> {
        let recorded = self.records.get(id).into_iter().flatten().flatten();
        let compared = files.into_iter().merge_join_by(recorded, |(path, _), (other, _)| path.cmp(other));
        let changes = compared.map(|pair| match pair {
            EitherOrBoth::Both((path, file), (_, record)) => {
                let stated = Fingerprint::from(&file);
                let is_taken = record.file == stated && self.nodes.get(&path).is_some_and(|node| record.file.is_at(node));
                let needs = match (is_taken, record.on_change == file.on_change) {
                    (true, true) => None,
                    (true, false) => Some(OnChange::None),
                    (false, _) if (record.file.mode, &record.file.owner) == (stated.mode, &stated.owner) => Some(file.on_change),
                    (false, _) => Some(OnChange::Restart),
                };
                (path, Some(file), needs)
            }
            EitherOrBoth::Left((path, file)) => (path, Some(file), Some(OnChange::Restart)),
            EitherOrBoth::Right((path, _)) => (path.clone(), None, Some(OnChange::Restart)),
        });
        let read = changes.map(|(path, file, needs)| {
            let readers = self.readers(&path).map(|(reader, _)| reader).filter(|reader| *reader != id).cloned().collect();
            (path, FileChange { file, needs, readers })
        });
        read.collect()
    }

    pub(crate) fn refusals<'plan>(&self, is_changing: impl Fn(&ServiceId) -> bool, declared: impl Iterator<Item = (&'plan ServiceId, &'plan PathBuf, &'plan File)> + Clone) -> Vec<ServiceError> {
        let readers = grouped::<_, _, Vec<_>>(declared.clone().map(|(id, path, file)| (path, [(id, file)])));
        let parted = readers.into_iter().filter_map(|(path, readers)| {
            let ((first, File { bytes, mode, owner, .. }), others) = readers.split_first()?;
            let (other, _) = others.iter().find(|(_, other)| (&other.bytes, other.mode, &other.owner) != (bytes, *mode, owner))?;
            Some(ServiceError::ContestedFile { path: path.clone(), services: [(*first).clone(), (*other).clone()] })
        });
        declared.filter_map(|(id, path, file)| self.refusal(&is_changing, id, path, file)).chain(parted).collect()
    }

    fn refusal(&self, is_changing: impl Fn(&ServiceId) -> bool, id: &ServiceId, path: &Path, file: &File) -> Option<ServiceError> {
        let contested = |(holder, _): (&ServiceId, &Record)| ServiceError::ContestedFile { path: path.to_owned(), services: [id.clone(), holder.clone()] };
        let others = || self.readers(path).filter(|(reader, _)| *reader != id && !is_changing(reader));
        let across = others().find(|(reader, _)| reader.scope != id.scope);
        let Some(node) = self.nodes.get(path) else { return across.map(contested) };
        let is_agreed = Fingerprint::from(file).is_at(node) || self.readers(path).any(|(reader, record)| reader == id && record.file.is_at(node));
        let moved = others().find(|(_, record)| !is_agreed && record.file.is_at(node));
        let is_recorded = self.readers(path).next().is_some() || self.records.get(id).is_some_and(Option::is_none);
        let foreign = (!is_recorded).then(|| ServiceError::ForeignFile { service: id.clone(), path: path.to_owned() });
        across.or(moved).map(contested).or(foreign)
    }

    pub(crate) fn placements(&self, planned: &BTreeSet<&ServiceId>, changes: &[&Change]) -> Result<Vec<Placement>, ServiceError> {
        let stated = || changes.iter().flat_map(|change| change.files.iter().filter_map(move |(path, FileChange { file, .. })| Some((&change.service, path, file.as_ref()?))));
        stated().find_map(|(id, path, file)| self.refusal(|reader| planned.contains(reader), id, path, file)).map_or(Ok(()), Err)?;
        let changing = changes.iter().map(|change| &change.service).collect::<BTreeSet<_>>();
        let kept = stated().map(|(_, path, _)| path).collect::<BTreeSet<_>>();
        let is_read = |path: &PathBuf| kept.contains(path) || self.readers(path).any(|(reader, _)| !changing.contains(reader));
        let left = changes.iter().flat_map(|change| &change.files).filter(|(_, change)| change.file.is_none()).map(|(path, _)| path);
        let left = left.filter(|path| !is_read(path) && matches!(self.nodes.get(*path), Some(Node::File(_) | Node::Link { .. })));
        let written = stated().map(|(_, path, file)| (path, Content::from(file)));
        let placed = left.map(|path| (path, Content::Absent)).chain(written).collect::<BTreeMap<_, _>>();
        Ok(placed.into_iter().map(|(path, content)| Placement { path: path.clone(), content }).collect())
    }

    pub(crate) fn restored<'journal>(
        &self,
        former: BTreeMap<ServiceId, Option<BTreeMap<PathBuf, Record>>>,
        copies: impl Iterator<Item = (&'journal ServiceId, &'journal PathBuf, PathBuf)>,
    ) -> Vec<Placement> {
        let former = Self { records: former, nodes: self.nodes };
        let placed = copies.filter_map(|(id, path, copy)| {
            let is_reader = |claims: &Self| claims.readers(path).any(|(reader, _)| reader == id);
            let left = || self.readers(path).filter(|(reader, _)| !former.records.contains_key(*reader));
            let is_held = self.nodes.get(path).is_some_and(|node| left().any(|(_, record)| record.file.is_at(node)));
            let is_returned = is_reader(&former) || former.records.get(id).is_some_and(Option::is_none) || left().next().is_some();
            let content = match (is_returned, former.readers(path).next()) {
                _ if is_held => None,
                (true, _) => Some(Content::Copy(copy)),
                (false, None) if is_reader(self) => Some(Content::Absent),
                (false, _) => None,
            };
            Some((path, content?))
        });
        placed.collect::<BTreeMap<_, _>>().into_iter().map(|(path, content)| Placement { path: path.clone(), content }).collect()
    }

    fn readers(&self, path: &Path) -> impl Iterator<Item = (&ServiceId, &Record)> { self.records.iter().filter_map(move |(id, files)| Some((id, files.as_ref()?.get(path)?))) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn serialize<S: Serializer>(files: &BTreeMap<PathBuf, File>, serializer: S) -> Result<S::Ok, S::Error> {
    #[derive(Serialize)]
    struct Exposed<'file>(#[serde(serialize_with = "File::serialize")] &'file File);
    serializer.collect_map(files.iter().map(|(path, file)| (path, Exposed(file))))
}

pub(crate) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeMap<PathBuf, File>, D::Error> {
    #[derive(Deserialize)]
    struct Stored(#[serde(deserialize_with = "File::deserialize")] File);
    BTreeMap::<PathBuf, Stored>::deserialize(deserializer).map(|files| files.into_iter().map(|(path, Stored(file))| (path, file)).collect())
}

impl ServiceManager {
    // --- [DECLARATION]

    pub(crate) fn program_files(&self, Service { id, user, files, .. }: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
        let user = user.as_ref().map(|user| user.parse::<Owner>().map_err(|_| self.unsupported(&id.name, Field::User, user.clone()))).transpose()?;
        Ok(files.iter().map(|(path, file)| (self.file_path(id.scope, path), File { owner: file.owner.clone().or_else(|| user.clone()), ..file.clone() })).collect())
    }

    #[must_use]
    pub fn file_path(&self, scope: Scope, path: &Path) -> PathBuf {
        match (scope, path.strip_prefix("~")) {
            (Scope::User, Ok(within)) => self.home.join(within),
            (Scope::User | Scope::System, _) => path.to_owned(),
        }
    }

    pub(crate) fn file_record(&self, service: &Service) -> Result<Option<(PathBuf, Entry)>, ServiceError> {
        let files = self.program_files(service)?;
        let records = files.iter().map(|(path, file)| (path, Record::from(file))).collect::<BTreeMap<_, _>>();
        let written = records.first_key_value().map(|_| serde_json::to_vec(&records)).transpose().map_err(io::Error::from)?;
        Ok(written.map(|bytes| (self.record_path(&service.id), Entry::File(bytes))))
    }

    pub(crate) fn is_placeable(&self, path: &Path) -> bool {
        let is_plain = path.is_absolute() && path.file_name().is_some() && path.components().all(|part| matches!(part, Component::RootDir | Component::Normal(_)));
        let mut managed = Scope::ALL.into_iter().flat_map(|scope| {
            let Folders { state, programs, logs, .. } = self.folders(scope);
            [state.clone(), programs.clone(), logs.clone(), self.unit_folder(scope)]
        });
        is_plain && path.to_str().is_some() && !managed.any(|folder| path.starts_with(&folder) || folder.starts_with(path))
    }

    pub(crate) fn record_path(&self, id: &ServiceId) -> PathBuf { self.record_folder(id.scope).join(format!("{}.record", id.name)) }

    fn record_folder(&self, scope: Scope) -> PathBuf { self.folders(scope).state.join("records") }

    // --- [OBSERVATION]

    pub(crate) fn claims<'observed>(&self, files: impl IntoIterator<Item = (&'observed PathBuf, &'observed Entry)>, nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>) -> Claims<'observed> {
        let records = files.into_iter().filter_map(|(path, entry)| {
            let (id, _) = Scope::ALL.into_iter().find_map(|scope| self.identify(scope, path)).filter(|(_, kind)| *kind == FileKind::Record)?;
            let Entry::File(bytes) = entry else { return None };
            Some((id, decode(bytes).ok()))
        });
        Claims { records: records.collect(), nodes }
    }

    pub(crate) async fn former_records(&self, scope: Scope, copies: BTreeMap<&ServiceId, PathBuf>) -> Result<BTreeMap<ServiceId, Option<BTreeMap<PathBuf, Record>>>, ServiceError> {
        let held = self.machine.read_all(copies.values().map(PathBuf::as_path), scope.into()).await?;
        Ok(copies.into_iter().map(|(id, copy)| (id.clone(), held.get(&copy).map_or_else(|| Some(BTreeMap::new()), |bytes| decode(bytes).ok()))).collect())
    }

    pub(crate) async fn read_claims(&self, paths: BTreeMap<Scope, BTreeSet<&Path>>) -> Result<(BTreeMap<PathBuf, Entry>, BTreeMap<PathBuf, Node<[u8; 32]>>), ServiceError> {
        if paths.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new()));
        }
        let scopes = iter::chain([Scope::User], paths.keys().copied()).collect::<BTreeSet<_>>();
        let nodes = join_all(paths.into_iter().map(async |(scope, group)| self.machine.observe(group, scope.into()).await)).await;
        let nodes = nodes.into_iter().flatten_ok().collect::<Result<_, _>>()?;
        let records = join_all(scopes.into_iter().map(async |scope| self.machine.read_folders([self.record_folder(scope).as_path()], "", scope.into()).await)).await;
        Ok((records.into_iter().flatten_ok().collect::<Result<_, _>>()?, nodes))
    }

    // --- [PLACEMENT]

    pub(crate) async fn place_files(&self, scope: Scope, paths: BTreeSet<&Path>, placements: impl FnOnce(&Claims<'_>) -> Result<Vec<Placement>, ServiceError>) -> Result<(), ServiceError> {
        let is_shared = !paths.is_empty();
        let locks = [Scope::User, scope].into_iter().filter(|_| is_shared).map(|held| (held, self.record_folder(held).with_extension("lock"))).collect();
        let placing = async {
            let (records, nodes) = self.read_claims(is_shared.then_some((scope, paths)).into_iter().collect()).await?;
            let claims = self.claims(&records, &nodes);
            for (id, _) in claims.records.iter().filter(|(_, files)| files.is_none()) {
                tracing::warn!(service = id.name, "nobody can read which files it has, so a file it shares can change or leave without it");
            }
            Ok::<_, ServiceError>(Box::pin(self.machine.place(placements(&claims)?, scope.into())).await.map(drop)?)
        };
        self.while_locked(locks, placing.boxed_local()).await
    }
}

// --- [DECODING]

pub(crate) fn decode(record: &[u8]) -> serde_json::Result<BTreeMap<PathBuf, Record>> {
    let mut reader = serde_json::Deserializer::from_slice(record);
    let files = BTreeMap::deserialize(&mut reader)?;
    reader.end().map(|()| files)
}
