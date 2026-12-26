use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use zirbana_machine::files::{Entry, assignments};

use crate::service::{FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::supervision::{Attempts, Field, Limits, Manager, Restart, Scope, Signal, Start, Stop};
use crate::{errors::ServiceError, launchd, manager::ServiceManager};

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
    pub removed: BTreeSet<PathBuf> = BTreeSet::new(),
    pub upload: Option<(PathBuf, PathBuf)> = None,
    pub readiness: Option<Box<Readiness>> = None,
    pub stop: bool = false,
}

impl Change {
    pub(crate) const fn is_effective(&self) -> bool { !matches!(self.action, Action::Unchanged | Action::Overridden(_)) }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub(crate) owner: String,
    pub(crate) after: BTreeMap<String, BTreeSet<String>>,
    pub(crate) stages: Vec<Vec<Change>>,
    pub(crate) interrupted: BTreeSet<ServiceId>,
}

impl From<Change> for Plan {
    fn from(change: Change) -> Self { Self { owner: change.service.name.clone(), stages: vec![vec![change]], ..Self::default() } }
}

impl Plan {
    pub fn stages(&self) -> impl Iterator<Item = impl Iterator<Item = &Change>> { self.stages.iter().map(|stage| stage.iter()) }

    #[must_use]
    pub fn of(self, is_selected: impl Fn(&ServiceId) -> bool) -> Self {
        let stages = self.stages.into_iter().map(|stage| stage.into_iter().filter(|change| is_selected(&change.service)).collect());
        Self { stages: stages.collect(), ..self }
    }

    pub fn interrupted(&self) -> impl Iterator<Item = &ServiceId> { self.interrupted.iter() }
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
    #[display("interrupted change")]
    Interrupted,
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
    pub settings: BTreeMap<String, [Option<Vec<String>>; 2]>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    fn read_settings(&self, id: &ServiceId, files: &BTreeMap<PathBuf, Entry>) -> Result<BTreeMap<Difference, Vec<String>>, ServiceError> {
        self.owned_paths(id).keys().filter_map(|path| Some(settings(path, files.get(path)?))).process_results(|rows| grouped(rows.flatten()))
    }

    pub fn settings(&self, service: &Service) -> Result<BTreeMap<String, Vec<String>>, ServiceError> {
        let entries = self.read_settings(&service.id, &self.files(service)?)?;
        Ok(entries
            .into_iter()
            .filter_map(|(difference, entries)| match difference {
                Difference::Setting(name) => Some((name, entries)),
                _ => None,
            })
            .collect())
    }

    pub fn compare(&self, service: &Service, observation: &Observation) -> Result<Comparison, ServiceError> {
        let Observation { files: held, services, digests, offline, .. } = observation;
        let (id, wanted, status) = (&service.id, self.files(service)?, services.get(&service.id));
        let (stated, found) = (self.read_settings(id, &wanted)?, self.read_settings(id, held)?);
        let program = PathBuf::from(self.program_path(service)?);
        let is_copied = service.upload.as_ref().is_none_or(|source| digests.get(source).is_some_and(|sent| digests.get(&program) == Some(sent)));
        let is_running = offline.contains(&id.scope)
            || match (service.stopped, service.start) {
                (true, _) => !status.is_some_and(ServiceStatus::needs_stop),
                (false, Start::Manual) => true,
                (false, Start::Boot | Start::Login) => status.is_some_and(|status| is_loaded(service, status)),
            };
        let is_enrolled = status.and_then(|status| status.enabled).is_none_or(|enabled| enabled == (service.start != Start::Manual));
        let native = [
            (!is_copied).then_some(Difference::Program),
            (!is_running).then_some(Difference::Process),
            (!is_enrolled).then_some(Difference::Enablement),
            status.is_some_and(|status| status.needs_reload).then_some(Difference::Loaded),
            held.contains_key(&self.state_path(id, "journal")).then_some(Difference::Interrupted),
        ];
        let keys = stated.keys().merge(found.keys()).dedup();
        let differed = keys.clone().filter(|setting| stated.get(*setting) != found.get(*setting));
        let settings = keys
            .filter_map(|setting| match setting {
                Difference::Setting(name) => Some((name.clone(), [stated.get(setting).cloned(), found.get(setting).cloned()])),
                _ => None,
            })
            .collect();
        Ok(Comparison {
            status: status.cloned(),
            program: digests.get(&program).copied(),
            is_installed: held.contains_key(&self.unit_path(id, service.start)),
            differences: native.into_iter().flatten().chain(differed.cloned()).collect(),
            settings,
        })
    }

    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let stated = services.iter().map(|Service { id, .. }| (id.name.as_str(), id)).collect::<BTreeMap<_, _>>();
        let (written, failed): (Vec<_>, Vec<_>) = services.iter().map(|service| self.files(service).map(|files| (service, files))).partition_result();
        let unowned = stated.keys().filter(|name| !is_owned(prefix, name)).map(|&name| ServiceError::Unowned { service: name.to_owned(), prefix: prefix.to_owned() });
        let refused = services.iter().flat_map(|service| self.unsupported_settings(prefix, service, &stated, observation));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = dependency_ranks(services);
        NEVec::try_from_vec(unowned.chain(refused).chain(failed).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let owned = observation.files.iter().filter_map(|(path, entry)| Some((self.owned_file(prefix, path).filter(|(_, kind)| *kind != FileKind::Journal)?.0, Some((path, entry)))));
        let listed = observation.services.keys().filter(|id| is_owned(prefix, &id.name)).map(|id| (id.clone(), None));
        let held = grouped::<_, _, BTreeMap<&PathBuf, &Entry>>(owned.chain(listed));
        let overrides = |id: &ServiceId| self.overrides(id, observation.services.get(id), &observation.files);
        let is_former = |id: &ServiceId| stated.get(id.name.as_str()).is_none_or(|&successor| successor != id && overrides(successor).is_none());
        let retired = held.iter().filter(|(id, _)| is_former(id)).map(|(id, former)| {
            let action = overrides(id).map_or_else(|| Action::Remove(former.keys().copied().cloned().collect()), Action::Overridden);
            Change { service: id.clone(), action, .. }
        });
        let converged = written.into_iter().map(|(service, files)| match overrides(&service.id) {
            Some(paths) => Change { service: service.id.clone(), action: Action::Overridden(paths), .. },
            None => self.converge(service, files, held.get(&service.id).unwrap_or(&BTreeMap::new()), observation),
        });
        let stages = grouped::<_, _, Vec<_>>(retired.chain(converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        Ok(Plan {
            owner: prefix.to_owned(),
            after: services.iter().map(|service| (service.id.name.clone(), service.after.clone())).collect(),
            stages: stages.into_values().map(|stage| stage.into_iter().sorted_by(|left, right| left.service.name.cmp(&right.service.name)).collect()).collect(),
            interrupted: observation.files.keys().filter_map(|path| self.owned_file(prefix, path)).filter(|(_, kind)| *kind == FileKind::Journal).map(|(id, _)| id).collect(),
        })
    }

    fn converge(&self, service: &Service, files: BTreeMap<PathBuf, Entry>, held: &BTreeMap<&PathBuf, &Entry>, Observation { services, digests, offline, .. }: &Observation) -> Change {
        let Service { id, start, readiness, .. } = service;
        let kinds = self.owned_paths(id);
        let is_setting = |path: &Path| matches!(kinds.get(path), Some(FileKind::Plist | FileKind::Service | FileKind::Timer | FileKind::Env));
        let timer = self.unit_path(id, Start::Login).with_extension("timer");
        let is_newly_scheduled = files.contains_key(&timer) && !held.contains_key(&timer);
        let stray = held.keys().copied().filter(|path| is_setting(path) && (is_newly_scheduled || !files.contains_key(*path))).cloned().collect::<BTreeSet<_>>();
        let is_superseded = !self.uploaded(id, held.values().copied()).is_subset(&self.uploaded(id, files.values()));
        let upload = self
            .upload_paths(service)
            .filter(|(copy, source)| is_superseded || digests.get(*source).is_none_or(|stated| digests.get(copy) != Some(stated)))
            .map(|(copy, source)| (copy, source.clone()));

        let status = services.get(id);
        let running = (!offline.contains(&id.scope)).then(|| status.is_some_and(|status| is_loaded(service, status)));
        let differs = |settings| iter::chain(held.keys().copied(), files.keys()).any(|path| is_setting(path) == settings && held.get(path).copied() != files.get(path));
        let modified = upload.is_some() || status.is_some_and(|status| status.needs_reload) || differs(true);
        let adjusted = status.and_then(|status| status.enabled).is_some_and(|enabled| enabled == (*start == Start::Manual)) || differs(false);
        let stop = service.stopped && status.is_some_and(ServiceStatus::needs_stop);
        let action = match (running, start) {
            _ if stop => Action::Install(files),
            (Some(true), _) if !service.stopped && modified => Action::Restart(files),
            (Some(loaded), Start::Boot | Start::Login) if !service.stopped && (!loaded || adjusted) => Action::Start(files),
            _ if modified || adjusted => Action::Install(files),
            _ => Action::Unchanged,
        };
        let awaited = readiness
            .as_ref()
            .filter(|readiness| matches!((&action, readiness), (Action::Start(_) | Action::Restart(_), Readiness::Check { runner, .. }) if self.manager == Manager::Launchd || runner.is_empty()));
        Change { service: id.clone(), action, removed: stray.into_iter().chain(is_superseded.then(|| self.program_directory(id))).collect(), upload, readiness: awaited.cloned().map(Box::new), stop }
    }

    fn unsupported_settings(&self, prefix: &str, service: &Service, named: &BTreeMap<&str, &ServiceId>, observation: &Observation) -> Vec<ServiceError> {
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
            (Field::Notify, matches!(readiness, Some(Readiness::Notify { .. })).then(|| "notify".to_owned())),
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

    pub(crate) fn owned_file(&self, prefix: &str, path: &Path) -> Option<(ServiceId, FileKind)> {
        Scope::ALL.into_iter().find_map(|scope| self.identify(scope, path)).filter(|(id, _)| is_owned(prefix, &id.name))
    }

    fn uploaded<'entry>(&self, id: &ServiceId, entries: impl Iterator<Item = &'entry Entry>) -> BTreeSet<String> {
        let folder = self.program_directory(id);
        entries.filter_map(|entry| self.command_words(entry)).flatten().filter(|word| Path::new(word).starts_with(&folder)).collect()
    }

    pub(crate) fn overrides(&self, id: &ServiceId, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Entry>) -> Option<NEVec<PathBuf>> {
        let owned = self.owned_paths(id);
        let units = owned.iter().filter(|(_, kind)| matches!(kind, FileKind::Plist | FileKind::Service | FileKind::Timer)).map(|(path, _)| path).collect_vec();
        let folders = units.iter().map(|path| path.with_added_extension("d")).collect_vec();
        let is_drop_in = |path: &Path| folders.iter().any(|folder| folder.file_name() == path.parent().and_then(Path::file_name));
        let drop_ins = status.into_iter().flat_map(|status| &status.drop_ins).filter(|path| is_drop_in(path));
        let foreign = status.and_then(|status| status.fragment.as_ref()).filter(|path| !owned.contains_key(*path));
        let masks = units.iter().copied().filter(|path| matches!(files.get(*path), Some(Entry::Link(target)) if target == Path::new("/dev/null"))).collect_vec();
        let masked = units.first().copied().filter(|_| masks.is_empty() && status.is_some_and(|status| status.masked));
        NEVec::try_from_vec(drop_ins.chain(foreign).chain(masks).chain(masked).unique().cloned().collect())
    }
}

fn settings(path: &Path, entry: &Entry) -> Result<Vec<(Difference, [String; 1])>, ServiceError> {
    Ok(match (FileKind::of(path), entry) {
        (_, Entry::Link(target)) => vec![(Difference::Enablement, [target.display().to_string()])],
        (Some(FileKind::Env), Entry::File(bytes)) => assignments(bytes)?.into_iter().map(|(name, value)| (Difference::Variable(name), [value])).collect(),
        (Some(FileKind::Logs), Entry::File(bytes)) => vec![(Difference::Setting("logs".to_owned()), [String::from_utf8_lossy(bytes).into_owned()])],
        (Some(FileKind::Plist), Entry::File(bytes)) => launchd::decode_settings(bytes),
        (_, Entry::File(bytes)) =>
            String::from_utf8_lossy(bytes).lines().filter_map(|line| line.split_once('=')).map(|(name, value)| (Difference::Setting(name.to_owned()), [value.to_owned()])).collect(),
    })
}

fn dependency_ranks(services: &[Service]) -> (BTreeMap<&str, usize>, Option<ServiceError>) {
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

fn is_owned(prefix: &str, name: &str) -> bool {
    match (prefix.ends_with('.'), name.strip_prefix(prefix).map(str::as_bytes)) {
        (false, Some([])) => name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@' | b':'))),
        (true, Some([b'a'..=b'z', rest @ ..])) => rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')),
        _ => false,
    }
}
