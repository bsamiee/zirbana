use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use itertools::{Either, EitherOrBoth, Itertools};
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Entry, assignments};

use crate::files::{Claims, FileChange, decode};
use crate::service::{Activation, FileKind, Readiness, Service, ServiceId, grouped};
use crate::status::{ActiveState, Observation, ProcessState, ServiceStatus};
use crate::supervision::{Attempts, Field, Limits, Manager, OnChange, Restart, Scope, ServiceReload};
use crate::{errors::ServiceError, launchd, manager::ServiceManager, systemd};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Unchanged,
    Install,
    Stop,
    Start,
    Restart,
    Reload,
    Remove,
    Overridden(NEVec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub service: ServiceId,
    pub action: Action,
    pub comparison: Option<Comparison> = None,
    pub units: BTreeMap<PathBuf, Entry> = BTreeMap::new(),
    pub removed: BTreeSet<PathBuf> = BTreeSet::new(),
    pub upload: Option<(PathBuf, PathBuf)> = None,
    pub files: BTreeMap<PathBuf, FileChange> = BTreeMap::new(),
    pub reload: Option<ServiceReload> = None,
    pub readiness: Option<Box<Readiness>> = None,
}

impl Change {
    pub(crate) const fn is_effective(&self) -> bool { !matches!(self.action, Action::Unchanged | Action::Overridden(_)) }

    pub(crate) const fn is_stopped_first(&self, manager: Manager) -> bool {
        match (&self.action, manager) {
            (Action::Stop | Action::Remove, _) | (Action::Restart, Manager::Launchd) => true,
            (Action::Unchanged | Action::Install | Action::Start | Action::Reload | Action::Overridden(_), _) | (Action::Restart, Manager::Systemd) => !self.removed.is_empty(),
        }
    }

    pub(crate) fn is_retired(&self) -> bool { self.action == Action::Remove || self.removed.iter().any(|path| FileKind::of(path) == Some(FileKind::Timer)) }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub(crate) owner: String,
    pub(crate) selected: Option<BTreeSet<String>>,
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
        let services = self.stages().flatten().map(|change| &change.service).chain(self.interrupted());
        let names = services.filter(|id| is_selected(id)).map(|id| id.name.clone()).collect::<BTreeSet<_>>();
        let stages = self.stages.into_iter().map(|stage| stage.into_iter().filter(|change| names.contains(&change.service.name)).collect::<Vec<_>>()).filter(|stage| !stage.is_empty()).collect();
        let interrupted = self.interrupted.into_iter().filter(|id| names.contains(&id.name)).collect();
        Self { selected: Some(names), stages, interrupted, ..self }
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
    #[display("logs")]
    Logs,
    #[display("ExecReload")]
    Reload,
    #[display("TimeoutStartSec")]
    StartLimit,
    #[display("interrupted change")]
    Interrupted,
    #[display("{_0}")]
    Setting(String),
    #[display("variable {_0}")]
    Variable(String),
    #[display("file {}", _0.display())]
    File(PathBuf),
    #[display("unreadable {}", _0.display())]
    Unreadable(PathBuf),
}

impl Difference {
    const fn is_read_at_start(&self) -> bool {
        match self {
            Self::Program | Self::Loaded | Self::Setting(_) | Self::Variable(_) | Self::Unreadable(_) => true,
            Self::Process | Self::Enablement | Self::Logs | Self::Reload | Self::StartLimit | Self::Interrupted | Self::File(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub fields: BTreeMap<String, Vec<String>>,
    pub variables: BTreeMap<String, [u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub status: Option<ServiceStatus>,
    pub enabled: Option<bool>,
    pub program: Option<[u8; 32]>,
    pub is_installed: bool,
    pub differences: BTreeSet<Difference>,
    pub settings: BTreeMap<String, [Option<Vec<String>>; 2]>,
    pub variables: BTreeMap<String, [Option<[u8; 32]>; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Activity {
    Unread,
    Idle,
    Loaded,
    Running,
}

impl Activity {
    fn new(service: &Service, observation: &Observation) -> Self {
        let status = observation.services.get(&service.id);
        match status {
            _ if observation.offline.contains(&service.id.scope) => Self::Unread,
            Some(status) if is_loaded(service, status) && service.schedule.is_none() && matches!(status.process, ProcessState::Running { .. }) => Self::Running,
            Some(status) if is_loaded(service, status) => Self::Loaded,
            Some(_) | None => Self::Idle,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    // --- [COMPARISON]

    pub fn settings(&self, service: &Service) -> Result<Settings, ServiceError> {
        let (fields, variables) = readings(&self.owned_paths(&service.id), &self.files(service)?)?.into_iter().partition_map(|(name, values)| match name {
            Difference::Variable(variable) => Either::Right((variable, digest(values))),
            field => Either::Left((field.to_string(), values)),
        });
        Ok(Settings { fields, variables })
    }

    pub fn compare(&self, service: &Service, observation: &Observation) -> Result<Comparison, ServiceError> {
        self.compare_with(service, &self.files(service)?, &self.claims_of(observation).changes(&service.id, self.program_files(service)?), observation)
    }

    fn claims_of<'observed>(&self, Observation { files, records, program_files, .. }: &'observed Observation) -> Claims<'observed> { self.claims(iter::chain(records, files), program_files) }

    fn compare_with(&self, service: &Service, declared: &BTreeMap<PathBuf, Entry>, files: &BTreeMap<PathBuf, FileChange>, observation: &Observation) -> Result<Comparison, ServiceError> {
        let Observation { files: observed, services, digests, .. } = observation;
        let (id, status, owned) = (&service.id, services.get(&service.id), self.owned_paths(&service.id));
        let program = PathBuf::from(self.program_path(service)?);
        let is_copied = service.upload.as_ref().is_none_or(|source| digests.get(source).is_some_and(|sent| digests.get(&program) == Some(sent)));
        let is_active = match (Activity::new(service, observation), service.start) {
            (_, Activation::Stopped) => !status.is_some_and(ServiceStatus::needs_stop),
            (Activity::Unread, _) | (_, Activation::OnRequest) | (Activity::Loaded | Activity::Running, Activation::Automatic) => true,
            (Activity::Idle, Activation::Automatic) => false,
        };
        let reported = status.and_then(|status| status.enabled);
        let unit = self.unit_path(id, service.start);
        let mut links = owned.iter().filter(|(_, kind)| **kind == FileKind::Link).filter_map(|(path, _)| Some((path, observed.get(path)?)));
        let enabled = match (self.manager, service.start) {
            (Manager::Launchd, _) => reported,
            (Manager::Systemd, Activation::OnRequest | Activation::Stopped) => Some(reported == Some(true) || links.next().is_some()),
            (Manager::Systemd, Activation::Automatic) => {
                let timer = owned.iter().find_map(|(path, kind)| (*kind == FileKind::Timer && observed.contains_key(path)).then_some(path));
                let activated = timer.unwrap_or(&unit);
                let linked = matches!(links.exactly_one(), Ok((path, Entry::Link(target))) if target == activated && path.file_name() == activated.file_name());
                Some(reported != Some(false) && linked)
            }
        };
        let native = [
            (!is_copied).then_some(Difference::Program),
            (!is_active).then_some(Difference::Process),
            enabled.is_some_and(|enabled| enabled != (service.start == Activation::Automatic)).then_some(Difference::Enablement),
            status.is_some_and(|status| status.needs_reload).then_some(Difference::Loaded),
            observed.contains_key(&self.state_path(id, "journal")).then_some(Difference::Interrupted),
        ];
        let is_unreadable = |path: &PathBuf, kind: FileKind| matches!(observed.get(path), Some(Entry::File(bytes)) if settings(kind, bytes).is_err());
        let (unreadable, readable) = owned.iter().map(|(path, kind)| (path.clone(), *kind)).partition::<BTreeMap<_, _>, _>(|(path, kind)| is_unreadable(path, *kind));
        let pairs = paired(readings(&readable, declared)?, readings(&readable, observed)?);
        let differing = pairs.iter().filter(|(_, [stated, live])| stated != live).map(|(name, _)| name.clone());
        let changed = files.iter().filter(|(_, change)| change.needs.is_some()).map(|(path, _)| Difference::File(path.clone()));
        let differences = native.into_iter().flatten().chain(differing).chain(changed).chain(unreadable.into_keys().map(Difference::Unreadable)).collect();
        let (fields, variables) = pairs.into_iter().partition_map(|(name, pair)| match name {
            Difference::Variable(variable) => Either::Right((variable, pair.map(|values| values.map(digest)))),
            field => Either::Left((field.to_string(), pair)),
        });
        Ok(Comparison { status: status.cloned(), enabled, program: digests.get(&program).copied(), is_installed: observed.contains_key(&unit), differences, settings: fields, variables })
    }

    // --- [CHANGES]

    pub fn plan(&self, prefix: &str, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let stated = services.iter().map(|Service { id, .. }| (id.name.as_str(), id)).collect::<BTreeMap<_, _>>();
        let claims = self.claims_of(observation);
        let written = services.iter().map(|service| {
            let (files, program_files) = (self.render(service)?, claims.changes(&service.id, self.program_files(service)?));
            let comparison = self.compare_with(service, &files, &program_files, observation)?;
            Ok::<_, ServiceError>((service, files, program_files, comparison))
        });
        let (written, failed): (Vec<_>, Vec<_>) = written.partition_result();
        let declared = written.iter().flat_map(|(service, _, program_files, _)| program_files.iter().filter_map(move |(path, change)| Some((&service.id, path, change.file.as_ref()?))));
        let misplaced = claims.refusals(|id| is_owned(prefix, &id.name), declared);
        let unowned = stated.keys().filter(|name| !is_owned(prefix, name)).map(|&name| ServiceError::Unowned { service: name.to_owned(), prefix: prefix.to_owned() });
        let refused = services.iter().flat_map(|service| self.unsupported_settings(prefix, service, &stated, observation));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = dependency_ranks(services);
        NEVec::try_from_vec(unowned.chain(refused).chain(failed).chain(misplaced).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let owned = observation.files.iter().filter_map(|(path, entry)| Some((self.owned_file(prefix, path).filter(|(_, kind)| *kind != FileKind::Journal)?.0, Some((path, entry)))));
        let listed = observation.services.keys().filter(|id| is_owned(prefix, &id.name)).map(|id| (id.clone(), None));
        let held = grouped::<_, _, BTreeMap<&PathBuf, &Entry>>(owned.chain(listed));
        let overrides = |id: &ServiceId| Self::overrides(&self.owned_paths(id), observation.services.get(id), &observation.files);
        let is_former = |id: &ServiceId| stated.get(id.name.as_str()).is_none_or(|&successor| successor != id && overrides(successor).is_none());
        let retired = held.iter().filter(|(id, _)| is_former(id)).map(|(id, former)| {
            let removed = former.keys().copied().cloned().collect();
            Change { service: id.clone(), action: overrides(id).map_or(Action::Remove, Action::Overridden), removed, files: claims.changes(id, BTreeMap::new()), .. }
        });
        let converged = written.into_iter().map(|(service, files, program_files, comparison)| match overrides(&service.id) {
            Some(paths) => Change { service: service.id.clone(), action: Action::Overridden(paths), .. },
            None => self.converge(service, files, program_files, comparison, held.get(&service.id).unwrap_or(&BTreeMap::new()), observation),
        });
        let stages = grouped::<_, _, Vec<_>>(retired.chain(converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        Ok(Plan {
            owner: prefix.to_owned(),
            selected: None,
            after: services.iter().map(|service| (service.id.name.clone(), service.after.clone())).collect(),
            stages: stages.into_values().map(|stage| stage.into_iter().sorted_by(|left, right| left.service.name.cmp(&right.service.name)).collect()).collect(),
            interrupted: observation.files.keys().filter_map(|path| self.owned_file(prefix, path)).filter(|(_, kind)| *kind == FileKind::Journal).map(|(id, _)| id).collect(),
        })
    }

    fn converge(
        &self,
        service: &Service,
        files: BTreeMap<PathBuf, Entry>,
        program_files: BTreeMap<PathBuf, FileChange>,
        comparison: Comparison,
        held: &BTreeMap<&PathBuf, &Entry>,
        observation: &Observation,
    ) -> Change {
        let Service { id, start, readiness, schedule, .. } = service;
        let Comparison { status, is_installed, differences, .. } = &comparison;
        let kinds = self.owned_paths(id);
        let is_setting = |path: &Path| matches!(kinds.get(path), Some(FileKind::Plist | FileKind::Service | FileKind::Timer | FileKind::Env));
        let is_newly_scheduled = kinds.iter().any(|(path, kind)| *kind == FileKind::Timer && files.contains_key(path) && !held.contains_key(path));
        let stray = held.keys().copied().filter(|path| is_setting(path) && (is_newly_scheduled || !files.contains_key(*path))).cloned();
        let is_superseded = !self.uploaded(id, held.values().copied()).is_subset(&self.uploaded(id, files.values()));
        let removed = stray.chain(is_superseded.then(|| self.program_directory(id))).collect();
        let upload = self.upload_paths(service).filter(|_| is_superseded || differences.contains(&Difference::Program)).map(|(copy, source)| (copy, source.clone()));

        let needs = program_files.values().filter_map(|change| change.needs).collect::<Vec<_>>();
        let is_restarted = !is_installed || upload.is_some() || differences.iter().any(Difference::is_read_at_start) || schedule.is_none() && needs.contains(&OnChange::Restart);
        let is_adjusted =
            is_restarted || !needs.is_empty() || [Difference::Enablement, Difference::Logs, Difference::Reload, Difference::StartLimit].iter().any(|difference| differences.contains(difference));
        let action = match (Activity::new(service, observation), start) {
            (_, Activation::Stopped) if status.as_ref().is_some_and(ServiceStatus::needs_stop) => Action::Stop,
            (Activity::Loaded | Activity::Running, Activation::Automatic | Activation::OnRequest) if is_restarted => Action::Restart,
            (Activity::Running, Activation::Automatic | Activation::OnRequest) if !needs.is_empty() => Action::Reload,
            (Activity::Idle, Activation::Automatic) => Action::Start,
            (Activity::Loaded | Activity::Running, Activation::Automatic) if is_adjusted => Action::Start,
            _ if is_adjusted => Action::Install,
            _ => Action::Unchanged,
        };
        let awaited = readiness.as_ref().filter(|readiness| match (&action, readiness) {
            (Action::Reload, _) => true,
            (Action::Start | Action::Restart, Readiness::Check { runner, .. }) => self.manager == Manager::Launchd || runner.is_empty(),
            (Action::Start | Action::Restart, Readiness::Notify { .. }) | (Action::Unchanged | Action::Install | Action::Stop | Action::Remove | Action::Overridden(_), _) => false,
        });
        let reload = (action == Action::Reload && needs.contains(&OnChange::Reload)).then(|| service.reload.clone());
        let awaited = awaited.cloned().map(Box::new);
        Change { service: id.clone(), action, comparison: Some(comparison), units: files, removed, upload, files: program_files, reload, readiness: awaited }
    }

    fn unsupported_settings(&self, prefix: &str, service: &Service, named: &BTreeMap<&str, &ServiceId>, observation: &Observation) -> Vec<ServiceError> {
        let Service { id, environment, working_directory, user, limits: Limits { files, .. }, after, schedule, restart, attempts, readiness, .. } = service;
        let counted = match attempts {
            Attempts::Count(count) => Some(count),
            Attempts::Unlimited => None,
        };
        let is_reloaded = service.files.values().any(|file| file.on_change == OnChange::Reload);
        let limit = observation.open_file_limit.filter(|_| id.scope == Scope::User);
        let absent = after.iter().filter(|before| self.manager.honors(id.scope, Field::After) && is_owned(prefix, before) && !named.contains_key(before.as_str())).join(", ");
        let is_guarded = |path: &Path| self.manager == Manager::Launchd && ["Desktop", "Documents", "Downloads"].iter().any(|name| path.starts_with(self.home.join(name)));
        let guarded = working_directory.as_deref().filter(|folder| is_guarded(folder));
        let conflicting = [
            files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| (Field::OpenFiles, files.to_string())),
            (!absent.is_empty()).then_some((Field::After, absent)),
            guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
            user.as_ref().filter(|_| service.while_exists.is_some()).map(|name| (Field::User, format!("{name} beside a removal by the service itself"))),
            (service.while_exists.is_some() && !service.files.is_empty()).then(|| (Field::Files, "a removal by the service itself".to_owned())),
            (schedule.is_some() && readiness.is_some()).then(|| (Field::Readiness, "a schedule".to_owned())),
            (schedule.is_some() && is_reloaded).then(|| (Field::Files, "a reload beside a schedule".to_owned())),
            (schedule.is_some() && *restart == Restart::Always).then(|| (Field::Restart, "always beside a schedule".to_owned())),
            counted.filter(|_| schedule.is_some() && self.manager.honors(id.scope, Field::Attempts)).map(|count| (Field::Attempts, format!("{count} beside a schedule"))),
        ];
        let variables = environment.iter().filter_map(|(name, value)| match name.as_bytes() {
            [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') =>
                value.contains('\0').then(|| format!("{name}, whose value holds NUL")),
            _ => Some(name.clone()),
        });
        let misplaced = service.files.iter().flat_map(|(path, file)| {
            let resolved = self.file_path(id.scope, path);
            let is_refused = is_guarded(&resolved) || !self.is_placeable(&resolved);
            let owner = file.owner.as_ref().filter(|_| id.scope == Scope::User);
            [is_refused.then(|| path.display().to_string()), owner.map(|owner| format!("{} owned by {owner}", path.display()))]
        });
        let found = service
            .unsupported(self.manager)
            .chain(conflicting.into_iter().flatten())
            .chain(variables.map(|found| (Field::Environment, found)))
            .chain(misplaced.flatten().map(|found| (Field::Files, found)));
        found.map(|(field, found)| self.unsupported(&id.name, field, found)).collect()
    }

    // --- [OWNERSHIP]

    pub(crate) fn owned_file(&self, prefix: &str, path: &Path) -> Option<(ServiceId, FileKind)> {
        Scope::ALL.into_iter().find_map(|scope| self.identify(scope, path)).filter(|(id, _)| is_owned(prefix, &id.name))
    }

    fn uploaded<'entry>(&self, id: &ServiceId, entries: impl Iterator<Item = &'entry Entry>) -> BTreeSet<String> {
        let folder = self.program_directory(id);
        entries.filter_map(|entry| self.command_words(entry)).flatten().filter(|word| Path::new(word).starts_with(&folder)).collect()
    }

    #[must_use]
    pub fn loaded(&self, id: &ServiceId, status: &ServiceStatus) -> Option<FileKind> {
        let fragment = status.fragment.as_ref()?;
        let owned = self.owned_paths(id);
        let kind = *owned.get(fragment)?;
        Self::overrides(&owned, Some(status), &BTreeMap::new()).is_none().then_some(kind)
    }

    pub(crate) fn overrides(owned: &BTreeMap<PathBuf, FileKind>, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Entry>) -> Option<NEVec<PathBuf>> {
        let units = || owned.iter().filter(|(_, kind)| matches!(kind, FileKind::Plist | FileKind::Service | FileKind::Timer)).map(|(path, _)| path);
        let is_global = |path: &Path| units().any(|unit| unit.extension() == path.parent().and_then(Path::file_stem));
        let drop_ins = status.into_iter().flat_map(|status| &status.drop_ins).filter(|path| !is_global(path));
        let foreign = status.and_then(|status| status.fragment.as_ref()).filter(|path| !units().any(|unit| unit == *path));
        let masks = units().filter(|path| matches!(files.get(*path), Some(Entry::Link(target)) if target == Path::new("/dev/null")));
        let masked = status.filter(|status| status.masked && masks.clone().next().is_none()).and_then(|_| units().next());
        NEVec::try_from_vec(drop_ins.chain(foreign).chain(masks).chain(masked).unique().cloned().collect())
    }
}

// --- [SETTINGS]

fn paired<Key: Ord, T>(declared: BTreeMap<Key, T>, observed: BTreeMap<Key, T>) -> BTreeMap<Key, [Option<T>; 2]> {
    declared
        .into_iter()
        .merge_join_by(observed, |(one, _), (other, _)| one.cmp(other))
        .map(|pair| match pair {
            EitherOrBoth::Both((name, wanted), (_, held)) => (name, [Some(wanted), Some(held)]),
            EitherOrBoth::Left((name, wanted)) => (name, [Some(wanted), None]),
            EitherOrBoth::Right((name, held)) => (name, [None, Some(held)]),
        })
        .collect()
}

fn readings(owned: &BTreeMap<PathBuf, FileKind>, files: &BTreeMap<PathBuf, Entry>) -> Result<BTreeMap<Difference, Vec<String>>, ServiceError> {
    let rows = owned.iter().filter_map(|(path, kind)| match files.get(path)? {
        Entry::File(bytes) => Some(settings(*kind, bytes)),
        Entry::Link(_) => None,
    });
    rows.process_results(|decoded| grouped(decoded.flatten()))
}

fn digest(values: Vec<String>) -> [u8; 32] {
    let framed = values.into_iter().fold(Sha256::new(), |digest, value| digest.chain_update((value.len() as u64).to_be_bytes()).chain_update(value));
    framed.finalize().0
}

fn settings(kind: FileKind, bytes: &[u8]) -> Result<Vec<(Difference, [String; 1])>, ServiceError> {
    Ok(match kind {
        FileKind::Env => assignments(bytes)?.into_iter().map(|(name, value)| (Difference::Variable(name), [value])).collect(),
        FileKind::Logs => vec![(Difference::Logs, [String::from_utf8_lossy(bytes).into_owned()])],
        FileKind::Plist => launchd::decode_settings(bytes)?,
        FileKind::Record => decode(bytes).map(|_| Vec::new()).map_err(io::Error::from)?,
        FileKind::Link | FileKind::Journal | FileKind::Programs => Vec::new(),
        FileKind::Service | FileKind::Timer => systemd::decode_settings(bytes),
    })
}

// --- [PLANNING]

fn dependency_ranks(services: &[Service]) -> (BTreeMap<&str, usize>, Option<ServiceError>) {
    let mut ranks = services.iter().map(|service| (service.id.name.as_str(), 0)).collect::<BTreeMap<_, _>>();
    let edges = services.iter().flat_map(|service| service.after.iter().map(|before| (service.id.name.as_str(), before.as_str(), ())));
    let graph = edges.filter(|(_, before, ())| ranks.contains_key(before)).collect::<DiGraphMap<_, _>>();
    let (ordered, cycles): (Vec<_>, Vec<_>) = tarjan_scc(&graph).into_iter().partition(|component| matches!(component.as_slice(), &[name] if !graph.contains_edge(name, name)));
    let cyclic = cycles.into_iter().flatten().sorted().map(str::to_owned).collect::<Vec<_>>();
    for name in ordered.into_iter().flatten() {
        ranks.insert(name, graph.neighbors(name).filter_map(|before| ranks.get(before)).max().map_or(0, |rank| rank + 1));
    }
    (ranks, (!cyclic.is_empty()).then_some(ServiceError::DependencyCycle { services: cyclic }))
}

fn is_loaded(Service { start, schedule, .. }: &Service, status: &ServiceStatus) -> bool {
    match status.active {
        _ if schedule.is_some() => status.is_active(),
        Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating) => status.finished && *start == Activation::Automatic,
        Some(ActiveState::Active | ActiveState::Activating | ActiveState::Reloading | ActiveState::Other) | None => status.is_active() || status.process != ProcessState::NotLoaded,
    }
}

pub(crate) fn is_owned(prefix: &str, name: &str) -> bool {
    match (prefix.ends_with('.'), name.strip_prefix(prefix).map(str::as_bytes)) {
        (false, Some([])) => name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@' | b':'))),
        (true, Some([b'a'..=b'z', rest @ ..])) => rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')),
        _ => false,
    }
}
