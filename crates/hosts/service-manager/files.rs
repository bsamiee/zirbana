use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use futures::FutureExt;
use futures::future::join_all;
use itertools::{EitherOrBoth, Itertools};
use serde::{Deserialize, Serialize};
use serde_with::DisplayFromStr;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Node, Owner};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::manager::{Folders, ServiceManager};
use crate::observation::Observation;
use crate::service::{File, FileKind, Service, ServiceId};
use crate::supervision::{Field, Manager, OnChange, Scope};
use crate::{launchd, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub content: Content,
    pub needs: Option<OnChange>,
    pub readers: BTreeSet<ServiceId>,
}

// --- [CLAIMS]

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
    fn is_at(&self, node: &Node<[u8; 32]>) -> bool { matches!(node, Node::File(file) if file.is(self.content, self.mode, self.owner.as_ref())) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Record {
    file: Fingerprint,
    on_change: OnChange,
}

impl From<&File> for Record {
    fn from(file: &File) -> Self { Self { file: file.into(), on_change: file.on_change } }
}

impl Record {
    fn needs(&self, file: &File, node: Option<&Node<[u8; 32]>>) -> Option<OnChange> {
        let is_current = self.file == Fingerprint::from(file) && node.is_some_and(|node| self.file.is_at(node));
        match (is_current, self.on_change == file.on_change) {
            (true, true) => None,
            (true, false) => Some(OnChange::None),
            (false, _) if (self.file.mode, &self.file.owner) == (file.mode, &file.owner) => Some(file.on_change),
            (false, _) => Some(OnChange::Restart),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Claims<'observed> {
    records: BTreeMap<ServiceId, BTreeMap<PathBuf, Record>>,
    unread: BTreeSet<ServiceId>,
    nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>,
}

impl Claims<'_> {
    pub(crate) fn paths(&self) -> impl Iterator<Item = (Scope, &PathBuf)> { self.records.iter().flat_map(|(id, files)| files.keys().map(move |path| (id.scope, path))) }

    pub(crate) fn keeper(&self, id: &ServiceId) -> Scope { iter::chain(self.records.keys(), &self.unread).filter(|other| other.name == id.name).map(|other| other.scope).fold(id.scope, Ord::max) }

    fn readers(&self, path: &Path) -> impl Iterator<Item = (&ServiceId, &Record)> { self.records.iter().filter_map(move |(id, files)| Some((id, files.get(path)?))) }

    pub(crate) fn changes(&self, id: &ServiceId, files: BTreeMap<PathBuf, File>) -> BTreeMap<PathBuf, FileChange> {
        let recorded = self.records.get(id).into_iter().flatten();
        let changes = files.into_iter().merge_join_by(recorded, |(path, _), (other, _)| path.cmp(other)).map(|pair| {
            let (path, content, needs) = match pair {
                EitherOrBoth::Both((path, file), (_, record)) => {
                    let needs = record.needs(&file, self.nodes.get(&path));
                    (path, file.into(), needs)
                }
                EitherOrBoth::Left((path, file)) => (path, file.into(), Some(OnChange::Restart)),
                EitherOrBoth::Right((path, _)) => (path.clone(), Content::Absent, Some(OnChange::Restart)),
            };
            let readers = self.readers(&path).map(|(reader, _)| reader).filter(|reader| *reader != id).cloned().collect();
            (path, FileChange { content, needs, readers })
        });
        changes.collect()
    }

    // --- [REFUSALS]

    pub(crate) fn refusals<'plan>(&self, is_changing: impl Fn(&ServiceId) -> bool, declared: impl Iterator<Item = (&'plan ServiceId, &'plan PathBuf, &'plan Content)> + Clone) -> Vec<ServiceError> {
        let declarations = grouped::<_, _, Vec<_>>(declared.clone().map(|(id, path, content)| (path, [(id, content)])));
        let contradicting = declarations.into_iter().filter_map(|(path, declarations)| {
            let ((id, content), others) = declarations.split_first()?;
            let (other, _) = others.iter().find(|(other, shared)| other.scope != id.scope || shared != content)?;
            Some(ServiceError::ContestedFile { path: path.clone(), services: [(*id).clone(), (*other).clone()] })
        });
        declared.filter_map(|(id, path, content)| self.refusal(&is_changing, id, path, content)).chain(contradicting).collect()
    }

    fn refusal(&self, is_changing: impl Fn(&ServiceId) -> bool, id: &ServiceId, path: &Path, content: &Content) -> Option<ServiceError> {
        let node = self.nodes.get(path);
        let is_known = |node: &Node<[u8; 32]>| node.matches(content) || self.readers(path).any(|(reader, record)| reader == id && record.file.is_at(node));
        let changed = node.filter(|node| !is_known(node));
        let is_leaving = |reader: &ServiceId| is_changing(reader) && (reader.scope == id.scope || reader.name == id.name);
        let is_conflicting = |(reader, record): &(&ServiceId, &Record)| reader.scope != id.scope || changed.is_some_and(|node| record.file.is_at(node));
        let holder = self.readers(path).filter(|(reader, _)| *reader != id && !is_leaving(reader)).find(is_conflicting);
        let is_foreign = node.is_some() && self.readers(path).next().is_none() && !self.unread.iter().any(|former| former.name == id.name && is_changing(former));
        let contested = holder.map(|(holder, _)| ServiceError::ContestedFile { path: path.to_owned(), services: [id.clone(), holder.clone()] });
        contested.or_else(|| is_foreign.then(|| ServiceError::ForeignFile { service: id.clone(), path: path.to_owned() }))
    }

    // --- [PLACEMENTS]

    fn placements(&self, planned: &BTreeSet<ServiceId>, exchanged: &BTreeMap<&ServiceId, &BTreeMap<PathBuf, Content>>) -> Result<BTreeMap<PathBuf, Content>, ServiceError> {
        let files = exchanged.iter().flat_map(|(id, files)| files.iter().map(move |(path, content)| (*id, path, content)));
        let placed = files.map(|(id, path, content)| {
            let node = self.nodes.get(path);
            let mut others = self.readers(path).filter(|(reader, _)| !exchanged.contains_key(reader));
            let is_placed = match content {
                Content::Absent => matches!(node, Some(Node::File(_) | Node::Link { .. })) && others.next().is_none(),
                Content::Copy(_) => !node.is_some_and(|node| others.any(|(_, record)| record.file.is_at(node))),
                Content::File { .. } | Content::Link(_) => self.refusal(|reader| planned.contains(reader), id, path, content).map_or(Ok(true), Err)?,
            };
            Ok::<_, ServiceError>(is_placed.then(|| (path.clone(), content.clone())))
        });
        let placed = placed.flatten_ok().collect::<Result<Vec<_>, _>>()?;
        Ok(placed.into_iter().sorted_by_key(|(_, content)| !matches!(content, Content::Absent)).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    // --- [DECLARATION]

    pub fn files(&self, service: &Service) -> Result<BTreeMap<PathBuf, Content>, ServiceError> {
        self.refusals(service, &Observation::default(), |_| false).into_iter().next().map_or(Ok(()), Err)?;
        self.render(service)
    }

    pub(crate) fn render(&self, service: &Service) -> Result<BTreeMap<PathBuf, Content>, ServiceError> {
        let units = match self.manager {
            Manager::Launchd => launchd::render_job(self, service),
            Manager::Systemd => systemd::render_units(self, service),
        }?;
        let files = self.program_files(service)?.iter().map(|(path, file)| (path.clone(), Record::from(file))).collect::<BTreeMap<_, _>>();
        let record = files.first_key_value().map(|_| self.recorded(&service.id, &files)).transpose()?;
        Ok(units.into_iter().chain(record).collect())
    }

    pub(crate) fn program_files(&self, Service { id, user, files, .. }: &Service) -> Result<BTreeMap<PathBuf, File>, ServiceError> {
        let user = user.as_ref().map(|user| user.parse::<Owner>().map_err(|_| self.unsupported(&id.name, Field::User, user.clone()))).transpose()?;
        Ok(files.iter().map(|(path, file)| (self.file_path(id.scope, path), File { owner: file.owner.clone().or_else(|| user.clone()), ..file.clone() })).collect())
    }

    pub fn file_path(&self, scope: Scope, path: &Path) -> PathBuf {
        match (scope, path.strip_prefix("~")) {
            (Scope::User, Ok(within)) => self.home.join(within),
            (Scope::User | Scope::System, _) => path.to_owned(),
        }
    }

    fn recorded(&self, id: &ServiceId, files: &BTreeMap<PathBuf, Record>) -> Result<(PathBuf, Content), ServiceError> {
        Ok((self.record_path(id), Content::file(serde_json::to_vec(files).map_err(io::Error::from)?, 0o600)))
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

    pub(crate) fn claims<'observed>(&self, files: impl IntoIterator<Item = (&'observed PathBuf, &'observed Content)>, nodes: &'observed BTreeMap<PathBuf, Node<[u8; 32]>>) -> Claims<'observed> {
        let records = files.into_iter().filter_map(|(path, content)| {
            let (id, _) = self.identify(path).filter(|(_, kind)| *kind == FileKind::Record)?;
            Some(decode(content.bytes()?).map(|files| (id.clone(), files)).map_err(|_| id))
        });
        let (records, unread) = records.partition_result();
        Claims { records, unread, nodes }
    }

    pub(crate) async fn read_claims(&self, paths: BTreeMap<Scope, BTreeSet<&Path>>) -> Result<(BTreeMap<PathBuf, Content>, BTreeMap<PathBuf, Node<[u8; 32]>>), ServiceError> {
        let scopes = paths.keys().flat_map(|scope| [Scope::User, *scope]).collect::<BTreeSet<_>>();
        let nodes = join_all(paths.into_iter().map(async |(scope, group)| self.machine.with_privilege(scope.into()).observe(group).await)).await;
        let nodes = nodes.into_iter().flatten_ok().collect::<Result<_, _>>()?;
        let records = join_all(scopes.into_iter().map(async |scope| self.machine.with_privilege(scope.into()).read_folders([&self.record_folder(scope)], "").await)).await;
        Ok((records.into_iter().flatten_ok().collect::<Result<_, _>>()?, nodes))
    }

    // --- [PLACEMENT]

    pub(crate) fn record_locks(&self, scope: Scope) -> BTreeMap<Scope, PathBuf> { [Scope::User, scope].map(|scope| (scope, self.record_folder(scope).with_extension("lock"))).into() }

    pub(crate) async fn place_files(
        &self,
        scope: Scope,
        own: impl Iterator<Item = (PathBuf, Content)>,
        planned: &BTreeSet<ServiceId>,
        files: &BTreeMap<&ServiceId, &BTreeMap<PathBuf, Content>>,
    ) -> Result<(), ServiceError> {
        let shared = grouped::<_, _, BTreeSet<_>>(files.values().flat_map(|files| files.keys()).map(|path| (scope, [path.as_path()])));
        let locks = shared.keys().flat_map(|scope| self.record_locks(*scope)).collect();
        let placing = async {
            let (records, nodes) = self.read_claims(shared).await?;
            let mut claims = self.claims(&records, &nodes);
            claims.unread.iter().for_each(|id| tracing::warn!(service = id.name, "nobody can read which files it has, so a file it shares can change or leave without it"));
            claims.unread.extend(planned.iter().filter(|other| other.scope != scope && !claims.records.contains_key(*other)).cloned());
            self.write(scope, own.chain(claims.placements(planned, files)?)).await
        };
        self.while_locked(locks, placing.boxed_local()).await
    }

    pub(crate) async fn write(&self, scope: Scope, placements: impl IntoIterator<Item = (PathBuf, Content)>) -> Result<(), ServiceError> {
        Ok(Box::pin(self.machine.with_privilege(scope.into()).place(placements)).await.map(drop)?)
    }
}

// --- [DECODING]

pub(crate) fn decode(record: &[u8]) -> serde_json::Result<BTreeMap<PathBuf, Record>> {
    let mut reader = serde_json::Deserializer::from_slice(record);
    let files = BTreeMap::deserialize(&mut reader)?;
    reader.end().map(|()| files)
}
