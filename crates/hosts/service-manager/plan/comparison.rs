use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use itertools::{Either, Itertools};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zirbana_machine::files::{Content, Node, assignments};

use crate::collections::grouped;
use crate::errors::ServiceError;
use crate::files::{self, FileChange};
use crate::launchd;
use crate::manager::ServiceManager;
use crate::observation::Observation;
use crate::service::{FileKind, Service};
use crate::status::ServiceStatus;
use crate::supervision::{Manager, Start};
use crate::units::Directive;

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

impl Settings {
    fn differences<'units>(&'units self, other: &'units Self) -> impl Iterator<Item = Difference> {
        iter::chain(unequal(&self.fields, &other.fields).map(Difference::Setting), unequal(&self.variables, &other.variables).map(Difference::Variable))
    }
}

impl FromIterator<(Difference, String)> for Settings {
    fn from_iter<Entries: IntoIterator<Item = (Difference, String)>>(entries: Entries) -> Self {
        let (fields, variables): (Vec<_>, Vec<_>) = entries.into_iter().partition_map(|(name, value)| match name {
            Difference::Variable(name) => Either::Right((name, [value])),
            field => Either::Left((field.to_string(), [value])),
        });
        Self { fields: grouped(fields), variables: grouped::<_, _, Vec<_>>(variables).into_iter().map(|(name, values)| (name, digest(values))).collect() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub status: Option<ServiceStatus>,
    pub enabled: Option<bool>,
    pub is_installed: bool,
    pub upload: Option<[u8; 32]>,
    pub program: Option<[u8; 32]>,
    pub declared: Settings,
    pub installed: Settings,
    pub differences: BTreeSet<Difference>,
}

impl Comparison {
    pub(super) fn new(manager: &ServiceManager, service: &Service, units: &BTreeMap<PathBuf, Content>, files: &BTreeMap<PathBuf, FileChange>, observation: &Observation) -> Result<Self, ServiceError> {
        let Service { id, start, .. } = service;
        let (owned, status) = (manager.owned_paths(id), observation.status(id));
        let (copy, source) = manager.upload_paths(service).unzip();
        let upload = source.and_then(|source| observation.sources.get(source).copied());
        let program = copy.and_then(|copy| if let Node::File(file) = observation.program_files.get(&copy)? { Some(file.content) } else { None });
        let is_as_declared = |status: &ServiceStatus| match start {
            Some(Start::Automatic) => service.is_loaded(status),
            Some(Start::Manual) => true,
            None => !status.needs_stop(),
        };
        let enabled = enablement(manager.manager, *start, &owned, status.as_ref(), &observation.files);
        let conditions = [
            (service.upload.is_none() || upload.is_some() && upload == program, Difference::Program),
            (status.as_ref().is_none_or(is_as_declared), Difference::Process),
            (enabled.is_none_or(|enabled| enabled == (*start == Some(Start::Automatic))), Difference::Enablement),
            (!status.as_ref().is_some_and(|status| status.needs_reload), Difference::Loaded),
            (!observation.files.contains_key(&manager.journal_path(id)), Difference::Interrupted),
        ];

        let (installed, unreadable): (Vec<_>, BTreeSet<_>) = read(&owned, &observation.files).partition_map(|(path, settings)| settings.map_or(Either::Right(path), Either::Left));
        let declared = read(&owned, units).filter(|(path, _)| !unreadable.contains(path)).map(|(_, settings)| settings).flatten_ok().collect::<Result<Settings, _>>()?;
        let installed = installed.into_iter().flatten().collect::<Settings>();

        let unmet = conditions.into_iter().filter(|(is_met, _)| !is_met).map(|(_, difference)| difference);
        let changing = files.iter().filter(|(_, change)| change.needs.is_some()).map(|(path, _)| Difference::File(path.clone()));
        let differences = unmet.chain(declared.differences(&installed)).chain(changing).chain(unreadable.into_iter().cloned().map(Difference::Unreadable)).collect();
        let is_installed = observation.files.contains_key(&manager.unit_path(id, *start));
        Ok(Self { status, enabled, is_installed, upload, program, declared, installed, differences })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceManager {
    pub fn settings(&self, service: &Service) -> Result<Settings, ServiceError> { read(&self.owned_paths(&service.id), &self.files(service)?).map(|(_, settings)| settings).flatten_ok().collect() }
}

fn enablement(manager: Manager, start: Option<Start>, owned: &BTreeMap<PathBuf, FileKind>, status: Option<&ServiceStatus>, files: &BTreeMap<PathBuf, Content>) -> Option<bool> {
    let reported = status.and_then(|status| status.enabled);
    let mut links = owned.iter().filter(|(_, kind)| **kind == FileKind::Link).filter_map(|(path, _)| Some((path, files.get(path)?)));
    match (manager, start) {
        (Manager::Launchd, _) => reported,
        (Manager::Systemd, Some(Start::Manual) | None) => Some(reported == Some(true) || links.next().is_some()),
        (Manager::Systemd, Some(Start::Automatic)) => {
            let activated = owned.iter().filter(|(path, kind)| matches!(kind, FileKind::Service | FileKind::Timer) && files.contains_key(*path)).map(|(path, _)| path).next_back();
            let is_linked = matches!(links.exactly_one(), Ok((path, Content::Link(target))) if Some(target) == activated && path.file_name() == target.file_name());
            Some(reported != Some(false) && is_linked)
        }
    }
}

fn read<'units>(owned: &'units BTreeMap<PathBuf, FileKind>, files: &'units BTreeMap<PathBuf, Content>) -> impl Iterator<Item = (&'units PathBuf, Result<Vec<(Difference, String)>, ServiceError>)> {
    owned.iter().filter_map(|(path, kind)| Some((path, decode(*kind, files.get(path)?.bytes()?))))
}

fn decode(kind: FileKind, bytes: &[u8]) -> Result<Vec<(Difference, String)>, ServiceError> {
    Ok(match kind {
        FileKind::Env => assignments(bytes)?.into_iter().map(|(name, value)| (Difference::Variable(name), value)).collect(),
        FileKind::Logs => vec![(Difference::Setting(LOGS.to_owned()), String::from_utf8_lossy(bytes).into_owned())],
        FileKind::Plist => {
            let entries = |(key, value): (String, Value)| match value {
                Value::Object(variables) if key == "EnvironmentVariables" => variables.into_iter().map(|(name, value)| (Difference::Variable(name), value.to_string())).collect(),
                setting => vec![(Difference::Setting(key), setting.to_string())],
            };
            launchd::decode::<BTreeMap<_, _>>(bytes)?.into_iter().flat_map(entries).collect()
        }
        FileKind::Record => files::decode(bytes).map(|_| Vec::new()).map_err(io::Error::from)?,
        FileKind::Link | FileKind::Journal | FileKind::Programs => Vec::new(),
        FileKind::Service | FileKind::Timer => {
            let named = |name: String| if name == "Environment" { Difference::Variable(format!("{name}=")) } else { Difference::Setting(name) };
            Directive::read(&String::from_utf8_lossy(bytes)).into_iter().map(|Directive { section, name, value }| (named(name), format!("[{section}] {value}"))).collect()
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
