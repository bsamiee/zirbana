use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use serde::{Deserialize, Serialize};

use super::{DuplicateSetting, Extension, InstallationError, Setting, WorkerConflict};
use crate::catalog::{Member, Pin, Service};
use crate::error::grouped;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
pub enum DatabaseWorker {
    #[display("pg_cron")]
    Cron,
    #[display("pg_net")]
    Net,
}

#[derive(Debug, Clone, Copy)]
pub enum Retained<'cluster> {
    Unknown,
    Recorded(&'cluster Installation),
}

impl<'cluster> From<Option<&'cluster Installation>> for Retained<'cluster> {
    fn from(previous: Option<&'cluster Installation>) -> Self { previous.map_or(Self::Unknown, Self::Recorded) }
}

impl DatabaseWorker {
    #[must_use]
    pub const fn database_setting(self) -> &'static str {
        match self {
            Self::Cron => "cron.database_name",
            Self::Net => "pg_net.database_name",
        }
    }
}

#[derive(Clone, Copy)]
enum ExtensionRequirement {
    Installed,
    Spatial,
    Preload,
    Worker(DatabaseWorker),
}

impl From<&str> for ExtensionRequirement {
    fn from(name: &str) -> Self {
        match name {
            "pg_cron" => Self::Worker(DatabaseWorker::Cron),
            "pg_net" => Self::Worker(DatabaseWorker::Net),
            "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" | "pointcloud" | "pointcloud_postgis" | "pgrouting" | "h3" | "h3_postgis" => Self::Spatial,
            "timescaledb" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pg_ivm" | "pg_squeeze" | "pgactive" | "pgaudit" | "vchord" => Self::Preload,
            _ => Self::Installed,
        }
    }
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Installation {
    spatial: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    libraries: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    databases: BTreeMap<String, String>,
}

impl Installation {
    pub fn requested<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Self, InstallationError> {
        let requests = requests.into_iter().flat_map(|(database, extensions)| extensions.iter().map(move |extension| (extension.name(), [database])));
        let requested = grouped::<_, _, BTreeSet<_>>(requests);
        let requirements = requested.iter().map(|(&name, databases)| (name, ExtensionRequirement::from(name), databases));
        let spatial = requirements.clone().any(|(_, requirement, _)| matches!(requirement, ExtensionRequirement::Spatial));
        let libraries =
            requirements.clone().filter(|(_, requirement, _)| matches!(requirement, ExtensionRequirement::Preload | ExtensionRequirement::Worker(_))).map(|(name, _, _)| name.to_owned()).collect();
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = requirements
            .filter_map(|(_, requirement, databases)| {
                let ExtensionRequirement::Worker(worker) = requirement else { return None };
                let mut databases = databases.iter();
                let first = *databases.next()?;
                Some(match databases.next() {
                    None => Ok((worker.database_setting().to_owned(), first.to_owned())),
                    Some(second) => {
                        let mut owners = NEBTreeSet::new(first.to_owned());
                        owners.extend(core::iter::once(second).chain(databases).map(|database| (*database).to_owned()));
                        Err(WorkerConflict { worker, databases: owners })
                    }
                })
            })
            .partition_result();
        NEVec::try_from_vec(conflicts).map_or(Ok(Self { spatial, libraries, databases }), |conflicts| Err(InstallationError::WorkerOwners(conflicts)))
    }

    #[must_use]
    pub const fn dedicated(&self) -> bool { !self.databases.is_empty() }

    pub fn preserving(mut self, previous: Retained<'_>) -> Result<Self, InstallationError> {
        let previous = match previous {
            Retained::Recorded(previous) => Some(previous),
            Retained::Unknown => None,
        };
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        previous.into_iter().flat_map(|installed| &installed.databases).try_for_each(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested == owner).ok_or_else(|| InstallationError::RetainedOwner { setting: key.clone(), owner: owner.clone(), requested: requested.clone() })
        })?;
        Ok(self)
    }

    #[must_use]
    pub fn image(&self) -> Pin { if self.spatial { Pin::published("postgres_spatial") } else { Member::Postgres.pin() }.clone() }

    #[must_use]
    pub const fn worker_restart_settings() -> &'static [&'static str] { const { &[DatabaseWorker::Net.database_setting(), "pg_net.username"] } }

    pub fn parameters(&self, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, InstallationError> {
        let (mut values, mut problems) = configuration(settings);
        problems.extend(self.databases.iter().filter_map(|(key, database)| {
            values.get(key).filter(|configured| *configured != database).map(|configured| InstallationError::ConfiguredOwner {
                setting: key.clone(),
                configured: configured.clone(),
                owner: database.clone(),
            })
        }));
        let active = self.libraries.contains("pgactive");
        let squeeze = self.libraries.contains("pg_squeeze");
        problems.extend(
            [
                (active && values.get("wal_level").is_some_and(|wal| !wal.eq_ignore_ascii_case("logical"))).then_some(InstallationError::ActiveWal),
                (active && values.get("track_commit_timestamp").is_some_and(|enabled| !matches!(enabled.to_ascii_lowercase().as_str(), "true" | "on" | "1" | "yes")))
                    .then_some(InstallationError::CommitTimestamp),
                (squeeze && !active && values.get("wal_level").is_some_and(|wal| wal.eq_ignore_ascii_case("minimal"))).then_some(InstallationError::SqueezeWal),
            ]
            .into_iter()
            .flatten(),
        );
        NEVec::try_from_vec(problems).map_or(Ok(()), |problems| Err(InstallationError::Parameters(Box::new(problems))))?;
        self.databases.iter().for_each(|(key, database)| {
            values.entry(key.clone()).or_insert_with(|| database.clone());
        });
        active.then(|| {
            values.entry("wal_level".to_owned()).or_insert_with(|| "logical".to_owned());
            values.entry("track_commit_timestamp".to_owned()).or_insert_with(|| "on".to_owned());
        });
        (active || squeeze).then(|| {
            let output = values.entry("output_plugin_libraries".to_owned()).or_insert_with(|| "pgoutput, test_decoding".to_owned());
            extend_libraries(output, [(active, "pgactive"), (squeeze, "pg_squeeze")].into_iter().filter_map(|(required, library)| required.then_some(library)));
        });
        if !self.libraries.is_empty() {
            let preload = values.entry("shared_preload_libraries".to_owned()).or_default();
            extend_libraries(preload, self.libraries.iter().map(String::as_str));
        }
        Ok(values)
    }

    pub fn configure(&self, service: &mut Service, settings: &BTreeMap<String, Setting>) -> Result<(), InstallationError> {
        let arguments = self.parameters(settings)?;
        service.command.extend(arguments.into_iter().flat_map(|(name, value)| ["-c".to_owned(), format!("{name}={value}")]));
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn configuration(settings: &BTreeMap<String, Setting>) -> (BTreeMap<String, String>, Vec<InstallationError>) {
    const OWNED: &[&str] =
        &["port", "listen_addresses", "unix_socket_directories", "data_directory", "config_file", "hba_file", "ident_file", "include", "include_if_exists", "include_dir", "zirbana.revision"];
    let (values, duplicates): (BTreeMap<_, _>, Vec<_>) = settings
        .iter()
        .map(|(key, value)| (key.to_ascii_lowercase(), value))
        .sorted_by(|(left, _), (right, _)| left.cmp(right))
        .chunk_by(|(key, _)| key.clone())
        .into_iter()
        .map(|(key, mut values)| match (values.next(), values.next()) {
            (Some((_, value)), None) => Ok((key, value.to_string())),
            _ => Err(InstallationError::DuplicateSetting(DuplicateSetting(key))),
        })
        .partition_result();
    let malformed = settings
        .iter()
        .filter(|(key, value)| {
            matches!(value, Setting::Text(text) if text.contains('\0'))
                || key.split('.').any(|segment| !segment.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') || !segment.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'))
        })
        .map(|(key, _)| key.clone());
    let reserved = settings.keys().filter(|key| OWNED.contains(&key.to_ascii_lowercase().as_str())).cloned();
    let problems = duplicates
        .into_iter()
        .chain(NEVec::try_from_vec(malformed.collect()).map(InstallationError::InvalidEntries))
        .chain(NEVec::try_from_vec(reserved.collect()).map(InstallationError::OwnedEntries))
        .collect();
    (values, problems)
}

fn extend_libraries<'name>(value: &mut String, required: impl Iterator<Item = &'name str>) {
    let mut quoted = false;
    let explicit = value
        .split(|character| {
            quoted ^= character == '"';
            character == ',' && !quoted
        })
        .map(|name| {
            let name = name.trim_ascii();
            name.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(name)
        })
        .collect::<BTreeSet<_>>();
    let additional = required.filter(|name| !explicit.contains(name)).join(",");
    if !additional.is_empty() {
        if value.trim_ascii().is_empty() {
            value.clear();
        } else {
            value.push(',');
        }
        value.push_str(&additional);
    }
}
