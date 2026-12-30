use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use futures::FutureExt;
use futures::future::join_all;
use itertools::{Either, EitherOrBoth, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::DisplayFromStr;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Entry, Node, Owner, Placement};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::manager::{Folders, ServiceManager};
use crate::service::{File, FileKind, Service, ServiceId};
use crate::status::{ProcessState, ServiceStatus};
use crate::supervision::{Field, OnChange, Scope, ServiceReload};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    Unchanged(File),
    Write { file: File, needs: OnChange },
    Release,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub action: FileAction,
    pub readers: BTreeSet<ServiceId>,
}

impl FileChange {
    #[must_use]
    pub const fn needs(&self) -> Option<OnChange> {
        match self.action {
            FileAction::Unchanged(_) => None,
            FileAction::Write { needs, .. } => Some(needs),
            FileAction::Release => Some(OnChange::Restart),
        }
    }

    pub(crate) const fn file(&self) -> Option<&File> {
        match &self.action {
            FileAction::Unchanged(file) | FileAction::Write { file, .. } => Some(file),
            FileAction::Release => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileState {
    Absent,
    Current,
    Outdated,
}

// --- [CLAIMS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
struct Reader {
    pid: NonZero<u32>,
    since: Option<Timestamp>,
}

impl Reader {
    const fn new(status: &ServiceStatus) -> Option<Self> {
        match status.process {
            ProcessState::Running { pid } => Some(Self { pid, since: status.since }),
            ProcessState::NotLoaded | ProcessState::Ended(_) => None,
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outdated: Option<Reader>,
}

impl From<&File> for Record {
    fn from(file: &File) -> Self { Self { file: file.into(), on_change: file.on_change, outdated: None } }
}

impl Record {
    fn outdated_by(&self, status: Option<&ServiceStatus>) -> Option<Reader> { self.outdated.filter(|reader| status.and_then(Reader::new) == Some(*reader)) }

    fn replaced(self, content: [u8; 32], is_changed: bool, status: &ServiceStatus) -> Self {
        let outdated = if is_changed || self.file.content != content { Reader::new(status) } else { self.outdated_by(Some(status)) };
        Self { file: Fingerprint { content, ..self.file }, outdated, ..self }
    }

    fn action(&self, file: File, node: Option<&Node<[u8; 32]>>, status: Option<&ServiceStatus>) -> FileAction {
        let is_current = self.file == Fingerprint::from(&file) && node.is_some_and(|node| self.file.is_at(node)) && self.outdated_by(status).is_none();
        match (is_current, self.on_change == file.on_change) {
            (true, true) => FileAction::Unchanged(file),
            (true, false) => FileAction::Write { file, needs: OnChange::None },
            (false, _) if (self.file.mode, &self.file.owner) == (file.mode, &file.owner) => FileAction::Write { needs: file.on_change, file },
            (false, _) => FileAction::Write { file, needs: OnChange::Restart },
        }
    }
}

#[derive(Debug)]
pub(crate) struct Claims<'observed> {
    records: BTreeMap<ServiceId, BTreeMap<PathBuf, Record>>,
    unreadable: BTreeSet<ServiceId>,
    nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>,
}

impl<'observed> Claims<'observed> {
    fn new<'record>(records: impl IntoIterator<Item = (ServiceId, &'record [u8])>, nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>) -> Self {
        let (records, unreadable) = records.into_iter().partition_map(|(id, record)| match decode(record) {
            Ok(files) => Either::Left((id, files)),
            Err(_) => Either::Right(id),
        });
        Self { records, unreadable, nodes }
    }

    pub(crate) fn paths(&self) -> impl Iterator<Item = (Scope, &PathBuf)> { self.records.iter().flat_map(|(id, files)| files.keys().map(move |path| (id.scope, path))) }

    fn readers(&self, path: &Path) -> impl Iterator<Item = (&ServiceId, &Record)> { self.records.iter().filter_map(move |(id, files)| Some((id, files.get(path)?))) }

    fn record(&self, id: &ServiceId, path: &Path) -> Option<&Record> { self.records.get(id)?.get(path) }

    pub(crate) fn changes(&self, id: &ServiceId, files: BTreeMap<PathBuf, File>, status: Option<&ServiceStatus>) -> BTreeMap<PathBuf, FileChange> {
        let recorded = self.records.get(id).into_iter().flatten();
        let actions = files.into_iter().merge_join_by(recorded, |(path, _), (other, _)| path.cmp(other)).map(|pair| match pair {
            EitherOrBoth::Both((path, file), (_, record)) => {
                let action = record.action(file, self.nodes.get(&path), status);
                (path, action)
            }
            EitherOrBoth::Left((path, file)) => (path, FileAction::Write { file, needs: OnChange::Restart }),
            EitherOrBoth::Right((path, _)) => (path.clone(), FileAction::Release),
        });
        let changes = actions.map(|(path, action)| {
            let readers = self.readers(&path).map(|(reader, _)| reader).filter(|reader| *reader != id).cloned().collect();
            (path, FileChange { action, readers })
        });
        changes.collect()
    }

    // --- [REFUSALS]

    pub(crate) fn refusals<'plan>(&self, is_changing: impl Fn(&ServiceId) -> bool, declared: impl Iterator<Item = (&'plan ServiceId, &'plan PathBuf, &'plan File)> + Clone) -> Vec<ServiceError> {
        let declarations = grouped::<_, _, Vec<_>>(declared.clone().map(|(id, path, file)| (path, [(id, file)])));
        let contradicting = declarations.into_iter().filter_map(|(path, declarations)| {
            let ((id, file), others) = declarations.split_first()?;
            let (other, _) = others.iter().find(|(_, other)| (&other.bytes, other.mode, &other.owner) != (&file.bytes, file.mode, &file.owner))?;
            Some(ServiceError::ContestedFile { path: path.clone(), services: [(*id).clone(), (*other).clone()] })
        });
        declared.filter_map(|(id, path, file)| self.refusal(&is_changing, id, path, file)).chain(contradicting).collect()
    }

    fn refusal(&self, is_changing: impl Fn(&ServiceId) -> bool, id: &ServiceId, path: &Path, file: &File) -> Option<ServiceError> {
        let node = self.nodes.get(path);
        let is_known = |node| Fingerprint::from(file).is_at(node) || self.record(id, path).is_some_and(|record| record.file.is_at(node));
        let changed = node.filter(|node| !is_known(*node));
        let is_conflicting = |(reader, record): &(&ServiceId, &Record)| reader.scope != id.scope || changed.is_some_and(|node| record.file.is_at(node));
        let holder = self.readers(path).filter(|(reader, _)| *reader != id && !is_changing(reader)).find(is_conflicting);
        let is_foreign = node.is_some() && self.readers(path).next().is_none() && !self.unreadable.contains(id);
        let contested = holder.map(|(holder, _)| ServiceError::ContestedFile { path: path.to_owned(), services: [id.clone(), holder.clone()] });
        contested.or_else(|| is_foreign.then(|| ServiceError::ForeignFile { service: id.clone(), path: path.to_owned() }))
    }

    // --- [PLACEMENTS]

    pub(crate) fn placements(&self, planned: &BTreeSet<&ServiceId>, changes: &[(&ServiceId, &BTreeMap<PathBuf, FileChange>)]) -> Result<Vec<Placement>, ServiceError> {
        let changing = changes.iter().map(|(id, _)| *id).collect::<BTreeSet<_>>();
        let files = || changes.iter().flat_map(|(id, files)| files.iter().map(move |(path, change)| (*id, path, change.file())));
        let declared = || files().filter_map(|(id, path, file)| Some((id, path, file?)));
        declared().find_map(|(id, path, file)| self.refusal(|reader| planned.contains(reader), id, path, file)).map_or(Ok(()), Err)?;
        let is_replaceable = |path: &PathBuf| matches!(self.nodes.get(path), Some(Node::File(_) | Node::Link { .. }));
        let is_unread = |path: &PathBuf| self.readers(path).all(|(reader, _)| changing.contains(reader));
        let released = files().filter(|(_, path, file)| file.is_none() && is_unread(path) && is_replaceable(path)).map(|(_, path, _)| (path, Content::Absent));
        let placed = released.chain(declared().map(|(_, path, file)| (path, Content::from(file)))).collect::<BTreeMap<_, _>>();
        Ok(placed.into_iter().map(Placement::from).collect())
    }

    pub(crate) fn restored(&self, former: &Claims<'_>, copies: Vec<(&ServiceId, &PathBuf, PathBuf)>) -> Vec<Placement> {
        let reverting = copies.iter().map(|(id, ..)| *id).collect::<BTreeSet<_>>();
        let placed = copies.into_iter().filter_map(|(id, path, copy)| {
            let mut others = self.readers(path).filter(|(reader, _)| !reverting.contains(reader)).peekable();
            let is_read = others.peek().is_some() || former.record(id, path).is_some() || former.unreadable.contains(id);
            let is_new = self.record(id, path).is_some() && former.readers(path).next().is_none();
            let is_theirs = self.nodes.get(path).is_some_and(|node| others.any(|(_, record)| record.file.is_at(node)));
            let content = match (is_theirs, is_read, is_new) {
                (true, ..) | (false, false, false) => None,
                (false, true, _) => Some(Content::Copy(copy)),
                (false, false, true) => Some(Content::Absent),
            };
            Some((path, content?))
        });
        placed.collect::<BTreeMap<_, _>>().into_iter().map(Placement::from).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

    // --- [OBSERVATION]

    pub(crate) fn claims<'observed>(&self, files: impl IntoIterator<Item = (&'observed PathBuf, &'observed Entry)>, nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>) -> Claims<'observed> {
        let records = files.into_iter().filter_map(|(path, entry)| match (Scope::ALL.into_iter().find_map(|scope| self.identify(scope, path))?, entry) {
            ((id, FileKind::Record), Entry::File(record)) => Some((id, record.as_slice())),
            _ => None,
        });
        Claims::new(records, nodes)
    }

    pub(crate) async fn read_claims(&self, paths: BTreeMap<Scope, BTreeSet<&Path>>) -> Result<(BTreeMap<PathBuf, Entry>, BTreeMap<PathBuf, Node<[u8; 32]>>), ServiceError> {
        if paths.is_empty() {
            return Ok((BTreeMap::new(), BTreeMap::new()));
        }
        let scopes = iter::chain([Scope::User], paths.keys().copied()).collect::<BTreeSet<_>>();
        let nodes = join_all(paths.into_iter().map(async |(scope, group)| self.machine.with_privilege(scope.into()).observe(group).await)).await;
        let nodes = nodes.into_iter().flatten_ok().collect::<Result<_, _>>()?;
        let records = join_all(scopes.into_iter().map(async |scope| self.machine.with_privilege(scope.into()).read_folders([self.record_folder(scope).as_path()], "").await)).await;
        Ok((records.into_iter().flatten_ok().collect::<Result<_, _>>()?, nodes))
    }

    // --- [REPLACEMENT]

    pub async fn replace_file<E: From<ServiceError> + 'static>(&self, id: &ServiceId, path: &Path, update: impl FnOnce(&[u8]) -> Result<Option<Vec<u8>>, E>) -> Result<FileState, E> {
        let path = self.file_path(id.scope, path);
        let replacing = async {
            let machine = self.machine.with_privilege(id.scope.into());
            let unfinished = machine.contents::<()>([self.stage_path(id).as_path()]).await.map_err(ServiceError::from)?;
            unfinished.is_empty().ok_or_else(|| ServiceError::Unfinished { service: id.clone() })?;
            let supervisor = self.supervisor(id.scope, id.scope.into()).await?;
            let records = machine.read_folders([self.record_folder(id.scope).as_path()], "").await.map_err(ServiceError::from)?;
            let records = self.claims(&records, &BTreeMap::new()).records.into_iter().filter(|(_, files)| files.contains_key(&path)).collect::<BTreeMap<_, _>>();
            let file = machine.observe::<Vec<u8>>([path.as_path()]).await.map_err(ServiceError::from)?.remove(&path);
            let (Some(Node::File(file)), true) = (file, records.contains_key(id)) else { return Ok(FileState::Absent) };
            let next = update(&file.content)?.filter(|content| *content != file.content);
            let content = Sha256::digest(next.as_ref().unwrap_or(&file.content)).0;

            let statuses = join_all(records.keys().map(|reader| supervisor.status(&reader.name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
            let records = iter::zip(records, statuses).map(|((reader, files), status)| {
                let files = files.into_iter().map(|(at, record)| if at == path { (at, record.replaced(content, next.is_some(), &status)) } else { (at, record) });
                (reader, files.collect::<BTreeMap<_, _>>())
            });
            let records = records.collect::<BTreeMap<_, _>>();
            let recorded = records.get(id).and_then(|files| files.get(&path));
            let state = recorded.and_then(|record| record.outdated).map_or(FileState::Current, |_| FileState::Outdated);
            let replaced = next.zip(recorded).map(|(bytes, record)| Content::from(&File { bytes, mode: record.file.mode, owner: record.file.owner.clone(), .. }));
            let placements = records.iter().map(|(reader, files)| self.recorded_files(reader, files)).collect::<Result<Vec<_>, _>>()?;
            self.write(id.scope, placements.into_iter().chain(replaced.map(|content| Placement { path: path.clone(), content })).collect()).await?;
            Ok(state)
        };
        self.while_locked(self.record_locks(id.scope), replacing.boxed_local()).await
    }

    pub async fn reload(&self, id: &ServiceId, by: &ServiceReload, within: Duration) -> Result<(), ServiceError> {
        let reloading = async {
            let supervisor = self.supervisor(id.scope, id.scope.into()).await?;
            let ProcessState::Running { .. } = supervisor.status(&id.name).await?.process else { return Ok(()) };
            supervisor.reload(&id.name, by, within).await?;
            let Some(record) = self.machine.with_privilege(id.scope.into()).read(&self.record_path(id)).await? else { return Ok(()) };
            let files = decode(&record).map_err(io::Error::from)?.into_iter().map(|(path, record)| {
                let outdated = record.outdated.filter(|_| record.on_change != OnChange::Reload);
                (path, Record { outdated, ..record })
            });
            self.write(id.scope, vec![self.recorded_files(id, &files.collect())?]).await
        };
        self.while_locked(self.record_locks(id.scope), reloading.boxed_local()).await
    }

    fn recorded_files(&self, id: &ServiceId, files: &BTreeMap<PathBuf, Record>) -> Result<Placement, ServiceError> {
        Ok(Placement { path: self.record_path(id), content: Content::file(serde_json::to_vec(files).map_err(io::Error::from)?, 0o600) })
    }

    pub(crate) fn record_locks(&self, scope: Scope) -> BTreeMap<Scope, PathBuf> { [Scope::User, scope].map(|scope| (scope, self.record_folder(scope).with_extension("lock"))).into() }

    // --- [PLACEMENT]

    pub(crate) async fn place_files(&self, scope: Scope, paths: BTreeSet<&Path>, placements: impl FnOnce(&Claims<'_>) -> Result<Vec<Placement>, ServiceError>) -> Result<(), ServiceError> {
        let shared = (!paths.is_empty()).then_some((scope, paths));
        let locks = shared.as_ref().map_or_default(|(scope, _)| self.record_locks(*scope));
        let placing = async {
            let (records, nodes) = self.read_claims(shared.into_iter().collect()).await?;
            let claims = self.claims(&records, &nodes);
            claims.unreadable.iter().for_each(|id| tracing::warn!(service = id.name, "nobody can read which files it has, so a file it shares can change or leave without it"));
            self.write(scope, placements(&claims)?).await
        };
        self.while_locked(locks, placing.boxed_local()).await
    }

    pub(crate) async fn restore_files(&self, scope: Scope, units: Vec<Placement>, records: BTreeMap<ServiceId, PathBuf>, copies: Vec<(&ServiceId, &PathBuf, PathBuf)>) -> Result<(), ServiceError> {
        let contents = self.machine.with_privilege(scope.into()).contents::<Vec<u8>>(records.values().map(PathBuf::as_path)).await?;
        let paths = copies.iter().map(|(_, path, _)| path.as_path()).collect();
        let placements = |claims: &Claims<'_>| {
            let records = records.into_iter().filter_map(|(id, copy)| Some((id, contents.get(&copy)?.as_slice())));
            Ok::<_, ServiceError>(units.into_iter().chain(claims.restored(&Claims::new(records, claims.nodes), copies)).collect::<Vec<_>>())
        };
        self.place_files(scope, paths, placements).await
    }

    pub(crate) async fn write(&self, scope: Scope, placements: Vec<Placement>) -> Result<(), ServiceError> {
        Ok(Box::pin(self.machine.with_privilege(scope.into()).place(placements)).await.map(drop)?)
    }
}

// --- [DECODING]

pub(crate) fn decode(record: &[u8]) -> serde_json::Result<BTreeMap<PathBuf, Record>> {
    let mut reader = serde_json::Deserializer::from_slice(record);
    let files = BTreeMap::deserialize(&mut reader)?;
    reader.end().map(|()| files)
}
