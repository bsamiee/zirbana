use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use zirbana_machine::files::Entry;

use crate::errors::ServiceError;
use crate::manager::{ServiceManager, is_mask};
use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::supervision::{Attempts, Field, Limits, Manager, Restart, Scope, Signal, Start, Stop};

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
    fn new(service: &ServiceId, action: Action) -> Self { Self { service: service.clone(), action, upload: None, readiness: None } }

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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let stated = services.iter().map(|Service { id, .. }| (id.name.as_str(), id)).collect::<BTreeMap<_, _>>();
        let (written, failed): (Vec<_>, Vec<_>) = services.iter().map(|service| self.files(service).map(|files| (service, files))).partition_result();
        let unowned = stated.keys().filter(|name| !is_owned(prefix, name)).map(|&name| ServiceError::Unowned { service: name.to_owned(), prefix: prefix.to_owned() });
        let refused = services.iter().flat_map(|service| self.refused(prefix, service, &stated, observation));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = ranks(services);
        NEVec::try_from_vec(unowned.chain(refused).chain(failed).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let owned = observation.files.iter().filter_map(|(path, entry)| Some((self.owner(prefix, path)?, Some((path, entry)))));
        let listed = observation.services.keys().filter(|id| is_owned(prefix, &id.name)).map(|id| (id.clone(), None));
        let held = grouped::<_, _, BTreeMap<&PathBuf, &Entry>>(owned.chain(listed));
        let is_former = |id: &ServiceId| stated.get(id.name.as_str()).is_none_or(|&successor| successor != id && self.overrides(successor, observation).is_none());
        let retired = held.iter().filter(|(id, _)| is_former(id)).map(|(id, former)| {
            let action = self.overrides(id, observation).map_or_else(|| Action::Remove(former.keys().copied().cloned().collect()), Action::Overridden);
            Change::new(id, action)
        });
        let converged = written.into_iter().flat_map(|(service, files)| match self.overrides(&service.id, observation) {
            Some(paths) => vec![Change::new(&service.id, Action::Overridden(paths))],
            None => self.converge(service, files, held.get(&service.id).unwrap_or(&BTreeMap::new()), observation),
        });
        let stages = grouped::<_, _, Vec<_>>(retired.chain(converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        Ok(Plan {
            owners: BTreeSet::from([prefix.to_owned()]),
            after: services.iter().map(|service| (service.id.name.clone(), service.after.clone())).collect(),
            stages: stages.into_values().map(|stage| stage.into_iter().sorted_by(|left, right| left.service.name.cmp(&right.service.name)).collect()).collect(),
            interrupted: observation.files.keys().filter(|path| interruption(prefix, path).is_some()).cloned().collect(),
        })
    }

    fn converge(&self, service: &Service, files: BTreeMap<PathBuf, Entry>, held: &BTreeMap<&PathBuf, &Entry>, Observation { services, digests, offline, .. }: &Observation) -> Vec<Change> {
        let Service { id, start, readiness, .. } = service;
        let timer = self.unit_path(id, Start::Login).with_extension("timer");
        let is_newly_scheduled = files.contains_key(&timer) && !held.contains_key(&timer);
        let stray = held.keys().copied().filter(|path| is_setting(path) && (is_newly_scheduled || !files.contains_key(*path))).cloned().collect::<BTreeSet<_>>();
        let is_superseded = !self.uploaded(id, held.values().copied()).is_subset(&self.uploaded(id, files.values()));
        let upload = self.upload(service).filter(|(copy, source)| is_superseded || digests.get(source).is_none_or(|stated| digests.get(copy) != Some(stated)));

        let status = services.get(id).filter(|_| stray.is_empty());
        let running = (!offline.contains(&id.scope)).then(|| status.is_some_and(|status| is_loaded(service, status)));
        let differing = iter::chain(held.keys().copied(), files.keys()).filter(|path| held.get(*path).copied() != files.get(*path));
        let (settings, others) = differing.partition::<Vec<_>, _>(|path| is_setting(path));
        let modified = upload.is_some() || !settings.is_empty() || status.is_some_and(|status| status.needs_reload);
        let adjusted = !others.is_empty() || status.and_then(|status| status.enabled).is_some_and(|enabled| enabled == (*start == Start::Manual));
        let action = match (running, start) {
            (Some(true), _) if modified => Action::Restart(files),
            (Some(loaded), Start::Boot | Start::Login) if !loaded || adjusted => Action::Start(files),
            _ if modified || adjusted => Action::Install(files),
            _ => Action::Unchanged,
        };
        let awaited = readiness
            .as_ref()
            .filter(|readiness| matches!((&action, readiness), (Action::Start(_) | Action::Restart(_), Readiness::Check { runner, .. }) if self.manager == Manager::Launchd || runner.is_empty()));
        let removed = stray.into_iter().chain(is_superseded.then(|| self.uploads(id))).collect::<BTreeSet<_>>();
        let removal = (!removed.is_empty()).then(|| Change::new(id, Action::Remove(removed)));
        removal.into_iter().chain([Change { upload, readiness: awaited.cloned().map(Box::new), ..Change::new(id, action) }]).collect()
    }

    fn refused(&self, prefix: &str, service: &Service, named: &BTreeMap<&str, &ServiceId>, observation: &Observation) -> Vec<ServiceError> {
        let Service { id, environment, working_directory, user, limits: Limits { memory, cpus, files }, logs, after, schedule, restart, attempts, readiness, stop: Stop { signal, .. }, .. } = service;
        let counted = if let Attempts::Count(count) = attempts { Some(count.to_string()) } else { None };
        let stated = [
            (Field::User, user.clone()),
            (Field::Memory, memory.map(|bytes| bytes.to_string())),
            (Field::Cpus, cpus.map(|count| count.to_string())),
            (Field::OpenFiles, files.map(|files| files.to_string())),
            (Field::Logs, logs.map(|logs| logs.max_size.to_string())),
            (Field::After, (!after.is_empty()).then(|| after.iter().join(", "))),
            (Field::Attempts, counted.clone()),
            (Field::StopSignal, signal.filter(|signal| *signal != Signal::Term).map(|signal| format!("SIG{signal}"))),
        ];
        let dishonored = stated.into_iter().filter_map(|(field, found)| Some((field, found.filter(|_| !self.manager.honors(id.scope, field))?)));
        let limit = observation.open_file_limit.filter(|_| id.scope == Scope::User);
        let absent = after.iter().filter(|before| self.manager.honors(id.scope, Field::After) && is_owned(prefix, before) && !named.contains_key(before.as_str())).join(", ");
        let guarded =
            working_directory.as_deref().filter(|folder| self.manager == Manager::Launchd && ["Desktop", "Documents", "Downloads"].iter().any(|name| folder.starts_with(self.home.join(name))));
        let conflicting = [
            files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| (Field::OpenFiles, files.to_string())),
            (!absent.is_empty()).then_some((Field::After, absent)),
            guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
            (self.manager == Manager::Launchd && matches!(readiness, Some(Readiness::Notify { .. }))).then(|| (Field::Readiness, "notify".to_owned())),
            (schedule.is_some() && readiness.is_some()).then(|| (Field::Readiness, "a schedule".to_owned())),
            (schedule.is_some() && *restart == Restart::Always).then(|| (Field::Restart, "always beside a schedule".to_owned())),
            counted.filter(|_| schedule.is_some() && self.manager.honors(id.scope, Field::Attempts)).map(|count| (Field::Attempts, format!("{count} beside a schedule"))),
        ];
        let variables = environment.iter().filter_map(|(name, value)| match name.as_bytes() {
            [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') =>
                value.contains('\0').then(|| format!("{name}, whose value holds NUL")),
            _ => Some(name.clone()),
        });
        let found = dishonored.chain(conflicting.into_iter().flatten()).chain(variables.map(|found| (Field::Environment, found)));
        found.map(|(field, found)| self.unsupported(&id.name, field, found)).collect()
    }

    fn owner(&self, prefix: &str, path: &Path) -> Option<ServiceId> {
        let name = path.file_stem()?.to_str().filter(|name| is_owned(prefix, name))?;
        Scope::ALL.into_iter().map(|scope| ServiceId::new(name.to_owned(), scope)).find(|id| self.owned_paths(id).iter().any(|owned| owned == path))
    }

    fn uploaded<'entry>(&self, id: &ServiceId, entries: impl Iterator<Item = &'entry Entry>) -> BTreeSet<String> {
        let folder = self.uploads(id);
        entries.filter_map(|entry| self.command(entry)).flatten().filter(|word| Path::new(word).starts_with(&folder)).collect()
    }

    fn overrides(&self, id: &ServiceId, Observation { files, services, .. }: &Observation) -> Option<NEVec<PathBuf>> {
        let (unit, owned, status) = (self.unit_path(id, Start::Login), self.owned_paths(id), services.get(id).cloned().unwrap_or_default());
        let units = [unit.clone(), unit.with_extension("timer")];
        let folders = units.each_ref().map(|path| path.with_added_extension("d"));
        let drop_ins = status.drop_ins.into_iter().filter(|path| folders.iter().any(|folder| folder.file_name() == path.parent().and_then(Path::file_name)));
        let masks = units.into_iter().filter(|path| matches!(files.get(path), Some(Entry::Link(target)) if is_mask(target))).collect_vec();
        let masked = (status.masked && masks.is_empty()).then_some(unit);
        NEVec::try_from_vec(drop_ins.chain(status.fragment.filter(|path| !owned.contains(path))).chain(masks).chain(masked).unique().collect())
    }
}

fn ranks(services: &[Service]) -> (BTreeMap<&str, usize>, Option<ServiceError>) {
    let names = services.iter().map(|service| service.id.name.as_str()).collect::<BTreeSet<_>>();
    let edges = services.iter().flat_map(|service| service.after.iter().map(|before| (service.id.name.as_str(), before.as_str(), ())));
    let graph = edges.filter(|(_, before, ())| names.contains(before)).collect::<DiGraphMap<_, _>>();
    let (ordered, cycles): (Vec<_>, Vec<_>) = tarjan_scc(&graph).into_iter().partition(|component| matches!(component.as_slice(), &[name] if !graph.contains_edge(name, name)));
    let cyclic = cycles.into_iter().flatten().map(str::to_owned).sorted().collect::<Vec<_>>();
    let ranks = ordered.into_iter().flatten().fold(names.iter().map(|&name| (name, 0)).collect(), |mut ranks: BTreeMap<_, _>, name| {
        ranks.insert(name, graph.neighbors(name).filter_map(|before| ranks.get(before)).max().map_or(0, |rank| rank + 1));
        ranks
    });
    (ranks, (!cyclic.is_empty()).then_some(ServiceError::DependencyCycle { services: cyclic }))
}

fn is_loaded(Service { start, schedule, .. }: &Service, status: &ServiceStatus) -> bool {
    match status.active {
        _ if schedule.is_some() => status.is_active(),
        Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating) => status.finished && *start != Start::Manual,
        Some(ActiveState::Active | ActiveState::Activating | ActiveState::Reloading | ActiveState::Other) | None => status.is_active() || status.process != ProcessState::NotLoaded,
    }
}

fn is_setting(path: &Path) -> bool { FileKind::of(path) != Some(FileKind::Logs) && path.parent().and_then(Path::extension).is_none_or(|folder| folder != "wants") }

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
