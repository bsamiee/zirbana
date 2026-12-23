use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::Direction;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;

use crate::errors::{Field, ServiceError};
use crate::manager::{Manager, ServiceManager};
use crate::readiness::Readiness;
use crate::service::{Attempts, File, FileKind, Limits, Restart, Scope, Service, ServiceId, Signal, Start, Stop, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::{launchd, systemd};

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
    pub(crate) before: BTreeMap<ServiceId, ServiceStatus>,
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

struct Wanted<'service> {
    service: &'service Service,
    files: BTreeMap<PathBuf, File>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let Observation { files: held, services: loaded, digests, offline, interrupted, .. } = observation;
        let refused = services.iter().flat_map(|service| self.refused(service, observation));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (wanted, failed): (BTreeMap<_, _>, Vec<_>) = services.iter().map(|service| self.files(service).map(|files| (service.id.name.as_str(), Wanted { service, files }))).partition_result();
        NEVec::try_from_vec(refused.chain(failed).chain(duplicates).collect()).map_or(Ok(()), Err)?;

        let timers = self.timers(prefix, held);
        let mut overrides = wanted.iter().filter_map(|(&name, wanted)| Some((name, self.overrides(wanted, loaded, &timers)?))).collect::<BTreeMap<_, _>>();
        let mut removals = self.removals(prefix, &wanted, observation, |id| overrides.contains_key(id.name.as_str()) || timers.contains_key(id));

        let graph = dependencies(&wanted)?;
        let ranks = toposort(&graph, None).unwrap_or_default().into_iter().fold(BTreeMap::<_, usize>::new(), |mut ranks, name| {
            let rank = graph.neighbors_directed(name, Direction::Incoming).filter_map(|parent| ranks.get(&parent)).map(|rank| rank + 1).max().unwrap_or(0);
            ranks.insert(name, rank);
            ranks
        });
        let grouping = |name: String, changes: Vec<Change>, after| {
            let before = changes.iter().filter_map(|change| loaded.get(&change.service).cloned().map(|status| (change.service.clone(), status))).collect();
            ServiceChange { name, changes, after, before }
        };
        let ranked = wanted.into_iter().map(|(name, Wanted { service, files })| {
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
            let waits = match (self.manager, &service.readiness) {
                (Manager::Systemd, Some(Readiness::Check { runner, .. })) => runner.is_empty(),
                (Manager::Systemd, _) => false,
                (Manager::Launchd, _) => true,
            };
            let readiness = service.readiness.clone().filter(|_| waits).map(Box::new);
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

    fn refused(&self, service: &Service, observation: &Observation) -> impl Iterator<Item = ServiceError> {
        let Service { working_directory, limits: Limits { memory, cpus, open_files }, after, attempts, readiness, stop: Stop { signal, .. }, .. } = service;
        let stated = match self.manager {
            Manager::Launchd => {
                let guarded = working_directory.as_deref().filter(|folder| ["Desktop", "Documents", "Downloads"].iter().any(|name| folder.starts_with(self.home.join(name))));
                vec![
                    guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
                    memory.map(|bytes| (Field::Memory, bytes.to_string())),
                    cpus.map(|count| (Field::Cpus, count.to_string())),
                    (!after.is_empty()).then(|| (Field::After, after.iter().join(", "))),
                    match attempts {
                        Attempts::Unlimited => None,
                        Attempts::Count(count) => Some((Field::Attempts, count.to_string())),
                    },
                    matches!(readiness, Some(Readiness::Notify { .. })).then(|| (Field::Readiness, "notify".to_owned())),
                    signal.filter(|signal| *signal != Signal::Term).map(|signal| (Field::StopSignal, format!("SIG{signal}"))),
                ]
            }
            Manager::Systemd => {
                let limit = observation.open_file_limit.filter(|_| service.id.scope == Scope::User);
                vec![open_files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| (Field::OpenFiles, files.to_string()))]
            }
        };
        stated.into_iter().flatten().map(|(field, found)| self.unsupported(&service.id.name, field, found))
    }

    fn owner(&self, prefix: &str, path: &Path) -> Option<(ServiceId, FileKind)> {
        let name = path.file_stem()?.to_str()?;
        let parent = path.parent()?;
        let scope = Scope::ALL.into_iter().find(|&scope| parent == self.units(scope) || parent == self.folders(scope).state)?;
        is_label(name.strip_prefix(prefix)?).then(|| ServiceId::new(name.to_owned(), scope)).zip(FileKind::of(path))
    }

    fn timers(&self, prefix: &str, held: &BTreeMap<PathBuf, Vec<u8>>) -> BTreeMap<ServiceId, PathBuf> {
        held.iter()
            .filter_map(|(path, bytes)| {
                let (id, kind) = self.owner(prefix, path)?;
                let scheduled = match (self.manager, kind) {
                    (Manager::Systemd, FileKind::Timer) => true,
                    (Manager::Launchd, FileKind::PropertyList) => launchd::property_list::is_scheduled(bytes),
                    _ => false,
                };
                scheduled.then(|| (id, path.clone()))
            })
            .collect()
    }

    fn overrides(&self, Wanted { service, files }: &Wanted<'_>, loaded: &BTreeMap<ServiceId, ServiceStatus>, timers: &BTreeMap<ServiceId, PathBuf>) -> Option<NEVec<PathBuf>> {
        let status = loaded.get(&service.id).filter(|_| self.manager == Manager::Systemd);
        let folder = format!("{}.service.d", service.id.name);
        let native = status.into_iter().flat_map(|status| {
            let drop_ins = status.drop_ins.iter().filter(|path| path.parent().and_then(Path::file_name).is_some_and(|name| name == folder.as_str())).cloned();
            let fragment = status.fragment.iter().filter(|path| !files.contains_key(*path)).cloned();
            drop_ins.chain(fragment).chain(status.masked.then(|| self.unit_path(&service.id, service.start))).collect::<Vec<_>>()
        });
        NEVec::try_from_vec(native.chain(timers.get(&service.id).cloned()).unique().collect())
    }

    fn removals(&self, prefix: &str, wanted: &BTreeMap<&str, Wanted<'_>>, observation: &Observation, kept: impl Fn(&ServiceId) -> bool) -> BTreeMap<String, Vec<Change>> {
        let filed = observation.files.keys().filter_map(|path| {
            let (id, kind) = self.owner(prefix, path)?;
            let carries = match self.manager {
                Manager::Systemd => matches!(kind, FileKind::Service | FileKind::Environment),
                Manager::Launchd => kind == FileKind::PropertyList,
            };
            carries.then(|| (id, Some(path.clone())))
        });
        let listed = observation.services.keys().filter(|id| id.name.strip_prefix(prefix).is_some_and(is_label)).map(|id| (id.clone(), None));
        let present = grouped::<_, _, BTreeSet<PathBuf>>(filed.chain(listed));
        grouped(present.into_iter().filter(|(id, _)| !kept(id)).filter_map(|(id, paths)| {
            let own = wanted.get(id.name.as_str()).filter(|wanted| wanted.service.id.scope == id.scope);
            let stray = paths.into_iter().filter(|path| own.is_none_or(|owned| !owned.files.contains_key(path))).collect::<BTreeSet<_>>();
            (own.is_none() || !stray.is_empty()).then(|| {
                let gone = stray.into_iter().chain((self.manager == Manager::Systemd).then(|| systemd::enabled_link(self, &id))).collect();
                (id.name.clone(), [Change { service: id, action: Action::Remove(gone), upload: None, readiness: None }])
            })
        }))
    }
}

fn dependencies<'service>(wanted: &BTreeMap<&'service str, Wanted<'service>>) -> Result<DiGraphMap<&'service str, ()>, ServiceError> {
    let mut graph = DiGraphMap::new();
    wanted.keys().for_each(|&name| {
        graph.add_node(name);
    });
    wanted.values().for_each(|Wanted { service, .. }| {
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

fn is_label(text: &str) -> bool { text.starts_with(|first: char| first.is_ascii_lowercase()) && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')) }
