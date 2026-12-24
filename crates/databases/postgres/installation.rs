use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

// --- [VALUES] --------------------------------------------------------------------------

pub const IDLE_IN_TRANSACTION: (&str, &str) = ("idle_in_transaction_session_timeout", "1min");

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("PostgreSQL setting `{name}` {reason}")]
pub struct InvalidSetting {
    pub name: String,
    pub reason: String,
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
            "pg_hint_plan" | "pg_ivm" | "pg_squeeze" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pgactive" | "pgaudit" | "vchord" => Some(Self::Preload),
            "h3" | "h3_postgis" | "pgrouting" | "pointcloud" | "pointcloud_postgis" | "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" => Some(Self::Spatial),
            "timescaledb" => Some(Self::Unavailable),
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
        let owned = required.iter().filter_map(|(name, requirement, databases)| match requirement {
            Requirement::Worker(setting) => Some(
                databases
                    .iter()
                    .exactly_one()
                    .map(|database| ((*setting).to_owned(), (*database).to_owned()))
                    .map_err(|several| InvalidSetting { name: (*setting).to_owned(), reason: format!("names one database of a server, requested by {}", several.format(", ")) }),
            ),
            Requirement::Unavailable => Some(Err(unavailable(name))),
            Requirement::Preload | Requirement::Spatial => None,
        });
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = owned.partition_result();
        accepted(conflicts)?;
        let loaded = required.iter().filter(|(_, requirement, _)| matches!(requirement, Requirement::Preload | Requirement::Worker(_)));
        Ok(Self { spatial: required.iter().any(|(_, requirement, _)| *requirement == Requirement::Spatial), libraries: loaded.map(|(name, ..)| (*name).to_owned()).collect(), databases })
    }

    #[must_use]
    pub const fn is_spatial(&self) -> bool { self.spatial }

    #[must_use]
    pub const fn dedicated(&self) -> bool { !self.databases.is_empty() }

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, InvalidSettings> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        let conflicts = previous.into_iter().flat_map(|installed| &installed.databases).filter_map(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested != owner).then(|| InvalidSetting { name: key.clone(), reason: format!("already belongs to retained database {owner}, but is requested for {requested}") })
        });
        let missing = self.libraries.iter().filter(|name| Requirement::of(name) == Some(Requirement::Unavailable)).map(|name| unavailable(name));
        accepted(conflicts.chain(missing))?;
        Ok(self)
    }

    pub fn parameters(&self, settings: &BTreeMap<String, String>) -> Result<BTreeMap<String, String>, InvalidSettings> {
        let setting = |name: &str| settings.get(name).map(|value| value.trim_ascii());
        let (active, squeeze) = (self.libraries.contains("pgactive"), self.libraries.contains("pg_squeeze"));
        let owned = self.databases.iter().filter_map(|(key, database)| {
            let configured = settings.get(key).filter(|configured| *configured != database)?;
            Some(InvalidSetting { name: key.clone(), reason: format!("names {configured}, but the extension belongs to {database}") })
        });
        let replication = [
            (active && setting("wal_level").is_some_and(|wal| !wal.eq_ignore_ascii_case("logical"))).then_some(("wal_level", "must be `logical` for pgactive")),
            (active && setting("track_commit_timestamp").is_some_and(|enabled| !is_on(enabled))).then_some(("track_commit_timestamp", "must be `on` for pgactive")),
            (squeeze && !active && setting("wal_level").is_some_and(|wal| wal.eq_ignore_ascii_case("minimal"))).then_some(("wal_level", "must be `replica` or `logical` for pg_squeeze")),
        ];
        let decoders = [(active, "pgactive"), (squeeze, "pg_squeeze")].into_iter().filter_map(|(loaded, library)| loaded.then_some(library)).collect_vec();
        let loaded = [("output_plugin_libraries", "pgoutput,test_decoding", decoders), ("shared_preload_libraries", "", self.libraries.iter().map(String::as_str).collect())];
        let loaded = loaded.into_iter().filter(|(.., added)| !added.is_empty()).map(|(name, supplied, added)| (name, setting(name).unwrap_or(supplied), added)).collect_vec();
        let quoted = loaded.iter().filter(|(_, listed, _)| listed.contains('"')).map(|(name, ..)| (*name, "must list library names without quotes when an extension adds its own"));
        accepted(owned.chain(replication.into_iter().flatten().chain(quoted).map(|(name, reason)| InvalidSetting { name: name.to_owned(), reason: reason.to_owned() })))?;

        let replicated = [("wal_level", "logical"), ("track_commit_timestamp", "on")].into_iter().filter(|_| active);
        let defaults = replicated.chain([IDLE_IN_TRANSACTION]).chain(self.databases.iter().map(|(key, database)| (key.as_str(), database.as_str())));
        let libraries = loaded.iter().map(|(name, listed, added)| {
            let listed = listed.split(',').map(str::trim_ascii).filter(|library| !library.is_empty());
            ((*name).to_owned(), listed.chain(added.iter().copied()).unique().join(","))
        });
        Ok(defaults.map(|(name, value)| (name.to_owned(), value.to_owned())).chain(settings.clone()).chain(libraries).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn accepted(refused: impl IntoIterator<Item = InvalidSetting>) -> Result<(), InvalidSettings> {
    NEVec::try_from_vec(refused.into_iter().collect()).map_or(Ok(()), |refused| Err(InvalidSettings(refused)))
}

fn unavailable(name: &str) -> InvalidSetting {
    InvalidSetting { name: "shared_preload_libraries".to_owned(), reason: format!("requires the `{name}` library, which the bundled PostgreSQL images do not contain") }
}

fn is_on(value: &str) -> bool { ["true", "tru", "tr", "t", "yes", "ye", "y", "on", "1"].iter().any(|word| value.eq_ignore_ascii_case(word)) }
