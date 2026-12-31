use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use serde::{Deserialize, Serialize};
use zirbana_machine::files::{Content, Source};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::FileChange;
use crate::manager::{ServiceGroup, ServiceManager};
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

impl From<Process> for Transition {
    fn from(process: Process) -> Self { Self { process, .. } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub units: BTreeMap<PathBuf, Content>,
    pub files: BTreeMap<PathBuf, FileChange>,
    pub transition: Transition,
    pub interrupts: bool,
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
    pub fn new(group: &ServiceGroup<'_>, services: &[Service], observation: &Observation) -> Result<Self, NEVec<ServiceError>> {
        let ServiceGroup { manager, prefix, .. } = *group;
        let declared = services.iter().map(|service| (service.id.name.as_str(), service)).collect::<BTreeMap<_, _>>();
        let files = observation.files.keys().filter_map(|path| group.identify(path));
        let (journals, units): (BTreeSet<_>, Vec<_>) = files.partition_map(|(id, kind)| if kind == FileKind::Journal { Either::Left(id) } else { Either::Right(id) });
        let installed = units.into_iter().chain(observation.services.keys().filter(|id| group.owns(&id.name)).cloned()).collect::<BTreeSet<_>>();
        let names = group.selected(services.iter().map(|service| &service.id).chain(&installed).chain(&journals));
        let is_selected = |id: &ServiceId| names.contains(id.name.as_str());

        let claims = manager.claims(iter::chain(&observation.records, &observation.files), &observation.program_files);
        let compared = services.iter().filter(|service| is_selected(&service.id)).map(|service| {
            let (units, files) = (manager.render(service)?, claims.changes(&service.id, manager.program_files(service)?));
            let comparison = Comparison::new(manager, service, &units, &files, observation)?;
            Ok::<_, ServiceError>((service, units, files, comparison))
        });
        let (compared, unreadable): (Vec<_>, Vec<_>) = compared.partition_result();
        let claimed =
            compared.iter().flat_map(|(service, _, files, _)| files.iter().filter(|(_, change)| change.content != Content::Absent).map(move |(path, change)| (&service.id, path, &change.content)));
        let contested = claims.refusals(|id| group.owns(&id.name) && is_selected(id), claimed);
        let unowned = declared.keys().filter(|name| !group.owns(name)).map(|name| ServiceError::Unowned { service: (*name).to_owned(), prefix: prefix.to_owned() });
        let unsupported = services.iter().flat_map(|service| manager.refusals(service, observation, |before| group.owns(before) && !declared.contains_key(before)));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = ranks(services);
        NEVec::try_from_vec(unowned.chain(unsupported).chain(unreadable).chain(contested).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let overrides = |id: &ServiceId| manager.overrides(id, observation.services.get(id), &observation.files);
        let is_superseded = |id: &ServiceId| declared.get(id.name.as_str()).is_none_or(|successor| successor.id != *id && overrides(&successor.id).is_none());
        let converged = compared.into_iter().map(|(service, units, files, comparison)| {
            let (comparison, action) = match overrides(&service.id) {
                Some(paths) => (None, Action::Overridden(paths)),
                None => {
                    let action = manager.converge(service, units, files, &comparison, &observation.files);
                    (Some(comparison), action)
                }
            };
            Change { service: service.id.clone(), after: service.after.clone(), comparison, action }
        });
        let converged = converged.collect::<Vec<_>>();
        let is_written = |name: &str| converged.iter().any(|change| change.service.name == name && change.exchange().is_some());
        let retired = installed.iter().filter(|id| is_selected(id) && is_superseded(id)).map(|id| {
            let removal = || {
                let transition = Transition { ending: Some(Ending::Retire), process: Process::Keep, .. };
                let units = manager.owned_paths(id).into_keys().map(|path| (path, Content::Absent)).collect();
                let successor = declared.get(id.name.as_str()).into_iter();
                let moving = successor.flat_map(|successor| successor.files.keys().map(move |path| manager.file_path(successor.id.scope, path))).collect::<BTreeSet<_>>();
                let recorded = claims.changes(id, BTreeMap::new()).into_iter();
                let files = match id.scope {
                    Scope::System if is_written(&id.name) => {
                        let released = moving.into_iter().map(|path| (path, FileChange { content: Content::Absent, needs: Some(OnChange::Restart), readers: BTreeSet::new() }));
                        released.chain(recorded).collect()
                    }
                    Scope::User | Scope::System => recorded.filter(|(path, _)| !moving.contains(path)).collect(),
                };
                Action::Remove(Exchange { units, files, transition, interrupts: observation.services.get(id).is_some_and(|status| status.process.pid().is_some()) })
            };
            Change { service: id.clone(), after: BTreeSet::new(), comparison: None, action: overrides(id).map_or_else(removal, Action::Overridden) }
        });
        let retired = retired.collect::<Vec<_>>();
        let stages = grouped::<_, _, Vec<_>>(iter::chain(retired, converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        let stages = stages.into_values().map(|stage| stage.into_iter().sorted_by(|change, other| change.service.name.cmp(&other.service.name)).collect());
        Ok(Self { stages: stages.collect(), interrupted: journals.iter().filter(|id| is_selected(id)).cloned().collect() })
    }

    pub fn stages(&self) -> impl Iterator<Item = &[Change]> { self.stages.iter().map(Vec::as_slice) }

    pub fn changes(&self) -> impl Iterator<Item = &Change> { self.stages().flatten().filter(|change| change.action != Action::Unchanged) }

    pub fn interrupted(&self) -> impl Iterator<Item = &ServiceId> { self.interrupted.iter() }

    pub fn is_empty(&self) -> bool { self.changes().next().is_none() && self.interrupted.is_empty() }

    pub(crate) fn effective(&self) -> impl Iterator<Item = &ServiceId> { self.stages().flatten().filter(|change| change.exchange().is_some()).map(|change| &change.service) }

    pub(crate) fn scopes(&self) -> BTreeSet<Scope> { iter::chain(self.effective(), &self.interrupted).map(|id| id.scope).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceGroup<'_> {
    pub async fn plan(&self, services: &[Service]) -> Result<Plan, NEVec<ServiceError>> { Plan::new(self, services, &self.manager.observe(self.prefix, services).await?) }
}

impl ServiceManager {
    fn converge(&self, service: &Service, units: BTreeMap<PathBuf, Content>, files: BTreeMap<PathBuf, FileChange>, comparison: &Comparison, installed: &BTreeMap<PathBuf, Content>) -> Action {
        let Service { id, start, trigger, .. } = service;
        let Comparison { is_installed, differences, .. } = comparison;
        let status = comparison.status.as_ref();
        let (readiness, reload) = match trigger {
            Trigger::Continuous { readiness, reload, .. } => (readiness.as_ref(), Some(reload)),
            Trigger::Schedule { .. } => (None, None),
        };
        let is_sent = differences.contains(&Difference::Program);
        let sent = self.upload_paths(service).filter(|_| is_sent).map(|(copy, source)| (copy, Content::File { source: Source::File(source.clone()), mode: 0o755, .. }));
        let former = self.owned_paths(id).into_iter().filter(|(_, kind)| *kind != FileKind::Programs || is_sent || service.upload.is_none()).map(|(path, _)| (path, Content::Absent));

        // --- [PROCESS]

        let is_replaced = !is_installed || differences.iter().any(Difference::is_read_at_start);
        let read_while_running = reload.into_iter().flat_map(|_| files.values()).filter_map(|change| change.needs);
        let need = is_replaced.then_some(OnChange::Restart).into_iter().chain(read_while_running).min();
        let is_loaded = status.is_some_and(|status| service.is_loaded(status));
        let is_running = status.is_some_and(|status| status.process.pid().is_some());
        let is_disabled = self.manager == Manager::Launchd && status.is_some_and(|status| status.enabled == Some(false));
        let process = match (start, need) {
            (Activation::Automatic, _) if differences.contains(&Difference::Process) => Process::Start,
            (Activation::Automatic | Activation::OnRequest, Some(OnChange::Restart)) if is_loaded => Process::Restart,
            (Activation::Automatic | Activation::OnRequest, Some(need @ (OnChange::Reload | OnChange::None))) if is_loaded && is_running =>
                Process::Reload { by: reload.filter(|_| need == OnChange::Reload).cloned(), within: Readiness::start_limit(readiness) },
            (Activation::Automatic, _) if is_loaded && is_disabled => Process::Start,
            (Activation::Automatic | Activation::OnRequest | Activation::Stopped, _) => Process::Keep,
        };
        let is_awaited = |readiness: &Readiness| match (&process, readiness) {
            (Process::Keep, _) | (_, Readiness::Notify { .. }) => false,
            (Process::Reload { .. }, Readiness::Check { .. }) => true,
            (Process::Start | Process::Restart, Readiness::Check { runner, .. }) => self.manager == Manager::Launchd || runner.is_empty(),
        };
        let readiness = readiness.filter(|readiness| is_awaited(readiness)).cloned();

        // --- [ENDING]

        let timer = self.unit_path(id, *start).with_extension(UnitType::Timer.to_string());
        let [was_scheduled, is_scheduled] = [installed, &units].map(|files| files.contains_key(&timer));
        let is_ended = *start == Activation::Stopped || is_scheduled && !was_scheduled || self.manager == Manager::Launchd && process == Process::Restart;
        let stopped = (is_ended && status.is_some_and(ServiceStatus::needs_stop)).then_some(Ending::Stop);
        let ending = (was_scheduled && !is_scheduled).then_some(Ending::Retire).or(stopped);
        let interrupts = is_running && (ending.is_some() || process == Process::Restart && !was_scheduled);
        let is_current = *is_installed && differences.iter().all(|difference| matches!(difference, Difference::Process | Difference::Interrupted));
        match (ending, process) {
            (None, Process::Keep) if is_current => Action::Unchanged,
            (ending, process) => Action::Update(Exchange { units: former.chain(units).chain(sent).collect(), files, transition: Transition { ending, process, readiness }, interrupts }),
        }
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

    pub(crate) fn overrides(&self, id: &ServiceId, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Content>) -> Option<NEVec<PathBuf>> {
        let units = self.owned_paths(id).into_iter().filter(|(_, kind)| matches!(kind, FileKind::Plist | FileKind::Service | FileKind::Timer)).map(|(path, _)| path).collect::<Vec<_>>();
        let drop_ins = status.into_iter().flat_map(|status| &status.drop_ins);
        let foreign = status.and_then(|status| status.fragment.as_ref()).filter(|path| !units.contains(path));
        let links = units.iter().filter(|path| matches!(files.get(*path), Some(Content::Link(_)))).collect::<Vec<_>>();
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
