use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use serde::{Deserialize, Serialize};
use strum::VariantArray;

use super::{DuplicateSetting, Extension, Setting, setting_names};
use crate::catalog::{Pin, Service};
use crate::error::grouped;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display, strum::IntoStaticStr, strum::VariantArray)]
#[display(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case", const_into_str)]
pub enum DatabaseWorker {
    PgCron,
    PgNet,
}

impl DatabaseWorker {
    #[must_use]
    pub const fn database_setting(self) -> &'static str {
        match self {
            Self::PgCron => "cron.database_name",
            Self::PgNet => "pg_net.database_name",
        }
    }
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{worker} runs in one database per server, requested by {}", databases.iter().format(", "))]
pub struct WorkerConflict {
    pub worker: DatabaseWorker,
    pub databases: NEBTreeSet<String>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum InstallationError {
    #[error(transparent)]
    DuplicateSetting(#[from] DuplicateSetting),
    #[error("{}", .0.iter().format(", "))]
    WorkerOwners(NEVec<WorkerConflict>),
    #[error("{setting} already belongs to retained database {owner}, but is requested for {requested}")]
    RetainedOwner { setting: String, owner: String, requested: String },
    #[error("invalid PostgreSQL configuration entry {}", .0.iter().format_with(", ", |name, write| write(&format_args!("{name:?}"))))]
    InvalidEntries(NEVec<String>),
    #[error("PostgreSQL service owns {}", .0.iter().format(", "))]
    OwnedEntries(NEVec<String>),
    #[error("{setting} names {configured}, but the extension belongs to {owner}")]
    ConfiguredOwner { setting: String, configured: String, owner: String },
    #[error("pgactive requires wal_level=logical")]
    ActiveWal,
    #[error("pgactive requires track_commit_timestamp=on")]
    CommitTimestamp,
    #[error("pg_squeeze requires wal_level=replica or logical")]
    SqueezeWal,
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
        let spatial = requested
            .keys()
            .any(|name| matches!(*name, "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" | "pointcloud" | "pointcloud_postgis" | "pgrouting" | "h3" | "h3_postgis"));
        let libraries = requested
            .keys()
            .copied()
            .filter(|name| matches!(*name, "pg_cron" | "pg_net" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pg_ivm" | "pg_squeeze" | "pgactive" | "pgaudit" | "vchord"))
            .map(str::to_owned)
            .collect();
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = DatabaseWorker::VARIANTS
            .iter()
            .filter_map(|&worker| {
                let named = requested.get(worker.into_str())?;
                let mut databases = named.iter();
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

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, InstallationError> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        previous.into_iter().flat_map(|installed| &installed.databases).try_for_each(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested == owner).ok_or_else(|| InstallationError::RetainedOwner { setting: key.clone(), owner: owner.clone(), requested: requested.clone() })
        })?;
        Ok(self)
    }

    #[must_use]
    pub const fn image(&self) -> Pin { if self.spatial { const { Pin::published(crate::catalog::IMAGES.postgres_spatial).unwrap() } } else { const { Pin::published(crate::catalog::IMAGES.postgres).unwrap() } } }

    #[must_use]
    pub const fn worker_restart_settings() -> &'static [&'static str] { const { &[DatabaseWorker::PgNet.database_setting(), "pg_net.username"] } }

    pub fn parameters(&self, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, InstallationError> {
        const OWNED: &[&str] =
            &["port", "listen_addresses", "unix_socket_directories", "data_directory", "config_file", "hba_file", "ident_file", "include", "include_if_exists", "include_dir", "zirbana.revision"];
        let mut values = setting_names(settings)?.into_iter().map(|(key, value)| (key, value.to_string())).collect::<BTreeMap<_, _>>();
        let malformed = values
            .iter()
            .filter(|(key, value)| {
                value.contains('\0')
                    || key.split('.').any(|segment| !segment.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') || !segment.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'))
            })
            .map(|(name, _)| name.clone());
        NEVec::try_from_vec(malformed.collect()).map_or(Ok(()), |entries| Err(InstallationError::InvalidEntries(entries)))?;
        let reserved = values.keys().filter(|key| OWNED.contains(&key.as_str())).cloned();
        NEVec::try_from_vec(reserved.collect()).map_or(Ok(()), |entries| Err(InstallationError::OwnedEntries(entries)))?;
        self.databases.iter().try_for_each(|(key, database)| {
            let configured = values.entry(key.clone()).or_insert_with(|| database.clone());
            (configured == database).ok_or_else(|| InstallationError::ConfiguredOwner { setting: key.clone(), configured: configured.clone(), owner: database.clone() })
        })?;
        let plugins = ["pg_squeeze", "pgactive"].into_iter().filter(|name| self.libraries.contains(*name));
        if plugins.clone().next().is_some() {
            let output = values.entry("output_plugin_libraries".to_owned()).or_insert_with(|| "pgoutput, test_decoding".to_owned());
            extend_libraries(output, plugins);
        }
        if self.libraries.contains("pgactive") {
            let wal = values.entry("wal_level".to_owned()).or_insert_with(|| "logical".to_owned());
            if !wal.eq_ignore_ascii_case("logical") {
                return Err(InstallationError::ActiveWal);
            }
            let enabled = values.entry("track_commit_timestamp".to_owned()).or_insert_with(|| "on".to_owned());
            if !matches!(enabled.to_ascii_lowercase().as_str(), "true" | "on" | "1" | "yes") {
                return Err(InstallationError::CommitTimestamp);
            }
        } else if self.libraries.contains("pg_squeeze") && values.get("wal_level").is_some_and(|wal| wal.eq_ignore_ascii_case("minimal")) {
            return Err(InstallationError::SqueezeWal);
        }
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
