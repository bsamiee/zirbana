use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use serde::{Deserialize, Serialize};
use zirbana_machine::files::Entry;

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::FileChange;
use crate::manager::ServiceManager;
use crate::observation::Observation;
use crate::schedule::{Schedule, Timing, duration};
use crate::service::{Activation, FileKind, Readiness, Service, ServiceId, Trigger};
use crate::status::ServiceStatus;
use crate::supervision::{Attempts, Field, Limits, Manager, OnChange, Scope, ServiceReload, Signal};
use crate::supervisor::Ending;
use crate::units::UnitType;

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub enum Process {
    Keep,
    Start,
    Restart,
    Reload { by: Option<ServiceReload>, within: Duration },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Transition {
    pub ending: Option<Ending> = None,
    pub process: Process,
    pub readiness: Option<Readiness> = None,
}

impl Transition {
    pub const fn is_interruption(&self) -> bool { matches!((&self.ending, &self.process), (_, Process::Restart) | (Some(_), Process::Keep)) }
}

impl From<Process> for Transition {
    fn from(process: Process) -> Self { Self { process, .. } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Program {
    Keep,
    Upload { source: PathBuf, destination: PathBuf },
    Remove,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub units: BTreeMap<PathBuf, Entry>,
    pub program: Program,
    pub files: BTreeMap<PathBuf, FileChange>,
    pub transition: Transition,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Unchanged,
    Update(Exchange),
    Remove(Exchange),
    Overridden(NEVec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub service: ServiceId,
    pub after: BTreeSet<String>,
    pub comparison: Option<Comparison>,
    pub action: Action,
}

impl Change {
    pub const fn exchange(&self) -> Option<&Exchange> {
        match &self.action {
            Action::Update(exchange) | Action::Remove(exchange) => Some(exchange),
            Action::Unchanged | Action::Overridden(_) => None,
        }
    }
}

// --- [PLANS]

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    stages: Vec<Vec<Change>>,
    interrupted: BTreeSet<ServiceId>,
}

impl Plan {
    pub fn new(manager: &ServiceManager, prefix: &str, services: &[Service], observation: &Observation) -> Result<Self, NEVec<ServiceError>> {
        Group { manager, prefix, is_selected: &|_| true, bound: NonZero::<usize>::MIN }.plan(services, observation)
    }

    pub fn stages(&self) -> impl Iterator<Item = &[Change]> { self.stages.iter().map(Vec::as_slice) }

    pub fn changes(&self) -> impl Iterator<Item = &Change> { self.stages().flatten().filter(|change| change.action != Action::Unchanged) }

    pub fn interrupted(&self) -> impl Iterator<Item = &ServiceId> { self.interrupted.iter() }

    pub(crate) fn effective(&self) -> impl Iterator<Item = &ServiceId> { self.stages().flatten().filter(|change| change.exchange().is_some()).map(|change| &change.service) }

    pub(crate) fn scopes(&self) -> BTreeSet<Scope> { iter::chain(self.effective(), &self.interrupted).map(|id| id.scope).collect() }
}

// --- [OWNERSHIP]

#[derive(Clone, Copy)]
pub(crate) struct Group<'run> {
    pub(crate) manager: &'run ServiceManager,
    pub(crate) prefix: &'run str,
    pub(crate) is_selected: &'run dyn Fn(&ServiceId) -> bool,
    pub(crate) bound: NonZero<usize>,
}

impl Group<'_> {
    pub(crate) fn owns(&self, name: &str) -> bool {
        match (self.prefix.ends_with('.'), name.strip_prefix(self.prefix).map(str::as_bytes)) {
            (false, Some([])) => name.split('.').all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'@' | b':'))),
            (true, Some([b'a'..=b'z', rest @ ..])) => rest.iter().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'-')),
            (false, Some(_)) | (true, Some([] | [_, ..])) | (_, None) => false,
        }
    }

    pub(crate) fn identify(&self, path: &Path) -> Option<(ServiceId, FileKind)> { self.manager.identify(path).filter(|(id, _)| self.owns(&id.name)) }

    pub(crate) fn selected<'id>(&self, ids: impl IntoIterator<Item = &'id ServiceId>) -> BTreeSet<&'id str> { ids.into_iter().filter(|id| (self.is_selected)(id)).map(|id| id.name.as_str()).collect() }

    // --- [PLANNING]

    pub(crate) fn plan(&self, services: &[Service], observation: &Observation) -> Result<Plan, NEVec<ServiceError>> {
        let Self { manager, prefix, .. } = *self;
        let declared = services.iter().map(|service| (service.id.name.as_str(), service)).collect::<BTreeMap<_, _>>();
        let files = observation.files.iter().filter_map(|(path, entry)| Some((self.identify(path)?, (path, entry))));
        let (journals, units): (BTreeSet<_>, Vec<_>) = files.partition_map(|((id, kind), file)| if kind == FileKind::Journal { Either::Left(id) } else { Either::Right((id, Some(file))) });
        let reported = observation.services.keys().filter(|id| self.owns(&id.name)).map(|id| (id.clone(), None));
        let installed = grouped::<_, _, BTreeMap<&PathBuf, &Entry>>(units.into_iter().chain(reported));
        let names = self.selected(services.iter().map(|service| &service.id).chain(installed.keys()).chain(&journals));
        let is_selected = |id: &ServiceId| names.contains(id.name.as_str());

        let claims = manager.claims(iter::chain(&observation.records, &observation.files), &observation.program_files);
        let compared = services.iter().filter(|service| is_selected(&service.id)).map(|service| {
            let (units, files) = (manager.render(service)?, claims.changes(&service.id, manager.program_files(service)?, observation.services.get(&service.id)));
            let comparison = Comparison::new(manager, service, &units, &files, observation)?;
            Ok::<_, ServiceError>((service, units, files, comparison))
        });
        let (compared, unreadable): (Vec<_>, Vec<_>) = compared.partition_result();
        let claimed = compared.iter().flat_map(|(service, _, files, _)| files.iter().filter_map(move |(path, change)| Some((&service.id, path, change.file.as_ref()?))));
        let contested = claims.refusals(|id| self.owns(&id.name) && is_selected(id), claimed);
        let unowned = declared.keys().filter(|name| !self.owns(name)).map(|name| ServiceError::Unowned { service: (*name).to_owned(), prefix: prefix.to_owned() });
        let unsupported = services.iter().flat_map(|service| manager.refusals(service, observation, |before| self.owns(before) && !declared.contains_key(before)));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = ranks(services);
        NEVec::try_from_vec(unowned.chain(unsupported).chain(unreadable).chain(contested).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let overrides = |id: &ServiceId| manager.overrides(id, observation.services.get(id), &observation.files);
        let is_superseded = |id: &ServiceId| declared.get(id.name.as_str()).is_none_or(|successor| successor.id != *id && overrides(&successor.id).is_none());
        let retired = installed.keys().filter(|id| is_selected(id) && is_superseded(id)).map(|id| {
            let removal = || {
                let transition = Transition { ending: Some(Ending::Retire), process: Process::Keep, .. };
                Action::Remove(Exchange { units: BTreeMap::new(), program: Program::Remove, files: claims.changes(id, BTreeMap::new(), None), transition })
            };
            Change { service: id.clone(), after: BTreeSet::new(), comparison: None, action: overrides(id).map_or_else(removal, Action::Overridden) }
        });
        let absent = BTreeMap::new();
        let converged = compared.into_iter().map(|(service, units, files, comparison)| {
            let converging = || {
                let action = manager.converge(service, units, files, &comparison, installed.get(&service.id).unwrap_or(&absent));
                (Some(comparison), action)
            };
            let (comparison, action) = overrides(&service.id).map_or_else(converging, |paths| (None, Action::Overridden(paths)));
            Change { service: service.id.clone(), after: service.after.clone(), comparison, action }
        });
        let stages = grouped::<_, _, Vec<_>>(retired.chain(converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        let stages = stages.into_values().map(|stage| stage.into_iter().sorted_by(|change, other| change.service.name.cmp(&other.service.name)).collect());
        Ok(Plan { stages: stages.collect(), interrupted: journals.iter().filter(|id| is_selected(id)).cloned().collect() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn plan(&self, prefix: &str, services: &[Service]) -> Result<Plan, NEVec<ServiceError>> { Plan::new(self, prefix, services, &self.observe(prefix, services).await?) }

    fn converge(&self, service: &Service, units: BTreeMap<PathBuf, Entry>, files: BTreeMap<PathBuf, FileChange>, comparison: &Comparison, former: &BTreeMap<&PathBuf, &Entry>) -> Action {
        let Service { id, start, trigger, .. } = service;
        let Comparison { is_installed, differences, .. } = comparison;
        let status = comparison.status.as_ref();
        let (readiness, reload) = match trigger {
            Trigger::Continuous { readiness, reload, .. } => (readiness.as_ref(), Some(reload)),
            Trigger::Schedule { .. } => (None, None),
        };
        let is_abandoned = !self.uploaded(id, former.values().copied()).is_subset(&self.uploaded(id, units.values()));
        let program = match self.upload_paths(service).filter(|_| is_abandoned || differences.contains(&Difference::Program)) {
            Some((destination, source)) => Program::Upload { source: source.clone(), destination },
            None if is_abandoned => Program::Remove,
            None => Program::Keep,
        };

        // --- [PROCESS]

        let needs = files.values().filter_map(|change| change.needs).collect::<Vec<_>>();
        let is_replaced = !is_installed || matches!(program, Program::Upload { .. }) || differences.iter().any(Difference::is_read_at_start);
        let is_restarted = is_replaced || reload.is_some() && needs.contains(&OnChange::Restart);
        let is_reloaded = !needs.is_empty() && reload.is_some() && status.is_some_and(|status| status.process.pid().is_some());
        let is_loaded = status.is_some_and(|status| service.is_loaded(status));
        let is_disabled = self.manager == Manager::Launchd && status.is_some_and(|status| status.enabled == Some(false));
        let process = match start {
            Activation::Automatic if differences.contains(&Difference::Process) => Process::Start,
            Activation::Automatic | Activation::OnRequest if is_loaded && is_restarted => Process::Restart,
            Activation::Automatic | Activation::OnRequest if is_loaded && is_reloaded =>
                Process::Reload { by: reload.filter(|_| needs.contains(&OnChange::Reload)).cloned(), within: Readiness::start_limit(readiness) },
            Activation::Automatic if is_loaded && is_disabled => Process::Start,
            Activation::Automatic | Activation::OnRequest | Activation::Stopped => Process::Keep,
        };
        let is_awaited = |readiness: &Readiness| match (&process, readiness) {
            (Process::Keep, _) | (_, Readiness::Notify { .. }) => false,
            (Process::Reload { .. }, Readiness::Check { .. }) => true,
            (Process::Start | Process::Restart, Readiness::Check { runner, .. }) => self.manager == Manager::Launchd || runner.is_empty(),
        };
        let readiness = readiness.filter(|readiness| is_awaited(readiness)).cloned();

        // --- [ENDING]

        let timer = self.unit_path(id, *start).with_extension(UnitType::Timer.to_string());
        let ending = match (former.contains_key(&timer), units.contains_key(&timer)) {
            (true, false) => Some(Ending::Retire),
            (was_scheduled, is_scheduled) => {
                let is_ended = *start == Activation::Stopped || is_scheduled && !was_scheduled || self.manager == Manager::Launchd && process == Process::Restart;
                (is_ended && status.is_some_and(ServiceStatus::needs_stop)).then_some(Ending::Stop)
            }
        };
        let is_current = *is_installed && differences.iter().all(|difference| matches!(difference, Difference::Process | Difference::Interrupted));
        match (ending, process) {
            (None, Process::Keep) if is_current => Action::Unchanged,
            (ending, process) => Action::Update(Exchange { units, program, files, transition: Transition { ending, process, readiness } }),
        }
    }

    fn uploaded<'entry>(&self, id: &ServiceId, units: impl Iterator<Item = &'entry Entry>) -> BTreeSet<String> {
        let folder = self.program_directory(id);
        units.filter_map(|unit| self.command_words(unit)).flatten().filter(|word| Path::new(word).starts_with(&folder)).collect()
    }

    // --- [REFUSALS]

    pub(crate) fn refusals(&self, service: &Service, observation: &Observation, is_missing: impl Fn(&str) -> bool) -> Vec<ServiceError> {
        const NOTIFY_RELOAD: u32 = 253;
        let Service { id: ServiceId { name, scope }, environment, environment_file, files, working_directory, while_exists, user, logs, after, trigger, stop, .. } = service;
        let Limits { memory, cpus, files: open_files } = service.limits;
        let notify = || "notify".to_owned();
        let triggered = match trigger {
            Trigger::Continuous { attempts, readiness, watchdog, reload, .. } => vec![
                (Field::Attempts, if let Attempts::Count(count) = attempts { Some(count.to_string()) } else { None }),
                (Field::Notify, matches!(readiness, Some(Readiness::Notify { .. })).then(notify)),
                (Field::Watchdog, watchdog.map(duration)),
                (Field::NotifyReload, (*reload == ServiceReload::Notify).then(notify)),
            ],
            Trigger::Schedule { schedule: Schedule { timing: Timing::Calendar { zone, .. }, .. }, .. } => vec![(Field::TimeZone, zone.as_ref().map(|zone| format!("{zone:?}")))],
            Trigger::Schedule { schedule: Schedule { timing: Timing::Interval(_), .. }, .. } => Vec::new(),
        };
        let settings = [
            (Field::User, user.clone()),
            (Field::EnvironmentFile, environment_file.as_ref().map(|path| path.display().to_string())),
            (Field::Memory, memory.map(|bytes| bytes.to_string())),
            (Field::Cpus, cpus.map(|count| count.to_string())),
            (Field::OpenFiles, open_files.map(|limit| limit.to_string())),
            (Field::Logs, logs.map(|logs| logs.max_size.to_string())),
            (Field::After, after.first().map(|_| after.iter().join(", "))),
            (Field::StopSignal, stop.signal.filter(|signal| *signal != Signal::Term).map(|signal| format!("SIG{signal}"))),
        ];
        let unsupported = settings.into_iter().chain(triggered).filter(|(field, _)| !self.manager.honors(*scope, *field));

        let limit = observation.open_file_limit.filter(|_| *scope == Scope::User);
        let release = observation.release.filter(|release| *release < NOTIFY_RELOAD && matches!(trigger, Trigger::Continuous { reload: ServiceReload::Notify, .. }));
        let missing = after.iter().filter(|before| self.manager.honors(*scope, Field::After) && is_missing(before)).join(", ");
        let is_guarded = |path: &Path| self.manager == Manager::Launchd && ["Desktop", "Documents", "Downloads"].iter().any(|name| path.starts_with(self.home.join(name)));
        let is_reloaded = files.values().any(|file| file.on_change == OnChange::Reload);
        let conflicting = [
            (Field::OpenFiles, open_files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| files.to_string())),
            (Field::NotifyReload, release.map(|release| format!("notify under systemd {release}, before {NOTIFY_RELOAD}"))),
            (Field::After, Some(missing).filter(|missing| !missing.is_empty())),
            (Field::WorkingDirectory, working_directory.as_deref().filter(|folder| is_guarded(folder)).map(|folder| folder.display().to_string())),
            (Field::User, while_exists.as_ref().and(user.as_ref()).map(|user| format!("{user} beside a removal by the service itself"))),
            (Field::Files, while_exists.as_ref().filter(|_| !files.is_empty()).map(|_| "a removal by the service itself".to_owned())),
            (Field::Files, trigger.schedule().filter(|_| is_reloaded).map(|_| "a reload beside a schedule".to_owned())),
        ];
        let variables = environment.iter().map(|(variable, value)| {
            let refused = match variable.as_bytes() {
                [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') =>
                    value.contains('\0').then(|| format!("{variable}, whose value holds NUL")),
                _ => Some(variable.clone()),
            };
            (Field::Environment, refused)
        });
        let misplaced = files.iter().flat_map(|(path, file)| {
            let resolved = self.file_path(*scope, path);
            let owner = file.owner.as_ref().filter(|_| *scope == Scope::User);
            let is_refused = is_guarded(&resolved) || !self.is_placeable(&resolved);
            [is_refused.then(|| path.display().to_string()), owner.map(|owner| format!("{} owned by {owner}", path.display()))].map(|refused| (Field::Files, refused))
        });
        let refused = unsupported.chain(conflicting).chain(variables).chain(misplaced).filter_map(|(field, value)| Some(self.unsupported(name, field, value?)));
        refused.collect()
    }

    // --- [OVERRIDES]

    pub(crate) fn overrides(&self, id: &ServiceId, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Entry>) -> Option<NEVec<PathBuf>> {
        let units = self.owned_paths(id).into_iter().filter(|(_, kind)| matches!(kind, FileKind::Plist | FileKind::Service | FileKind::Timer)).map(|(path, _)| path).collect::<Vec<_>>();
        let drop_ins = status.into_iter().flat_map(|status| &status.drop_ins);
        let foreign = status.and_then(|status| status.fragment.as_ref()).filter(|path| !units.contains(path));
        let links = units.iter().filter(|path| matches!(files.get(*path), Some(Entry::Link(_)))).collect::<Vec<_>>();
        let masked = status.filter(|status| status.masked && links.is_empty()).and_then(|_| units.first());
        NEVec::try_from_vec(drop_ins.chain(foreign).chain(links.iter().copied()).chain(masked).unique().cloned().collect())
    }
}

fn ranks(services: &[Service]) -> (BTreeMap<&str, usize>, Option<ServiceError>) {
    let mut ranks = services.iter().map(|service| (service.id.name.as_str(), 0)).collect::<BTreeMap<_, _>>();
    let links = services.iter().flat_map(|service| service.after.iter().map(|before| (service.id.name.as_str(), before.as_str(), ())));
    let graph = links.filter(|(_, before, ())| ranks.contains_key(before)).collect::<DiGraphMap<_, _>>();
    let (ordered, cycles): (Vec<_>, Vec<_>) = tarjan_scc(&graph).into_iter().partition(|component| matches!(component.as_slice(), &[name] if !graph.contains_edge(name, name)));
    let cyclic = cycles.into_iter().flatten().sorted().map(str::to_owned).collect::<Vec<_>>();
    for name in ordered.into_iter().flatten() {
        ranks.insert(name, graph.neighbors(name).filter_map(|before| ranks.get(before)).max().map_or(0, |rank| rank + 1));
    }
    (ranks, (!cyclic.is_empty()).then_some(ServiceError::DependencyCycle { services: cyclic }))
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use comparison::{Comparison, Difference, ProgramDigests, Settings};
