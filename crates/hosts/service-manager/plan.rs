use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::Direction;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use zirbana_machine::files::Entry;
use zirbana_terminal::process::ExitStatus;

use crate::errors::ServiceError;
use crate::manager::{ServiceManager, is_mask};
use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::supervision::{Restart, Scope, Start};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start(BTreeMap<PathBuf, Entry>),
    Restart(BTreeMap<PathBuf, Entry>),
    Install(BTreeMap<PathBuf, Entry>),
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
    pub(crate) const fn is_effective(&self) -> bool { !matches!(self.action, Action::Unchanged | Action::Overridden(_)) }
}

#[derive(Debug, Default)]
pub struct Plan {
    pub(crate) owners: BTreeSet<String>,
    pub(crate) stages: Vec<Vec<ServiceChange>>,
    pub(crate) interrupted: BTreeSet<PathBuf>,
}

#[derive(Debug)]
pub(crate) struct ServiceChange {
    pub(crate) name: String,
    pub(crate) changes: Vec<Change>,
    pub(crate) after: BTreeSet<String>,
}

impl From<&Change> for Plan {
    fn from(change: &Change) -> Self {
        let name = change.service.name.clone();
        let changed = ServiceChange { name: name.clone(), changes: vec![change.clone()], after: BTreeSet::new() };
        Self { owners: BTreeSet::from([name]), stages: vec![vec![changed]], interrupted: BTreeSet::new() }
    }
}

impl Plan {
    pub fn stages(&self) -> impl Iterator<Item = impl Iterator<Item = &Change>> { self.stages.iter().map(|stage| stage.iter().flat_map(|service| &service.changes)) }

    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.owners.extend(other.owners);
        self.stages.extend(other.stages);
        self.interrupted.extend(other.interrupted);
        self
    }

    pub fn interrupted(&self) -> impl Iterator<Item = &Path> { self.interrupted.iter().map(PathBuf::as_path) }
}

struct UnitSpec<'service> {
    service: &'service Service,
    files: BTreeMap<PathBuf, Entry>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let Observation { files: held, services: loaded, digests, offline, .. } = observation;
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
            let differs = |restarts: bool| {
                let owned = self.owned_paths(&service.id, false);
                owned.iter().filter(|path| self.is_setting(&service.id, path) == restarts).any(|path| held.get(path) != files.get(path))
            };
            let enrolled = status.and_then(|status| status.enabled).is_none_or(|enabled| enabled == (service.start != Start::Manual));
            let (modified, adjusted) = (outdated || differs(true), !enrolled || differs(false));
            let action = match (overrides.remove(name), running, service.start) {
                (Some(paths), ..) => Action::Overridden(paths),
                (None, Some(true), Start::Boot | Start::Login) if adjusted && !modified => Action::Start(files),
                (None, Some(true), Start::Manual) if adjusted && !modified => Action::Install(files),
                (None, _, start) => action(start, running, modified || adjusted, files),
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
        let interrupted = held.keys().filter(|path| FileKind::of(path) == Some(FileKind::Journal)).cloned().collect();
        Ok(Plan { owners: BTreeSet::from([prefix.to_owned()]), stages: core::iter::once(retired).chain(stages).filter(|stage| !stage.is_empty()).collect(), interrupted })
    }

    fn is_setting(&self, id: &ServiceId, path: &Path) -> bool {
        matches!(FileKind::of(path), Some(FileKind::Service | FileKind::PropertyList | FileKind::Environment)) && self.manager.native().enablement(self, id, false).as_deref() != Some(path)
    }

    fn owner(&self, prefix: &str, path: &Path) -> Option<(ServiceId, FileKind)> {
        let name = path.file_stem()?.to_str().filter(|name| is_owned(prefix, name))?;
        let mut owners = Scope::ALL.into_iter().map(|scope| ServiceId::new(name.to_owned(), scope));
        let id = owners.find(|id| [false, true].into_iter().any(|timer| self.owned_paths(id, timer).iter().any(|owned| owned == path)))?;
        Some((id, FileKind::of(path)?))
    }

    fn timers(&self, prefix: &str, held: &BTreeMap<PathBuf, Entry>) -> BTreeMap<ServiceId, PathBuf> {
        held.iter()
            .filter_map(|(path, entry)| {
                let (id, kind) = self.owner(prefix, path)?;
                self.manager.native().is_schedule(kind, entry).then(|| (id, path.clone()))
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
            let stray = paths.into_iter().filter(|path| own.is_none_or(|owned| self.is_setting(&id, path) && !owned.files.contains_key(path))).collect::<BTreeSet<_>>();
            (own.is_none() || !stray.is_empty()).then(|| {
                let unit = self.unit_path(&id, Start::Login);
                let manual = self.unit_path(&id, Start::Manual);
                let overrides = native_overrides(&id, observation, &unit, |path| path == &unit || path == &manual);
                let action = NEVec::try_from_vec(overrides).map_or_else(|| Action::Remove(stray.into_iter().chain(self.manager.native().enablement(self, &id, false)).collect()), Action::Overridden);
                (id.name.clone(), [Change { service: id, action, upload: None, readiness: None }])
            })
        }))
    }
}

fn native_overrides(id: &ServiceId, observation: &Observation, unit: &Path, owns: impl Fn(&PathBuf) -> bool) -> Vec<PathBuf> {
    let status = observation.services.get(id);
    let masked = status.is_some_and(|status| status.masked) || (FileKind::of(unit) == Some(FileKind::Service) && matches!(observation.files.get(unit), Some(Entry::Link(target)) if is_mask(target)));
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
        (Start::Boot | Start::Login, Restart::Never, Some(ActiveState::Inactive), ProcessState::Ended(ExitStatus::Exited(_))) => true,
        (Start::Boot | Start::Login, _, Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating), _) => false,
        (_, _, _, process) => status.is_active() || process != ProcessState::NotLoaded,
    }
}

pub(crate) fn action(start: Start, loaded: Option<bool>, changed: bool, files: BTreeMap<PathBuf, Entry>) -> Action {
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
