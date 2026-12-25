use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use zirbana_machine::files::Entry;
use zirbana_terminal::process::ExitStatus;

use crate::errors::{Field, ServiceError};
use crate::launchd;
use crate::manager::{Manager, ServiceManager, is_mask};
use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::supervision::{Attempts, Limits, Restart, Scope, Signal, Start, Stop};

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

impl Action {
    pub(crate) fn of(start: Start, loaded: Option<bool>, modified: bool, adjusted: bool, files: BTreeMap<PathBuf, Entry>) -> Self {
        match (loaded, start) {
            (Some(true), _) if modified => Self::Restart(files),
            (Some(loaded), Start::Boot | Start::Login) if !loaded || adjusted => Self::Start(files),
            _ if modified || adjusted => Self::Install(files),
            _ => Self::Unchanged,
        }
    }

    pub(crate) const fn files(&self) -> Option<&BTreeMap<PathBuf, Entry>> {
        match self {
            Self::Start(files) | Self::Restart(files) | Self::Install(files) => Some(files),
            Self::Unchanged | Self::Remove(_) | Self::Overridden(_) => None,
        }
    }

    pub(crate) fn removed(&self) -> impl Iterator<Item = &PathBuf> { if let Self::Remove(paths) = self { Some(paths) } else { None }.into_iter().flatten() }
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

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub(crate) owners: BTreeSet<String>,
    pub(crate) after: BTreeMap<String, BTreeSet<String>>,
    pub(crate) stages: Vec<Vec<Change>>,
    pub(crate) interrupted: BTreeSet<PathBuf>,
}

impl From<Change> for Plan {
    fn from(change: Change) -> Self { Self { owners: BTreeSet::from([change.service.name.clone()]), stages: vec![vec![change]], ..Self::default() } }
}

impl Plan {
    pub fn stages(&self) -> impl Iterator<Item = impl Iterator<Item = &Change>> { self.stages.iter().map(|stage| stage.iter()) }

    #[must_use]
    pub fn then(mut self, other: Self) -> Self {
        self.owners.extend(other.owners);
        self.after.extend(other.after);
        self.stages.extend(other.stages);
        self.interrupted.extend(other.interrupted);
        self
    }

    #[must_use]
    pub fn of(self, is_selected: impl Fn(&ServiceId) -> bool) -> Self {
        let stages = self.stages.into_iter().map(|stage| stage.into_iter().filter(|change| is_selected(&change.service)).collect());
        Self { stages: stages.collect(), ..self }
    }

    pub fn interrupted(&self) -> impl Iterator<Item = &Path> { self.interrupted.iter().map(PathBuf::as_path) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Difference {
    #[display("program")]
    Program,
    #[display("process")]
    Process,
    #[display("enablement")]
    Enablement,
    #[display("loaded unit")]
    Loaded,
    #[display("{_0}")]
    Setting(String),
    #[display("variable {_0}")]
    Variable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub status: Option<ServiceStatus>,
    pub program: Option<[u8; 32]>,
    pub is_installed: bool,
    pub differences: BTreeSet<Difference>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn compare(&self, service: &Service, observation: &Observation) -> Result<Comparison, ServiceError> {
        let Observation { files: held, services, digests, offline, .. } = observation;
        let (id, wanted, status) = (&service.id, self.files(service)?, services.get(&service.id));
        let settings = |files: &BTreeMap<PathBuf, Entry>| grouped::<_, _, Vec<_>>(self.owned_paths(id).iter().filter_map(|path| Some(settings(path, files.get(path)?))).flatten());
        let (stated, found) = (settings(&wanted), settings(held));
        let program = PathBuf::from(self.execution(service)?.0);
        let is_copied = service.upload.as_ref().is_none_or(|source| digests.get(source).is_some_and(|stated| digests.get(&program) == Some(stated)));
        let is_running = offline.contains(&id.scope) || service.start == Start::Manual || status.is_some_and(|status| is_loaded(service, status));
        let is_enrolled = status.and_then(|status| status.enabled).is_none_or(|enabled| enabled == (service.start != Start::Manual));
        let native = [
            (!is_copied).then_some(Difference::Program),
            (!is_running).then_some(Difference::Process),
            (!is_enrolled).then_some(Difference::Enablement),
            status.is_some_and(|status| status.needs_reload).then_some(Difference::Loaded),
        ];
        let stated = stated.keys().chain(found.keys()).filter(|setting| stated.get(*setting) != found.get(*setting)).cloned();
        Ok(Comparison {
            status: status.cloned(),
            program: digests.get(&program).copied(),
            is_installed: held.contains_key(&self.unit_path(id, service.start)),
            differences: native.into_iter().flatten().chain(stated).collect(),
        })
    }

    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let Observation { files: held, services: loaded, digests, offline, .. } = observation;
        let (written, failed): (Vec<_>, Vec<_>) = services.iter().map(|service| self.files(service).map(|files| (service.id.name.as_str(), (service, files)))).partition_result();
        let unowned = services.iter().filter(|service| !is_owned(prefix, &service.id.name)).map(|service| ServiceError::Unowned { service: service.id.name.clone(), prefix: prefix.to_owned() });
        let refused = services.iter().flat_map(|service| self.refused(service, observation).into_iter().map(|(field, found)| self.unsupported(&service.id.name, field, found)));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        NEVec::try_from_vec(unowned.chain(refused).chain(failed).chain(duplicates).collect()).map_or(Ok(()), Err)?;
        let wanted = written.into_iter().collect::<BTreeMap<_, _>>();
        let ranks = ranks(services)?;

        let overridden = |id: &ServiceId| NEVec::try_from_vec(self.overrides(id, observation).unique().collect());
        let listed = loaded.keys().filter(|id| is_owned(prefix, &id.name)).map(|id| (id.clone(), None));
        let present = grouped::<_, _, BTreeSet<_>>(held.keys().filter_map(|path| Some((self.owner(prefix, path)?, Some(path.clone())))).chain(listed));
        let removals = present.into_iter().filter_map(|(id, paths)| {
            let named = wanted.get(id.name.as_str());
            let own = named.filter(|(service, _)| service.id == id);
            let timer = self.unit_path(&id, Start::Login).with_extension("timer");
            let scheduled = own.is_some_and(|(_, files)| files.contains_key(&timer)) && !paths.contains(&timer);
            let stray = paths.into_iter().filter(|path| own.is_none_or(|(_, files)| self.is_setting(&id, path) && (scheduled || !files.contains_key(path)))).collect::<BTreeSet<_>>();
            let leaves = (own.is_none() || !stray.is_empty()) && named.is_none_or(|(service, _)| overridden(&service.id).is_none());
            leaves.then(|| {
                let action = overridden(&id).map_or(Action::Remove(stray), Action::Overridden);
                (id, action)
            })
        });
        let removals = removals.collect::<BTreeMap<_, _>>();
        let installs = wanted.values().map(|(service, files)| {
            let Service { id, start, .. } = service;
            let cleared = removals.contains_key(id);
            let status = loaded.get(id).filter(|_| !cleared);
            let running = (!offline.contains(&id.scope)).then(|| status.is_some_and(|status| is_loaded(service, status)));
            let upload = self.upload(service);
            let copied = upload.as_ref().is_none_or(|(copy, source)| !cleared && digests.get(source).is_some_and(|stated| digests.get(copy) == Some(stated)));
            let enrolled = status.and_then(|status| status.enabled).is_none_or(|enabled| enabled == (*start != Start::Manual));
            let differs = |restarts: bool| self.owned_paths(id).iter().filter(|path| self.is_setting(id, path) == restarts).any(|path| held.get(path) != files.get(path));
            let modified = !copied || status.is_some_and(|status| status.needs_reload) || differs(true);
            let adjusted = !enrolled || differs(false);
            let action = overridden(id).map_or_else(|| Action::of(*start, running, modified, adjusted, files.clone()), Action::Overridden);
            let upload = upload.filter(|_| action.files().is_some());
            let awaited = service.readiness.as_ref().filter(|readiness| matches!(readiness, Readiness::Check { runner, .. } if self.manager == Manager::Launchd || runner.is_empty()));
            let readiness = awaited.filter(|_| matches!(action, Action::Start(_) | Action::Restart(_))).cloned().map(Box::new);
            Change { service: id.clone(), action, upload, readiness }
        });
        let changes = removals.iter().map(|(id, action)| Change { service: id.clone(), action: action.clone(), upload: None, readiness: None }).chain(installs);
        let stages = grouped::<_, _, Vec<_>>(changes.map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        Ok(Plan {
            owners: BTreeSet::from([prefix.to_owned()]),
            after: services.iter().map(|service| (service.id.name.clone(), service.after.clone())).collect(),
            stages: stages.into_values().map(|stage| stage.into_iter().sorted_by(|left, right| left.service.name.cmp(&right.service.name)).collect()).collect(),
            interrupted: held.keys().filter(|path| interruption(prefix, path).is_some()).cloned().collect(),
        })
    }

    fn refused(&self, service: &Service, observation: &Observation) -> Vec<(Field, String)> {
        let Service { id, working_directory, limits: Limits { memory, cpus, files }, logs, after, schedule, attempts, readiness, stop: Stop { signal, .. }, .. } = service;
        let stated = match self.manager {
            Manager::Systemd => {
                let limit = observation.open_file_limit.filter(|_| id.scope == Scope::User);
                vec![
                    files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| (Field::OpenFiles, files.to_string())),
                    logs.map(|logs| (Field::Logs, logs.max_size.to_string())),
                ]
            }
            Manager::Launchd => {
                let guarded = working_directory.as_deref().filter(|folder| ["Desktop", "Documents", "Downloads"].iter().any(|name| folder.starts_with(self.home.join(name))));
                vec![
                    guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
                    memory.map(|bytes| (Field::Memory, bytes.to_string())),
                    cpus.map(|count| (Field::Cpus, count.to_string())),
                    (!after.is_empty()).then(|| (Field::After, after.iter().join(", "))),
                    if let Attempts::Count(count) = attempts { Some((Field::Attempts, count.to_string())) } else { None },
                    matches!(readiness, Some(Readiness::Notify { .. })).then(|| (Field::Readiness, "notify".to_owned())),
                    signal.filter(|signal| *signal != Signal::Term).map(|signal| (Field::StopSignal, format!("SIG{signal}"))),
                ]
            }
        };
        let unawaited = (schedule.is_some() && readiness.is_some()).then(|| (Field::Readiness, "a schedule".to_owned()));
        stated.into_iter().flatten().chain(unawaited).collect()
    }

    fn is_setting(&self, id: &ServiceId, path: &Path) -> bool {
        let unit = self.unit_path(id, Start::Login);
        [unit.with_extension("timer"), unit, self.unit_path(id, Start::Manual), self.state_path(id, "env")].iter().any(|setting| setting == path)
    }

    fn owner(&self, prefix: &str, path: &Path) -> Option<ServiceId> {
        let name = path.file_stem()?.to_str().filter(|name| is_owned(prefix, name))?;
        Scope::ALL.into_iter().map(|scope| ServiceId::new(name.to_owned(), scope)).find(|id| self.owned_paths(id).iter().any(|owned| owned == path))
    }

    fn overrides(&self, id: &ServiceId, Observation { files, services, .. }: &Observation) -> impl Iterator<Item = PathBuf> {
        let (unit, drop_in, owned) = (self.unit_path(id, Start::Login), format!("{}.service.d", id.name), self.owned_paths(id));
        let status = services.get(id).cloned().unwrap_or_default();
        let masked = status.masked || matches!(files.get(&unit), Some(Entry::Link(target)) if is_mask(target));
        let drop_ins = status.drop_ins.into_iter().filter(move |path| path.parent().and_then(Path::file_name).is_some_and(|name| name == drop_in.as_str()));
        drop_ins.chain(status.fragment.filter(|path| !owned.contains(path))).chain(masked.then_some(unit))
    }
}

fn settings(path: &Path, entry: &Entry) -> Vec<(Difference, [String; 1])> {
    let lines = |bytes: &[u8], named: fn(String) -> Difference| {
        let stated = String::from_utf8_lossy(bytes);
        stated.lines().filter_map(|line| line.split_once('=')).map(|(name, value)| (named(name.to_owned()), [value.to_owned()])).collect()
    };
    match (FileKind::of(path), entry) {
        (_, Entry::Link(target)) => vec![(Difference::Enablement, [target.display().to_string()])],
        (Some(FileKind::Env), Entry::File(bytes)) => lines(bytes, Difference::Variable),
        (Some(FileKind::Logs), Entry::File(bytes)) => vec![(Difference::Setting("logs".to_owned()), [String::from_utf8_lossy(bytes).into_owned()])],
        (Some(FileKind::Plist), Entry::File(bytes)) => launchd::settings(bytes),
        (_, Entry::File(bytes)) => lines(bytes, Difference::Setting),
    }
}

fn ranks(services: &[Service]) -> Result<BTreeMap<&str, usize>, ServiceError> {
    let names = services.iter().map(|service| service.id.name.as_str()).collect::<BTreeSet<_>>();
    let edges = services.iter().flat_map(|service| service.after.iter().map(|before| (service.id.name.as_str(), before.as_str(), ())));
    let graph = edges.filter(|(_, before, ())| names.contains(before)).collect::<DiGraphMap<_, _>>();
    let (ordered, cycles): (Vec<_>, Vec<_>) = tarjan_scc(&graph).into_iter().partition(|component| matches!(component.as_slice(), &[name] if !graph.contains_edge(name, name)));
    let cyclic = cycles.into_iter().flatten().map(str::to_owned).sorted().collect::<Vec<_>>();
    cyclic.is_empty().ok_or(ServiceError::DependencyCycle { services: cyclic })?;
    Ok(ordered.into_iter().flatten().fold(names.iter().map(|&name| (name, 0)).collect(), |mut ranks: BTreeMap<_, _>, name| {
        ranks.insert(name, graph.neighbors(name).filter_map(|before| ranks.get(before)).max().map_or(0, |rank| rank + 1));
        ranks
    }))
}

fn is_loaded(service: &Service, status: &ServiceStatus) -> bool {
    match (service.start, service.restart, status.active, status.process) {
        _ if service.schedule.is_some() => status.is_active(),
        (Start::Boot | Start::Login, Restart::Never, Some(ActiveState::Inactive), ProcessState::Ended(ExitStatus::Exited(_))) => true,
        (Start::Boot | Start::Login, _, Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating), _) => false,
        (_, _, _, process) => status.is_active() || process != ProcessState::NotLoaded,
    }
}

pub(crate) fn interruption<'path>(prefix: &str, path: &'path Path) -> Option<&'path str> {
    path.file_stem()?.to_str().filter(|name| FileKind::of(path) == Some(FileKind::Journal) && is_owned(prefix, name))
}

fn is_owned(prefix: &str, name: &str) -> bool {
    match (prefix.ends_with('.'), name.strip_prefix(prefix).map(str::as_bytes)) {
        (false, Some([])) => true,
        (true, Some([b'a'..=b'z', rest @ ..])) => rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')),
        _ => false,
    }
}
