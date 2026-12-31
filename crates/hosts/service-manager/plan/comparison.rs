use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use itertools::{Either, Itertools};
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, assignments};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::{self, FileChange};
use crate::launchd::{self, PropertyList};
use crate::manager::ServiceManager;
use crate::observation::Observation;
use crate::service::{Activation, FileKind, Service};
use crate::status::ServiceStatus;
use crate::supervision::Manager;
use crate::units::{Directive, UnitFile};

// --- [VALUES] --------------------------------------------------------------------------

const LOGS: &str = "logs";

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
    pub(super) fn is_read_at_start(&self) -> bool {
        match self {
            Self::Program | Self::Loaded | Self::Variable(_) | Self::Unreadable(_) => true,
            Self::Setting(name) => ![LOGS, "ExecReload", "TimeoutStartSec"].contains(&name.as_str()),
            Self::Process | Self::Enablement | Self::Interrupted | Self::File(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub fields: BTreeMap<String, Vec<String>>,
    pub variables: BTreeMap<String, [u8; 32]>,
}

impl FromIterator<Decoded> for Settings {
    fn from_iter<Files: IntoIterator<Item = Decoded>>(files: Files) -> Self {
        let (fields, variables): (Vec<_>, Vec<_>) = files.into_iter().map(|Decoded { fields, variables }| (fields, variables)).unzip();
        let listed = |settings: Vec<Vec<(String, String)>>| grouped::<_, _, Vec<_>>(settings.into_iter().flatten().map(|(name, value)| (name, [value])));
        Self { fields: listed(fields), variables: listed(variables).into_iter().map(|(name, values)| (name, digest(values))).collect() }
    }
}

impl Settings {
    fn differences<'units>(&'units self, other: &'units Self) -> impl Iterator<Item = Difference> {
        iter::chain(unequal(&self.fields, &other.fields).map(Difference::Setting), unequal(&self.variables, &other.variables).map(Difference::Variable))
    }
}

#[derive(Default)]
struct Decoded {
    fields: Vec<(String, String)>,
    variables: Vec<(String, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgramDigests {
    pub source: Option<[u8; 32]>,
    pub installed: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub status: Option<ServiceStatus>,
    pub enabled: Option<bool>,
    pub is_installed: bool,
    pub program: ProgramDigests,
    pub declared: Settings,
    pub installed: Settings,
    pub differences: BTreeSet<Difference>,
}

impl Comparison {
    pub(super) fn new(manager: &ServiceManager, service: &Service, units: &BTreeMap<PathBuf, Content>, files: &BTreeMap<PathBuf, FileChange>, observation: &Observation) -> Result<Self, ServiceError> {
        let Service { id, start, upload, .. } = service;
        let (owned, status) = (manager.owned_paths(id), observation.status(id));
        let (installed, source) = manager.upload_paths(service).unzip();
        let program = ProgramDigests { source: source.and_then(|source| observation.sources.get(source).copied()), installed: installed.and_then(|copy| observation.programs.get(&copy).copied()) };
        let is_as_declared = |status: &ServiceStatus| match start {
            Activation::Automatic => service.is_loaded(status),
            Activation::OnRequest => true,
            Activation::Stopped => !status.needs_stop(),
        };
        let enabled = enablement(manager, service, &owned, status.as_ref(), &observation.files);
        let conditions = [
            (upload.is_none() || program.source.is_some() && program.source == program.installed, Difference::Program),
            (status.as_ref().is_none_or(is_as_declared), Difference::Process),
            (enabled.is_none_or(|enabled| enabled == (*start == Activation::Automatic)), Difference::Enablement),
            (!status.as_ref().is_some_and(|status| status.needs_reload), Difference::Loaded),
            (!observation.files.contains_key(&manager.journal_path(id)), Difference::Interrupted),
        ];

        let (installed, unreadable): (Vec<_>, BTreeSet<_>) = read(&owned, &observation.files).partition_map(|(path, settings)| settings.map_or(Either::Right(path), Either::Left));
        let declared = read(&owned, units).filter(|(path, _)| !unreadable.contains(path)).map(|(_, settings)| settings).collect::<Result<Settings, _>>()?;
        let installed = installed.into_iter().collect::<Settings>();

        let unmet = conditions.into_iter().filter(|(is_met, _)| !is_met).map(|(_, difference)| difference);
        let changing = files.iter().filter(|(_, change)| change.needs.is_some()).map(|(path, _)| Difference::File(path.clone()));
        let differences = unmet.chain(declared.differences(&installed)).chain(changing).chain(unreadable.into_iter().cloned().map(Difference::Unreadable)).collect();
        let is_installed = observation.files.contains_key(&manager.unit_path(id, *start));
        Ok(Self { status, enabled, is_installed, program, declared, installed, differences })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn settings(&self, service: &Service) -> Result<Settings, ServiceError> { read(&self.owned_paths(&service.id), &self.files(service)?).map(|(_, settings)| settings).collect() }
}

fn enablement(manager: &ServiceManager, Service { id, start, .. }: &Service, owned: &BTreeMap<PathBuf, FileKind>, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Content>) -> Option<bool> {
    let reported = status.and_then(|status| status.enabled);
    let mut links = owned.iter().filter(|(_, kind)| **kind == FileKind::Link).filter_map(|(path, _)| Some((path, files.get(path)?)));
    match (manager.manager, start) {
        (Manager::Launchd, _) => reported,
        (Manager::Systemd, Activation::OnRequest | Activation::Stopped) => Some(reported == Some(true) || links.next().is_some()),
        (Manager::Systemd, Activation::Automatic) => {
            let unit = manager.unit_path(id, *start);
            let timer = owned.iter().find_map(|(path, kind)| (*kind == FileKind::Timer && files.contains_key(path)).then_some(path));
            let activated = timer.unwrap_or(&unit);
            let is_linked = matches!(links.exactly_one(), Ok((path, Content::Link(target))) if target == activated && path.file_name() == activated.file_name());
            Some(reported != Some(false) && is_linked)
        }
    }
}

// --- [READING]

fn read<'units>(owned: &'units BTreeMap<PathBuf, FileKind>, files: &'units BTreeMap<PathBuf, Content>) -> impl Iterator<Item = (&'units PathBuf, Result<Decoded, ServiceError>)> {
    owned.iter().filter_map(|(path, kind)| Some((path, decode(*kind, files.get(path)?.bytes()?))))
}

fn decode(kind: FileKind, bytes: &[u8]) -> Result<Decoded, ServiceError> {
    Ok(match kind {
        FileKind::Env => Decoded { variables: assignments(bytes)?.into_iter().collect(), ..Decoded::default() },
        FileKind::Logs => Decoded { fields: vec![(LOGS.to_owned(), String::from_utf8_lossy(bytes).into_owned())], ..Decoded::default() },
        FileKind::Plist => {
            let PropertyList { variables, keys } = launchd::decode(bytes)?;
            Decoded { fields: keys.into_iter().map(|(key, value)| (key, value.to_string())).collect(), variables: variables.into_iter().collect() }
        }
        FileKind::Record => files::decode(bytes).map(|_| Decoded::default()).map_err(io::Error::from)?,
        FileKind::Link | FileKind::Journal | FileKind::Programs => Decoded::default(),
        FileKind::Service | FileKind::Timer => {
            let UnitFile(directives) = UnitFile::from(&*String::from_utf8_lossy(bytes));
            let (variables, fields) = directives.into_iter().partition_map(|Directive { section, name, value }| {
                let value = format!("[{section}] {value}");
                if name == "Environment" { Either::Left((format!("{name}="), value)) } else { Either::Right((name, value)) }
            });
            Decoded { fields, variables }
        }
    })
}

fn unequal<'units, Value: PartialEq>(one: &'units BTreeMap<String, Value>, other: &'units BTreeMap<String, Value>) -> impl Iterator<Item = String> {
    let names = iter::chain(one.keys(), other.keys()).collect::<BTreeSet<_>>();
    names.into_iter().filter(move |name| one.get(*name) != other.get(*name)).cloned()
}

fn digest(values: Vec<String>) -> [u8; 32] {
    let framed = values.into_iter().fold(Sha256::new(), |digest, value| digest.chain_update((value.len() as u64).to_be_bytes()).chain_update(value));
    framed.finalize().0
}
