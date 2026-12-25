use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "postgres";

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const LOCK_TIMEOUT: Duration = Duration::from_secs(3);

pub const IDLE_IN_TRANSACTION: (&str, &str) = ("idle_in_transaction_session_timeout", "1min");

pub(crate) const REVISION: &str = "configuration.revision";

pub const KEPT_SETTINGS: [&str; 11] =
    [REVISION, "config_file", "data_directory", "hba_file", "ident_file", "include", "include_dir", "include_if_exists", "listen_addresses", "port", "unix_socket_directories"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleNames {
    pub writer: String,
    pub reader: String,
    pub owner: String,
    pub additional: Vec<String>,
}

impl RoleNames {
    #[must_use]
    pub fn derived(database: &str) -> Self { Self { writer: database.to_owned(), reader: format!("{database}_read"), owner: format!("{database}_owner"), additional: Vec::new() } }

    pub fn iter(&self) -> impl Iterator<Item = &str> { [&self.writer, &self.reader, &self.owner].into_iter().chain(&self.additional).map(String::as_str) }

    #[must_use]
    pub fn runtime(&self) -> [&str; 2] { [&self.writer, &self.reader] }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("PostgreSQL setting `{name}` {reason}")]
pub struct InvalidSetting {
    pub name: String,
    pub reason: String,
}

impl InvalidSetting {
    fn new(name: &str, reason: impl Into<String>) -> Self { Self { name: name.to_owned(), reason: reason.into() } }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", _0.iter().format(", "))]
pub struct InvalidSettings(pub NEVec<InvalidSetting>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Requirement {
    Preload,
    Worker(&'static str),
    Spatial,
    Unavailable,
}

impl Requirement {
    fn of(extension: &str) -> Option<Self> {
        match extension {
            "pg_cron" => Some(Self::Worker("cron.database_name")),
            "pg_net" => Some(Self::Worker("pg_net.database_name")),
            "pg_hint_plan" | "pg_ivm" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pgactive" | "pgaudit" | "vchord" => Some(Self::Preload),
            "h3" | "h3_postgis" | "pgrouting" | "pointcloud" | "pointcloud_postgis" | "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" => Some(Self::Spatial),
            "pg_repack" | "pg_squeeze" | "timescaledb" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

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
    pub fn requested<'request>(requests: impl IntoIterator<Item = (&'request str, impl IntoIterator<Item = &'request str>)>) -> Result<Self, InvalidSettings> {
        let requests = requests.into_iter().flat_map(|(database, extensions)| extensions.into_iter().map(move |extension| (extension, database)));
        let required =
            requests.into_grouping_map().collect::<BTreeSet<_>>().into_iter().sorted_unstable().filter_map(|(name, databases)| Some((name, Requirement::of(name)?, databases))).collect_vec();
        let dedicated = required.iter().filter_map(|(name, requirement, databases)| match requirement {
            Requirement::Worker(setting) => {
                let database = databases.iter().exactly_one().map(|database| ((*setting).to_owned(), (*database).to_owned()));
                Some(database.map_err(|several| InvalidSetting::new(setting, format!("names one database of a server, requested by {}", several.format(", ")))))
            }
            Requirement::Unavailable => Some(Err(unavailable(name))),
            Requirement::Preload | Requirement::Spatial => None,
        });
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = dedicated.partition_result();
        accepted(conflicts)?;
        let loaded = required.iter().filter(|(_, requirement, _)| matches!(requirement, Requirement::Preload | Requirement::Worker(_)));
        Ok(Self { spatial: required.iter().any(|(_, requirement, _)| *requirement == Requirement::Spatial), libraries: loaded.map(|(name, ..)| (*name).to_owned()).collect(), databases })
    }

    #[must_use]
    pub const fn is_spatial(&self) -> bool { self.spatial }

    #[must_use]
    pub const fn is_dedicated(&self) -> bool { !self.databases.is_empty() }

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, InvalidSettings> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        let conflicts = previous.into_iter().flat_map(|installed| &installed.databases).filter_map(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested != owner).then(|| InvalidSetting::new(key, format!("already belongs to retained database {owner}, but is requested for {requested}")))
        });
        let missing = self.libraries.iter().filter(|name| Requirement::of(name) == Some(Requirement::Unavailable)).map(|name| unavailable(name));
        accepted(conflicts.chain(missing))?;
        Ok(self)
    }

    pub fn parameters(&self, settings: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, InvalidSettings> {
        let settings = settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone())).collect::<BTreeMap<_, _>>();
        let setting = |name: &str| settings.get(name).map(|value| value.trim_ascii());
        let replicator = self.libraries.get("pgactive").map(String::as_str);
        let replication = replicator.map(|_| [("wal_level", "logical"), ("track_commit_timestamp", "on")]).into_iter().flatten();
        let loaded =
            [("output_plugin_libraries", "pgoutput,test_decoding", replicator.into_iter().collect_vec()), ("shared_preload_libraries", "", self.libraries.iter().map(String::as_str).collect())];
        let loaded = loaded.into_iter().filter(|(.., added)| !added.is_empty()).map(|(name, supplied, added)| (name, setting(name).unwrap_or(supplied), added)).collect_vec();
        let owned = self.databases.iter().filter_map(|(key, database)| {
            let configured = settings.get(key).filter(|configured| *configured != database)?;
            Some(InvalidSetting::new(key, format!("names {configured}, but the extension belongs to {database}")))
        });
        let is_other = |held: &str, wanted: &str| !(held.eq_ignore_ascii_case(wanted) || wanted == "on" && is_on(held));
        let differing = replication.clone().filter(|&(name, wanted)| setting(name).is_some_and(|held| is_other(held, wanted)));
        let differing = differing.map(|(name, wanted)| InvalidSetting::new(name, format!("must be `{wanted}` for pgactive")));
        let unquoted = "must list library names without quotes when an extension adds its own";
        let quoted = loaded.iter().filter(|(_, listed, _)| listed.contains('"')).map(|(name, ..)| InvalidSetting::new(name, unquoted));
        accepted(owned.chain(differing).chain(quoted))?;

        let libraries = loaded.iter().map(|(name, listed, added)| {
            let listed = listed.split(',').map(str::trim_ascii).filter(|library| !library.is_empty());
            ((*name).to_owned(), listed.chain(added.iter().copied()).unique().join(","))
        });
        let defaults = replication.chain([IDLE_IN_TRANSACTION]).chain(self.databases.iter().map(|(key, database)| (key.as_str(), database.as_str())));
        Ok(defaults.map(|(name, value)| (name.to_owned(), value.to_owned())).chain(settings.clone()).chain(libraries).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn accepted(refused: impl IntoIterator<Item = InvalidSetting>) -> Result<(), InvalidSettings> {
    NEVec::try_from_vec(refused.into_iter().collect()).map_or(Ok(()), |refused| Err(InvalidSettings(refused)))
}

fn unavailable(library: &str) -> InvalidSetting { InvalidSetting::new("shared_preload_libraries", format!("requires the `{library}` library, which the bundled PostgreSQL images do not contain")) }

fn is_on(value: &str) -> bool { ["true", "tru", "tr", "t", "yes", "ye", "y", "1"].iter().any(|word| value.eq_ignore_ascii_case(word)) }
