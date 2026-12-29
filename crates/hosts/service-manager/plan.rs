use core::{fmt::Display, iter};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::{Either, EitherOrBoth, Itertools};
use nonempty_collections::NEVec;
use petgraph::{algo::tarjan_scc, graphmap::DiGraphMap};
use sha2::{Digest, Sha256};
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
    #[display("interrupted change")]
    Interrupted,
    #[display("{_0}")]
    Setting(String),
    #[display("variable {_0}")]
    Variable(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub fields: BTreeMap<String, Vec<String>>,
    pub variables: BTreeMap<String, [u8; 32]>,
}

impl Settings {
    fn read(owned: &BTreeMap<PathBuf, FileKind>, files: &BTreeMap<PathBuf, Entry>) -> Result<Self, ServiceError> {
        let rows = owned.iter().filter_map(|(path, kind)| match files.get(path)? {
            Entry::File(bytes) => Some(settings(*kind, bytes)),
            Entry::Link(_) => None,
        });
        let entries = rows.process_results(|decoded| grouped::<_, _, Vec<_>>(decoded.flatten()))?;
        let (fields, variables) = entries
            .into_iter()
            .filter_map(|(difference, values)| match difference {
                Difference::Setting(name) => Some(Either::Left((name, values))),
                Difference::Variable(name) => {
                    let digest = values.into_iter().fold(Sha256::new(), |digest, value| digest.chain_update((value.len() as u64).to_be_bytes()).chain_update(value));
                    Some(Either::Right((name, digest.finalize().0)))
                }
                Difference::Program | Difference::Process | Difference::Enablement | Difference::Loaded | Difference::Interrupted => None,
            })
            .partition_map(core::convert::identity);
        Ok(Self { fields, variables })
    }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    // --- [COMPARISON]

    pub fn settings(&self, service: &Service) -> Result<Settings, ServiceError> { Settings::read(&self.owned_paths(&service.id), &self.files(service)?) }

    pub fn compare(&self, service: &Service, observation: &Observation) -> Result<Comparison, ServiceError> {
        let Observation { files: held, services, digests, offline, .. } = observation;
        let (id, wanted, status) = (&service.id, self.files(service)?, services.get(&service.id));
        let owned = self.owned_paths(id);
        let (stated, found) = (Settings::read(&owned, &wanted)?, Settings::read(&owned, held)?);
        let program = PathBuf::from(self.program_path(service)?);
        let is_copied = service.upload.as_ref().is_none_or(|source| digests.get(source).is_some_and(|sent| digests.get(&program) == Some(sent)));
        let is_running = offline.contains(&id.scope)
            || match service.start {
                _ if service.stopped => !status.is_some_and(ServiceStatus::needs_stop),
                Start::Manual => true,
                Start::Boot | Start::Login => status.is_some_and(|status| is_loaded(service, status)),
            };
        let reported = status.and_then(|status| status.enabled);
        let unit = self.unit_path(id, service.start);
        let mut links = owned.iter().filter(|(_, kind)| **kind == FileKind::Link).filter_map(|(path, _)| Some((path, held.get(path)?)));
        let enabled = match (self.manager, service.start) {
            (Manager::Launchd, _) => reported,
            (Manager::Systemd, Start::Manual) => Some(reported == Some(true) || links.next().is_some()),
            (Manager::Systemd, Start::Boot | Start::Login) => {
                let timer = owned.iter().find_map(|(path, kind)| (*kind == FileKind::Timer && held.contains_key(path)).then_some(path));
                let activated = timer.unwrap_or(&unit);
                let linked = matches!(links.exactly_one(), Ok((path, Entry::Link(target))) if target == activated && path.file_name() == activated.file_name());
                Some(reported != Some(false) && linked)
            }
        };
        let native = [
            (!is_copied).then_some(Difference::Program),
            (!is_running).then_some(Difference::Process),
            enabled.is_some_and(|active| active == (service.start == Start::Manual)).then_some(Difference::Enablement),
            status.is_some_and(|status| status.needs_reload).then_some(Difference::Loaded),
            held.contains_key(&self.state_path(id, "journal")).then_some(Difference::Interrupted),
        ];
        let settings = paired(stated.fields, found.fields);
        let variables = paired(stated.variables, found.variables);
        let fields = settings.iter().filter(|(_, [declared, live])| declared != live).map(|(name, _)| Difference::Setting(name.clone()));
        let environment = variables.iter().filter(|(_, [declared, live])| declared != live).map(|(name, _)| Difference::Variable(name.clone()));
        Ok(Comparison {
            status: status.cloned(),
            enabled,
            program: digests.get(&program).copied(),
            is_installed: held.contains_key(&unit),
            differences: native.into_iter().flatten().chain(fields).chain(environment).collect(),
            settings,
            variables,
        })
    }

    // --- [CHANGES]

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
        let overrides = |id: &ServiceId| Self::overrides(&self.owned_paths(id), observation.services.get(id), &observation.files);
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
            selected: None,
            after: services.iter().map(|service| (service.id.name.clone(), service.after.clone())).collect(),
            stages: stages.into_values().map(|stage| stage.into_iter().sorted_by(|left, right| left.service.name.cmp(&right.service.name)).collect()).collect(),
            interrupted: observation.files.keys().filter_map(|path| self.owned_file(prefix, path)).filter(|(_, kind)| *kind == FileKind::Journal).map(|(id, _)| id).collect(),
        })
    }

    fn converge(&self, service: &Service, files: BTreeMap<PathBuf, Entry>, held: &BTreeMap<&PathBuf, &Entry>, Observation { services, digests, offline, .. }: &Observation) -> Change {
        let Service { id, start, readiness, .. } = service;
        let kinds = self.owned_paths(id);
        let is_setting = |path: &Path| matches!(kinds.get(path), Some(FileKind::Plist | FileKind::Service | FileKind::Timer | FileKind::Env));
        let is_newly_scheduled = kinds.iter().any(|(path, kind)| *kind == FileKind::Timer && files.contains_key(path) && !held.contains_key(path));
        let stray = held.keys().copied().filter(|path| is_setting(path) && (is_newly_scheduled || !files.contains_key(*path))).cloned();
        let is_superseded = !self.uploaded(id, held.values().copied()).is_subset(&self.uploaded(id, files.values()));
        let removed = stray.chain(is_superseded.then(|| self.program_directory(id))).collect();
        let upload = self
            .upload_paths(service)
            .filter(|(copy, source)| is_superseded || digests.get(*source).is_none_or(|stated| digests.get(copy) != Some(stated)))
            .map(|(copy, source)| (copy, source.clone()));

        let status = services.get(id);
        let running = (!service.stopped && !offline.contains(&id.scope)).then(|| status.is_some_and(|status| is_loaded(service, status)));
        let differs = |settings| iter::chain(held.keys().copied(), files.keys()).any(|path| is_setting(path) == settings && held.get(path).copied() != files.get(path));
        let modified = upload.is_some() || status.is_some_and(|status| status.needs_reload) || differs(true);
        let adjusted = status.and_then(|status| status.enabled).is_some_and(|enabled| enabled == (*start == Start::Manual)) || differs(false);
        let stop = service.stopped && status.is_some_and(ServiceStatus::needs_stop);
        let action = match (running, start) {
            (Some(true), _) if modified => Action::Restart(files),
            (Some(loaded), Start::Boot | Start::Login) if !loaded || adjusted => Action::Start(files),
            _ if stop || modified || adjusted => Action::Install(files),
            _ => Action::Unchanged,
        };
        let awaited = readiness
            .as_ref()
            .filter(|readiness| matches!((&action, readiness), (Action::Start(_) | Action::Restart(_), Readiness::Check { runner, .. }) if self.manager == Manager::Launchd || runner.is_empty()));
        Change { service: id.clone(), action, removed, upload, readiness: awaited.cloned().map(Box::new), stop }
    }

    fn unsupported_settings(&self, prefix: &str, service: &Service, named: &BTreeMap<&str, &ServiceId>, observation: &Observation) -> Vec<ServiceError> {
        let Service { id, environment, working_directory, user, limits: Limits { memory, cpus, files }, logs, after, schedule, restart, attempts, readiness, stop: Stop { signal, .. }, .. } = service;
        let counted = match attempts {
            Attempts::Count(count) => Some(count),
            Attempts::Unlimited => None,
        };
        let unsupported = |field, value: &dyn Display| (!self.manager.honors(id.scope, field)).then(|| (field, value.to_string()));
        let dishonored = [
            user.as_ref().and_then(|name| unsupported(Field::User, name)),
            memory.and_then(|bytes| unsupported(Field::Memory, &bytes)),
            cpus.and_then(|count| unsupported(Field::Cpus, &count)),
            files.and_then(|limit| unsupported(Field::OpenFiles, &limit)),
            logs.as_ref().and_then(|logs| unsupported(Field::Logs, &logs.max_size)),
            after.first().and_then(|_| unsupported(Field::After, &after.iter().format(", "))),
            counted.and_then(|count| unsupported(Field::Attempts, count)),
            readiness.as_ref().filter(|ready| matches!(ready, Readiness::Notify { .. })).and_then(|_| unsupported(Field::Notify, &"notify")),
            signal.filter(|signal| *signal != Signal::Term).and_then(|signal| unsupported(Field::StopSignal, &format_args!("SIG{signal}"))),
        ];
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
        let found = iter::chain(dishonored, conflicting).flatten().chain(variables.map(|found| (Field::Environment, found)));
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

fn paired<T>(declared: BTreeMap<String, T>, observed: BTreeMap<String, T>) -> BTreeMap<String, [Option<T>; 2]> {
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

fn settings(kind: FileKind, bytes: &[u8]) -> Result<Vec<(Difference, [String; 1])>, ServiceError> {
    Ok(match kind {
        FileKind::Env => assignments(bytes)?.into_iter().map(|(name, value)| (Difference::Variable(name), [value])).collect(),
        FileKind::Logs => vec![(Difference::Setting("logs".to_owned()), [String::from_utf8_lossy(bytes).into_owned()])],
        FileKind::Plist => launchd::decode_settings(bytes)?,
        FileKind::Link | FileKind::Journal | FileKind::Programs => Vec::new(),
        FileKind::Service | FileKind::Timer => {
            let body = String::from_utf8_lossy(bytes);
            let lines = body.lines().map(|line| line.trim_start_matches('\u{feff}')).filter(|line| !line.trim_start().starts_with(['#', ';'])).map(Cow::Borrowed);
            let directives = lines.coalesce(|line, next| match line.strip_suffix('\\') {
                Some(prefix) if prefix.bytes().rev().take_while(|&byte| byte == b'\\').count().is_multiple_of(2) => Ok(Cow::Owned(format!("{prefix} {next}"))),
                _ => Err((line, next)),
            });
            directives
                .scan(Cow::Borrowed(""), |section, line| {
                    let header = line.trim();
                    if header.starts_with('[') && header.ends_with(']') {
                        *section = line;
                        return Some(None);
                    }
                    Some(line.split_once('=').map(|(name, value)| {
                        let field = match name.trim() {
                            "Environment" => Difference::Variable("Environment=".to_owned()),
                            name => Difference::Setting(name.to_owned()),
                        };
                        (field, [format!("{} {value}", section.trim())])
                    }))
                })
                .flatten()
                .collect()
        }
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
