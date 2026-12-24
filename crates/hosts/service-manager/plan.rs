use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::Direction;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;

use crate::errors::ServiceError;
use crate::manager::ServiceManager;
use crate::readiness::Readiness;
use crate::service::{File, FileKind, Restart, Scope, Service, ServiceId, Start, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start(BTreeMap<PathBuf, File>),
    Restart(BTreeMap<PathBuf, File>),
    Install(BTreeMap<PathBuf, File>),
    Unchanged,
    Remove(BTreeSet<PathBuf>),
    Overridden(NEVec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub service: ServiceId,
    pub action: Action,
    pub upload: Option<(PathBuf, PathBuf)>,
    pub readiness: Option<Box<Readiness>>,
}

impl Change {
    pub(crate) fn paths(&self) -> impl Iterator<Item = &PathBuf> {
        match &self.action {
            Action::Start(files) | Action::Restart(files) | Action::Install(files) => Some(Either::Left(files.keys())),
            Action::Remove(paths) => Some(Either::Right(paths.iter())),
            Action::Unchanged | Action::Overridden(_) => None,
        }
        .into_iter()
        .flatten()
    }

    pub(crate) fn overridden(&self) -> Option<ServiceError> {
        match &self.action {
            Action::Overridden(paths) => Some(ServiceError::Overridden { service: self.service.clone(), paths: paths.clone() }),
            Action::Start(_) | Action::Restart(_) | Action::Install(_) | Action::Unchanged | Action::Remove(_) => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Plan {
    pub(crate) stages: Vec<Vec<ServiceChange>>,
    pub(crate) interrupted: BTreeSet<PathBuf>,
}

#[derive(Debug)]
pub(crate) struct ServiceChange {
    pub(crate) name: String,
    pub(crate) changes: Vec<Change>,
    pub(crate) after: BTreeSet<String>,
}

impl Plan {
    pub fn stages(&self) -> impl Iterator<Item = impl Iterator<Item = &Change>> { self.stages.iter().map(|stage| stage.iter().flat_map(|service| &service.changes)) }

    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.stages.extend(other.stages);
        self.interrupted.extend(other.interrupted);
        self
    }

    pub fn interrupted(&self) -> impl Iterator<Item = &Path> { self.interrupted.iter().map(PathBuf::as_path) }
}

struct UnitSpec<'service> {
    service: &'service Service,
    files: BTreeMap<PathBuf, File>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let Observation { files: held, services: loaded, digests, offline, interrupted, .. } = observation;
        let refused = services.iter().flat_map(|service| self.manager.native().refused(self, service, observation).into_iter().map(|(field, found)| self.unsupported(&service.id.name, field, found)));
        let unowned = services.iter().filter(|service| !is_owned(prefix, &service.id.name)).map(|service| ServiceError::Unowned { service: service.id.name.clone(), prefix: prefix.to_owned() });
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (wanted, failed): (BTreeMap<_, _>, Vec<_>) = services.iter().map(|service| self.files(service).map(|files| (service.id.name.as_str(), UnitSpec { service, files }))).partition_result();
        NEVec::try_from_vec(unowned.chain(refused).chain(failed).chain(duplicates).collect()).map_or(Ok(()), Err)?;

        let timers = self.timers(prefix, held);
        let mut overrides = wanted.iter().filter_map(|(&name, wanted)| Some((name, self.overrides(wanted, observation, &timers)?))).collect::<BTreeMap<_, _>>();
        let mut removals = self.removals(prefix, &wanted, observation, |id| overrides.contains_key(id.name.as_str()) || timers.contains_key(id));

        let graph = dependencies(&wanted)?;
        let ranks = toposort(&graph, None).unwrap_or_default().into_iter().fold(BTreeMap::<_, usize>::new(), |mut ranks, name| {
            let rank = graph.neighbors_directed(name, Direction::Incoming).filter_map(|parent| ranks.get(&parent)).map(|rank| rank + 1).max().unwrap_or(0);
            ranks.insert(name, rank);
            ranks
        });
        let grouping = |name: String, changes: Vec<Change>, after| ServiceChange { name, changes, after };
        let ranked = wanted.into_iter().map(|(name, UnitSpec { service, files })| {
            let mut changes = removals.remove(name).unwrap_or_default();
            let cleared = changes.iter().any(|change| change.service == service.id);
            let status = loaded.get(&service.id).filter(|_| !cleared);
            let running = (!offline.contains(&service.id.scope)).then(|| status.is_some_and(|status| is_loaded(service, status)));
            let upload = self.upload(service);
            let uploaded = upload.as_ref().is_none_or(|(copy, source)| !cleared && digests.get(source).is_some_and(|stated| digests.get(copy) == Some(stated)));
            let outdated = !uploaded || status.is_some_and(|status| status.needs_reload);
            let differs = outdated || files.iter().any(|(path, file)| held.get(path) != Some(&file.bytes));
            let action = match (overrides.remove(name), service.start, status.and_then(|status| status.enabled), running) {
                (Some(paths), ..) => Action::Overridden(paths),
                (None, Start::Manual, Some(true), _) if !differs => Action::Install(files),
                (None, Start::Boot | Start::Login, Some(false), Some(true)) if !differs => Action::Start(files),
                (None, start, _, running) => action(start, running, differs, files),
            };
            let readiness = service.readiness.as_ref().filter(|readiness| self.manager.native().waits_outside(readiness)).cloned().map(Box::new);
            let (upload, readiness) = match &action {
                Action::Start(_) | Action::Restart(_) => (upload, readiness),
                Action::Install(_) => (upload, None),
                Action::Unchanged | Action::Remove(_) | Action::Overridden(_) => (None, None),
            };
            changes.push(Change { service: service.id.clone(), action, upload, readiness });
            let after = graph.neighbors_directed(name, Direction::Incoming).map(str::to_owned).collect();
            (ranks.get(name).copied().unwrap_or_default(), [grouping(name.to_owned(), changes, after)])
        });
        let stages = grouped::<_, _, Vec<_>>(ranked).into_values().collect::<Vec<_>>();
        let retired = removals.into_iter().map(|(name, changes)| grouping(name, changes, BTreeSet::new())).collect::<Vec<_>>();
        Ok(Plan { stages: core::iter::once(retired).chain(stages).filter(|stage| !stage.is_empty()).collect(), interrupted: interrupted.clone() })
    }

    fn owner(&self, prefix: &str, path: &Path) -> Option<(ServiceId, FileKind)> {
        let kind = FileKind::of(path)?;
        let name = path.file_stem()?.to_str()?;
        let parent = path.parent()?;
        let scope = Scope::ALL.into_iter().find(|&scope| parent == self.units(scope) || parent == self.folders(scope).state)?;
        let id = is_owned(prefix, name).then(|| ServiceId::new(name.to_owned(), scope))?;
        let owned = match kind {
            FileKind::Service | FileKind::PropertyList => [Start::Login, Start::Manual].into_iter().any(|start| self.unit_path(&id, start) == path),
            FileKind::Timer | FileKind::Environment => self.associated_paths(&id, true).any(|owned| owned == path),
        };
        owned.then_some((id, kind))
    }

    fn timers(&self, prefix: &str, held: &BTreeMap<PathBuf, Vec<u8>>) -> BTreeMap<ServiceId, PathBuf> {
        held.iter()
            .filter_map(|(path, bytes)| {
                let (id, kind) = self.owner(prefix, path)?;
                self.manager.native().is_schedule(kind, bytes).then(|| (id, path.clone()))
            })
            .collect()
    }

    fn overrides(&self, UnitSpec { service, files }: &UnitSpec<'_>, observation: &Observation, timers: &BTreeMap<ServiceId, PathBuf>) -> Option<NEVec<PathBuf>> {
        let unit = self.unit_path(&service.id, service.start);
        let native = native_overrides(&service.id, observation, &unit, |path| files.contains_key(path));
        NEVec::try_from_vec(native.into_iter().chain(timers.get(&service.id).cloned()).unique().collect())
    }

    fn removals(&self, prefix: &str, wanted: &BTreeMap<&str, UnitSpec<'_>>, observation: &Observation, kept: impl Fn(&ServiceId) -> bool) -> BTreeMap<String, Vec<Change>> {
        let filed = observation.files.keys().filter_map(|path| {
            let (id, kind) = self.owner(prefix, path)?;
            (kind != FileKind::Timer).then(|| (id, Some(path.clone())))
        });
        let listed = observation.services.keys().filter(|id| is_owned(prefix, &id.name)).map(|id| (id.clone(), None));
        let present = grouped::<_, _, BTreeSet<PathBuf>>(filed.chain(listed));
        grouped(present.into_iter().filter(|(id, _)| !kept(id)).filter_map(|(id, paths)| {
            let own = wanted.get(id.name.as_str()).filter(|wanted| wanted.service.id.scope == id.scope);
            let stray = paths.into_iter().filter(|path| own.is_none_or(|owned| !owned.files.contains_key(path))).collect::<BTreeSet<_>>();
            (own.is_none() || !stray.is_empty()).then(|| {
                let unit = self.unit_path(&id, Start::Login);
                let manual = self.unit_path(&id, Start::Manual);
                let overrides = native_overrides(&id, observation, &unit, |path| path == &unit || path == &manual);
                let action = NEVec::try_from_vec(overrides).map_or_else(|| Action::Remove(stray.into_iter().chain(self.associated_paths(&id, false)).collect()), Action::Overridden);
                (id.name.clone(), [Change { service: id, action, upload: None, readiness: None }])
            })
        }))
    }
}

fn native_overrides(id: &ServiceId, observation: &Observation, unit: &Path, owns: impl Fn(&PathBuf) -> bool) -> Vec<PathBuf> {
    let status = observation.services.get(id);
    let masked = status.is_some_and(|status| status.masked) || (FileKind::of(unit) == Some(FileKind::Service) && observation.files.get(unit).is_some_and(Vec::is_empty));
    let drop_in = format!("{}.service.d", id.name);
    let fragments = status.into_iter().filter_map(|status| status.fragment.as_ref()).filter(|path| !owns(path));
    let drop_ins = status.into_iter().flat_map(|status| &status.drop_ins).filter(|path| path.parent().and_then(Path::file_name).is_some_and(|name| name == drop_in.as_str()));
    drop_ins.chain(fragments).cloned().chain(masked.then(|| unit.to_owned())).unique().collect()
}

fn dependencies<'service>(wanted: &BTreeMap<&'service str, UnitSpec<'service>>) -> Result<DiGraphMap<&'service str, ()>, ServiceError> {
    let mut graph = DiGraphMap::new();
    wanted.keys().for_each(|&name| {
        graph.add_node(name);
    });
    wanted.values().for_each(|UnitSpec { service, .. }| {
        service.after.iter().filter(|before| wanted.contains_key(before.as_str())).for_each(|before| {
            graph.add_edge(before.as_str(), service.id.name.as_str(), ());
        });
    });
    let cycles = tarjan_scc(&graph).into_iter().filter(|component| match component.as_slice() {
        [name] => graph.contains_edge(*name, *name),
        component => !component.is_empty(),
    });
    let services = cycles.flatten().map(str::to_owned).sorted().collect::<Vec<_>>();
    services.is_empty().then_some(graph).ok_or(ServiceError::DependencyCycle { services })
}

fn is_loaded(service: &Service, status: &ServiceStatus) -> bool {
    match (service.start, service.restart, status.active, status.process) {
        (Start::Boot | Start::Login, Restart::Never, Some(ActiveState::Inactive), ProcessState::Exited { .. }) => true,
        (Start::Boot | Start::Login, _, Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating), _) => false,
        (_, _, _, process) => status.is_active() || process != ProcessState::NotLoaded,
    }
}

pub(crate) fn action(start: Start, loaded: Option<bool>, changed: bool, files: BTreeMap<PathBuf, File>) -> Action {
    match (loaded, changed, start) {
        (Some(true), true, _) => Action::Restart(files),
        (Some(false), _, Start::Boot | Start::Login) => Action::Start(files),
        (Some(false), true, Start::Manual) | (None, true, _) => Action::Install(files),
        (Some(true) | None, false, _) | (Some(false), false, Start::Manual) => Action::Unchanged,
    }
}

fn is_owned(prefix: &str, name: &str) -> bool {
    matches!(name.strip_prefix(prefix).map(str::as_bytes), Some([b'a'..=b'z', rest @ ..]) if rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')))
}
