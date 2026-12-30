use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};

use itertools::{Either, EitherOrBoth, Itertools};
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Entry, assignments};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::{FileChange, decode};
use crate::manager::ServiceManager;
use crate::observation::Observation;
use crate::service::{Activation, FileKind, Service, ServiceId};
use crate::status::{ActiveState, ProcessState, ServiceStatus};
use crate::units::{Directive, UnitFile};
use crate::{launchd, supervision::Manager};

// --- [TYPES] ---------------------------------------------------------------------------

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Impact {
    None,
    Install,
    Restart,
}

impl Difference {
    fn from_directive(name: String) -> Self {
        match name.as_str() {
            "Environment" => Self::Variable("Environment=".to_owned()),
            "ExecReload" => Self::Reload,
            "TimeoutStartSec" => Self::StartLimit,
            _ => Self::Setting(name),
        }
    }

    pub(super) const fn impact(&self) -> Impact {
        match self {
            Self::Program | Self::Loaded | Self::Setting(_) | Self::Variable(_) | Self::Unreadable(_) => Impact::Restart,
            Self::Enablement | Self::Logs | Self::Reload | Self::StartLimit => Impact::Install,
            Self::Process | Self::Interrupted | Self::File(_) => Impact::None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub fields: BTreeMap<String, Vec<String>>,
    pub variables: BTreeMap<String, [u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Registration {
    Unknown,
    Absent,
    Loaded(Box<ServiceStatus>),
}

impl Registration {
    fn new(id: &ServiceId, observation: &Observation) -> Self {
        match observation.services.get(id) {
            _ if observation.offline.contains(&id.scope) => Self::Unknown,
            Some(status) => Self::Loaded(Box::new(status.clone())),
            None => Self::Absent,
        }
    }

    #[must_use]
    pub const fn status(&self) -> Option<&ServiceStatus> {
        match self {
            Self::Loaded(status) => Some(status),
            Self::Unknown | Self::Absent => None,
        }
    }

    pub(super) fn activity(&self, Service { start, trigger, .. }: &Service) -> Activity {
        let status = match self {
            Self::Unknown => return Activity::Unknown,
            Self::Absent => return Activity::Idle,
            Self::Loaded(status) => status,
        };
        let is_loaded = match status.active {
            _ if trigger.schedule().is_some() => status.is_active(),
            Some(ActiveState::Inactive | ActiveState::Failed | ActiveState::Deactivating) => status.finished && *start == Activation::Automatic,
            Some(ActiveState::Active | ActiveState::Activating | ActiveState::Reloading | ActiveState::Other) | None => status.is_active() || status.process != ProcessState::NotLoaded,
        };
        match status.process {
            _ if !is_loaded => Activity::Idle,
            ProcessState::Running { .. } if trigger.schedule().is_none() => Activity::Running,
            ProcessState::Running { .. } | ProcessState::NotLoaded | ProcessState::Ended(_) => Activity::Loaded,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Activity {
    Unknown,
    Idle,
    Loaded,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramDigests {
    pub source: Option<[u8; 32]>,
    pub installed: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub registration: Registration,
    pub enabled: Option<bool>,
    pub is_installed: bool,
    pub program: ProgramDigests,
    pub settings: BTreeMap<String, EitherOrBoth<Vec<String>>>,
    pub variables: BTreeMap<String, EitherOrBoth<[u8; 32]>>,
    pub differences: BTreeSet<Difference>,
}

impl Comparison {
    pub(super) fn new(manager: &ServiceManager, service: &Service, units: &BTreeMap<PathBuf, Entry>, files: &BTreeMap<PathBuf, FileChange>, observation: &Observation) -> Result<Self, ServiceError> {
        let Service { id, start, upload, .. } = service;
        let (owned, registration) = (manager.owned_paths(id), Registration::new(id, observation));
        let status = registration.status();
        let digest_at = |path: &Path| observation.digests.get(path).copied();
        let program = ProgramDigests { source: upload.as_deref().and_then(digest_at), installed: digest_at(Path::new(&manager.program_path(service)?)) };
        let is_active = match (registration.activity(service), start) {
            (_, Activation::Stopped) => !status.is_some_and(ServiceStatus::needs_stop),
            (Activity::Unknown, _) | (_, Activation::OnRequest) | (Activity::Loaded | Activity::Running, Activation::Automatic) => true,
            (Activity::Idle, Activation::Automatic) => false,
        };
        let enabled = enablement(manager, service, &owned, status, &observation.files);
        let conditions = [
            (upload.is_none() || program.source.is_some() && program.source == program.installed, Difference::Program),
            (is_active, Difference::Process),
            (enabled.is_none_or(|enabled| enabled == (*start == Activation::Automatic)), Difference::Enablement),
            (!status.is_some_and(|status| status.needs_reload), Difference::Loaded),
            (!observation.files.contains_key(&manager.state_path(id, "journal")), Difference::Interrupted),
        ];

        let is_unreadable = |path: &PathBuf, kind: FileKind| matches!(observation.files.get(path), Some(Entry::File(bytes)) if decoded(kind, bytes).is_err());
        let (unreadable, readable) = owned.iter().map(|(path, kind)| (path.clone(), *kind)).partition::<BTreeMap<_, _>, _>(|(path, kind)| is_unreadable(path, *kind));
        let installed = readings(&readable, &observation.files)?;
        let compared = readings(&readable, units)?.into_iter().merge_join_by(installed, |(name, _), (other, _)| name.cmp(other)).map(|pair| match pair {
            EitherOrBoth::Both((name, declared), (_, installed)) => (name, EitherOrBoth::Both(declared, installed)),
            EitherOrBoth::Left((name, declared)) => (name, EitherOrBoth::Left(declared)),
            EitherOrBoth::Right((name, installed)) => (name, EitherOrBoth::Right(installed)),
        });
        let compared = compared.collect::<BTreeMap<_, _>>();

        let unmet = conditions.into_iter().filter(|(is_met, _)| !is_met).map(|(_, difference)| difference);
        let differing = compared.iter().filter(|(_, pair)| !matches!(pair, EitherOrBoth::Both(declared, installed) if declared == installed)).map(|(name, _)| name.clone());
        let changing = files.iter().filter(|(_, change)| change.needs().is_some()).map(|(path, _)| Difference::File(path.clone()));
        let differences = unmet.chain(differing).chain(changing).chain(unreadable.into_keys().map(Difference::Unreadable)).collect();
        let (settings, variables) = compared.into_iter().partition_map(|(name, pair)| match name {
            Difference::Variable(variable) => Either::Right((variable, pair.map_any(digest, digest))),
            field => Either::Left((field.to_string(), pair)),
        });
        let is_installed = observation.files.contains_key(&manager.unit_path(id, *start));
        Ok(Self { registration, enabled, is_installed, program, settings, variables, differences })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn settings(&self, service: &Service) -> Result<Settings, ServiceError> {
        let (fields, variables) = readings(&self.owned_paths(&service.id), &self.files(service)?)?.into_iter().partition_map(|(name, values)| match name {
            Difference::Variable(variable) => Either::Right((variable, digest(values))),
            field => Either::Left((field.to_string(), values)),
        });
        Ok(Settings { fields, variables })
    }
}

fn enablement(manager: &ServiceManager, Service { id, start, .. }: &Service, owned: &BTreeMap<PathBuf, FileKind>, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Entry>) -> Option<bool> {
    let reported = status.and_then(|status| status.enabled);
    let mut links = owned.iter().filter(|(_, kind)| **kind == FileKind::Link).filter_map(|(path, _)| Some((path, files.get(path)?)));
    match (manager.manager, start) {
        (Manager::Launchd, _) => reported,
        (Manager::Systemd, Activation::OnRequest | Activation::Stopped) => Some(reported == Some(true) || links.next().is_some()),
        (Manager::Systemd, Activation::Automatic) => {
            let unit = manager.unit_path(id, *start);
            let timer = owned.iter().find_map(|(path, kind)| (*kind == FileKind::Timer && files.contains_key(path)).then_some(path));
            let activated = timer.unwrap_or(&unit);
            let is_linked = matches!(links.exactly_one(), Ok((path, Entry::Link(target))) if target == activated && path.file_name() == activated.file_name());
            Some(reported != Some(false) && is_linked)
        }
    }
}

// --- [READING]

fn readings(owned: &BTreeMap<PathBuf, FileKind>, files: &BTreeMap<PathBuf, Entry>) -> Result<BTreeMap<Difference, Vec<String>>, ServiceError> {
    let decoding = owned.iter().filter_map(|(path, kind)| match files.get(path)? {
        Entry::File(bytes) => Some(decoded(*kind, bytes)),
        Entry::Link(_) => None,
    });
    decoding.process_results(|settings| grouped(settings.flatten()))
}

fn decoded(kind: FileKind, bytes: &[u8]) -> Result<Vec<(Difference, [String; 1])>, ServiceError> {
    Ok(match kind {
        FileKind::Env => assignments(bytes)?.into_iter().map(|(name, value)| (Difference::Variable(name), [value])).collect(),
        FileKind::Logs => vec![(Difference::Logs, [String::from_utf8_lossy(bytes).into_owned()])],
        FileKind::Plist => {
            let (variables, keys) = launchd::decode(bytes)?;
            let variables = variables.into_iter().map(|(name, value)| (Difference::Variable(name), [value]));
            variables.chain(keys.into_iter().map(|(key, value)| (Difference::Setting(key), [value.to_string()]))).collect()
        }
        FileKind::Record => decode(bytes).map(|_| Vec::new()).map_err(io::Error::from)?,
        FileKind::Link | FileKind::Journal | FileKind::Programs => Vec::new(),
        FileKind::Service | FileKind::Timer => {
            let UnitFile(directives) = UnitFile::from(&*String::from_utf8_lossy(bytes));
            directives.into_iter().map(|Directive { section, name, value }| (Difference::from_directive(name), [format!("[{section}] {value}")])).collect()
        }
    })
}

fn digest(values: Vec<String>) -> [u8; 32] {
    let framed = values.into_iter().fold(Sha256::new(), |digest, value| digest.chain_update((value.len() as u64).to_be_bytes()).chain_update(value));
    framed.finalize().0
}
