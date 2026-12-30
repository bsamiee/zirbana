use core::{iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use zirbana_machine::files::Entry;

use self::comparison::{Activity, Impact};
use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::FileChange;
use crate::manager::ServiceManager;
use crate::observation::Observation;
use crate::service::{Activation, FileKind, Readiness, Service, ServiceId, Trigger};
use crate::status::ServiceStatus;
use crate::supervision::{Field, Limits, Manager, OnChange, Scope, ServiceReload};

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Process {
    Keep,
    Stop,
    Start { readiness: Option<Readiness> },
    Restart { readiness: Option<Readiness> },
    Reload { by: Option<ServiceReload>, readiness: Option<Readiness> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub source: PathBuf,
    pub destination: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    pub comparison: Comparison,
    pub units: BTreeMap<PathBuf, Entry>,
    pub superseded: BTreeSet<PathBuf>,
    pub program: Option<Upload>,
    pub files: BTreeMap<PathBuf, FileChange>,
    pub process: Process,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub paths: BTreeSet<PathBuf>,
    pub files: BTreeMap<PathBuf, FileChange>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Unchanged(Box<Comparison>),
    Update(Box<Update>),
    Remove(Removal),
    Overridden(NEVec<PathBuf>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub service: ServiceId,
    pub after: BTreeSet<String>,
    pub action: Action,
}

impl Change {
    #[must_use]
    pub const fn comparison(&self) -> Option<&Comparison> {
        match &self.action {
            Action::Unchanged(comparison) => Some(comparison),
            Action::Update(update) => Some(&update.comparison),
            Action::Remove(_) | Action::Overridden(_) => None,
        }
    }

    #[must_use]
    pub const fn files(&self) -> Option<&BTreeMap<PathBuf, FileChange>> {
        match &self.action {
            Action::Update(update) => Some(&update.files),
            Action::Remove(removal) => Some(&removal.files),
            Action::Unchanged(_) | Action::Overridden(_) => None,
        }
    }

    const fn is_effective(&self) -> bool { self.files().is_some() }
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

    pub fn changes(&self) -> impl Iterator<Item = &Change> { self.stages().flatten().filter(|change| !matches!(change.action, Action::Unchanged(_))) }

    pub fn interrupted(&self) -> impl Iterator<Item = &ServiceId> { self.interrupted.iter() }

    pub(crate) fn effective(&self) -> impl Iterator<Item = &ServiceId> { self.changes().filter(|change| change.is_effective()).map(|change| &change.service) }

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

    pub(crate) fn identify(&self, path: &Path) -> Option<(ServiceId, FileKind)> { Scope::ALL.into_iter().find_map(|scope| self.manager.identify(scope, path)).filter(|(id, _)| self.owns(&id.name)) }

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
        let claimed = compared.iter().flat_map(|(service, _, files, _)| files.iter().filter_map(move |(path, change)| Some((&service.id, path, change.file()?))));
        let contested = claims.refusals(|id| self.owns(&id.name) && is_selected(id), claimed);
        let unowned = declared.keys().filter(|name| !self.owns(name)).map(|name| ServiceError::Unowned { service: (*name).to_owned(), prefix: prefix.to_owned() });
        let unsupported = services.iter().flat_map(|service| self.unsupported(service, &declared, observation));
        let duplicates = services.iter().map(|service| &service.id.name).duplicates().map(|name| ServiceError::Duplicate { service: name.clone() });
        let (ranks, cycle) = ranks(services);
        NEVec::try_from_vec(unowned.chain(unsupported).chain(unreadable).chain(contested).chain(duplicates).chain(cycle).collect()).map_or(Ok(()), Err)?;

        let overrides = |id: &ServiceId| manager.overrides(id, observation.services.get(id), &observation.files);
        let is_superseded = |id: &ServiceId| declared.get(id.name.as_str()).is_none_or(|successor| successor.id != *id && overrides(&successor.id).is_none());
        let retired = installed.iter().filter(|(id, _)| is_selected(id) && is_superseded(id)).map(|(id, former)| {
            let removal = || Removal { paths: former.keys().copied().cloned().collect(), files: claims.changes(id, BTreeMap::new(), None) };
            Change { service: id.clone(), after: BTreeSet::new(), action: overrides(id).map_or_else(|| Action::Remove(removal()), Action::Overridden) }
        });
        let absent = BTreeMap::new();
        let converged = compared.into_iter().map(|(service, units, files, comparison)| {
            let former = installed.get(&service.id).unwrap_or(&absent);
            let action = overrides(&service.id).map_or_else(|| manager.converge(service, units, files, comparison, former), Action::Overridden);
            Change { service: service.id.clone(), after: service.after.clone(), action }
        });
        let stages = grouped::<_, _, Vec<_>>(retired.chain(converged).map(|change| (ranks.get(change.service.name.as_str()).copied(), [change])));
        let stages = stages.into_values().map(|stage| stage.into_iter().sorted_by(|change, other| change.service.name.cmp(&other.service.name)).collect());
        Ok(Plan { stages: stages.collect(), interrupted: journals.iter().filter(|id| is_selected(id)).cloned().collect() })
    }

    fn unsupported(&self, service: &Service, declared: &BTreeMap<&str, &Service>, observation: &Observation) -> Vec<ServiceError> {
        let Self { manager, .. } = *self;
        let Service { id, environment, working_directory, user, limits: Limits { files, .. }, after, trigger, .. } = service;
        let is_reloaded = service.files.values().any(|file| file.on_change == OnChange::Reload);
        let limit = observation.open_file_limit.filter(|_| id.scope == Scope::User);
        let absent = after.iter().filter(|before| manager.manager.honors(id.scope, Field::After) && self.owns(before) && !declared.contains_key(before.as_str())).join(", ");
        let is_guarded = |path: &Path| manager.manager == Manager::Launchd && ["Desktop", "Documents", "Downloads"].iter().any(|name| path.starts_with(manager.home.join(name)));
        let guarded = working_directory.as_deref().filter(|folder| is_guarded(folder));
        let conflicting = [
            files.filter(|files| limit.is_some_and(|limit| u64::from(files.get()) > limit)).map(|files| (Field::OpenFiles, files.to_string())),
            (!absent.is_empty()).then_some((Field::After, absent)),
            guarded.map(|folder| (Field::WorkingDirectory, folder.display().to_string())),
            user.as_ref().filter(|_| service.while_exists.is_some()).map(|name| (Field::User, format!("{name} beside a removal by the service itself"))),
            (service.while_exists.is_some() && !service.files.is_empty()).then(|| (Field::Files, "a removal by the service itself".to_owned())),
            trigger.schedule().filter(|_| is_reloaded).map(|_| (Field::Files, "a reload beside a schedule".to_owned())),
        ];
        let variables = environment.iter().filter_map(|(name, value)| match name.as_bytes() {
            [b'a'..=b'z' | b'A'..=b'Z' | b'_', rest @ ..] if rest.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_') =>
                value.contains('\0').then(|| format!("{name}, whose value holds NUL")),
            _ => Some(name.clone()),
        });
        let misplaced = service.files.iter().flat_map(|(path, file)| {
            let resolved = manager.file_path(id.scope, path);
            let is_refused = is_guarded(&resolved) || !manager.is_placeable(&resolved);
            let owner = file.owner.as_ref().filter(|_| id.scope == Scope::User);
            [is_refused.then(|| path.display().to_string()), owner.map(|owner| format!("{} owned by {owner}", path.display()))]
        });
        let settings = service
            .unsupported(manager.manager)
            .chain(conflicting.into_iter().flatten())
            .chain(variables.map(|variable| (Field::Environment, variable)))
            .chain(misplaced.flatten().map(|file| (Field::Files, file)));
        settings.map(|(field, value)| manager.unsupported(&id.name, field, value)).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub async fn plan(&self, prefix: &str, services: &[Service]) -> Result<Plan, NEVec<ServiceError>> { Plan::new(self, prefix, services, &self.observe(prefix, services).await?) }

    fn converge(&self, service: &Service, units: BTreeMap<PathBuf, Entry>, files: BTreeMap<PathBuf, FileChange>, comparison: Comparison, former: &BTreeMap<&PathBuf, &Entry>) -> Action {
        let Service { id, start, trigger, .. } = service;
        let (readiness, reload) = match trigger {
            Trigger::Continuous { readiness, reload, .. } => (readiness.as_ref(), Some(reload)),
            Trigger::Schedule { .. } => (None, None),
        };
        let Comparison { registration, is_installed, differences, .. } = &comparison;
        let kinds = self.owned_paths(id);
        let is_setting = |path: &Path| matches!(kinds.get(path), Some(FileKind::Plist | FileKind::Service | FileKind::Timer | FileKind::Env));
        let is_newly_scheduled = kinds.iter().any(|(path, kind)| *kind == FileKind::Timer && units.contains_key(path) && !former.contains_key(path));
        let stray = former.keys().copied().filter(|path| is_setting(path) && (is_newly_scheduled || !units.contains_key(*path))).cloned();
        let is_abandoned = !self.uploaded(id, former.values().copied()).is_subset(&self.uploaded(id, units.values()));
        let superseded = stray.chain(is_abandoned.then(|| self.program_directory(id))).collect();
        let program = self.upload_paths(service).filter(|_| is_abandoned || differences.contains(&Difference::Program)).map(|(destination, source)| Upload { source: source.clone(), destination });

        let needs = files.values().filter_map(FileChange::needs).collect::<Vec<_>>();
        let replaced = (!is_installed || program.is_some()).then_some(Impact::Restart);
        let settings = differences.iter().map(Difference::impact);
        let rewritten = needs.iter().map(|need| if trigger.schedule().is_none() && *need == OnChange::Restart { Impact::Restart } else { Impact::Install });
        let impact = settings.chain(rewritten).chain(replaced).max().unwrap_or(Impact::None);

        let is_checked_here = |readiness: &Readiness| matches!(readiness, Readiness::Check { runner, .. } if self.manager == Manager::Launchd || runner.is_empty());
        let awaited = || readiness.filter(|readiness| is_checked_here(readiness)).cloned();
        let is_disabled = self.manager == Manager::Launchd && registration.status().is_some_and(|status| status.enabled == Some(false));
        let process = match (registration.activity(service), start, impact) {
            (_, Activation::Stopped, _) if registration.status().is_some_and(ServiceStatus::needs_stop) => Process::Stop,
            (Activity::Loaded | Activity::Running, Activation::Automatic | Activation::OnRequest, Impact::Restart) => Process::Restart { readiness: awaited() },
            (Activity::Running, Activation::Automatic | Activation::OnRequest, _) if !needs.is_empty() =>
                Process::Reload { by: reload.filter(|_| needs.contains(&OnChange::Reload)).cloned(), readiness: readiness.cloned() },
            (Activity::Idle, Activation::Automatic, _) => Process::Start { readiness: awaited() },
            (_, _, Impact::None) => return Action::Unchanged(Box::new(comparison)),
            (Activity::Loaded | Activity::Running, Activation::Automatic, Impact::Install) if is_disabled => Process::Start { readiness: awaited() },
            (_, _, Impact::Install | Impact::Restart) => Process::Keep,
        };
        Action::Update(Box::new(Update { comparison, units, superseded, program, files, process }))
    }

    fn uploaded<'entry>(&self, id: &ServiceId, units: impl Iterator<Item = &'entry Entry>) -> BTreeSet<String> {
        let folder = self.program_directory(id);
        units.filter_map(|unit| self.command_words(unit)).flatten().filter(|word| Path::new(word).starts_with(&folder)).collect()
    }

    // --- [OVERRIDES]

    #[must_use]
    pub fn loaded(&self, id: &ServiceId, status: &ServiceStatus) -> Option<FileKind> {
        let kind = *self.owned_paths(id).get(status.fragment.as_ref()?)?;
        self.overrides(id, Some(status), &BTreeMap::new()).is_none().then_some(kind)
    }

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

pub use comparison::{Comparison, Difference, ProgramDigests, Registration, Settings};
