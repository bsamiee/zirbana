use core::{num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use crate::hazards::split_path;

// --- [VALUES] --------------------------------------------------------------------------

pub const ADMINISTRATOR: &str = "postgres";
pub const MAX_IDENTIFIER_LENGTH: usize = 63;
pub const OLDEST_MAJOR: NonZero<u16> = NonZero::new(18).unwrap();
pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();
pub const POOLER: &str = "pgbouncer";
pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();
pub const LOCK_TIMEOUT: Duration = Duration::from_secs(3);
pub const IDLE_IN_TRANSACTION: (&str, &str) = ("idle_in_transaction_session_timeout", "1min");

pub(crate) const REVISION: &str = "configuration.revision";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[serde(try_from = "String", into = "String")]
#[display("{schema}.{name}")]
pub struct QualifiedName {
    pub schema: String,
    pub name: String,
}

impl QualifiedName {
    pub fn sql(&self) -> String { [&self.schema, &self.name].map(|part| format!("\"{}\"", part.replace('"', "\"\""))).join(".") }
}

impl From<QualifiedName> for String {
    fn from(name: QualifiedName) -> Self { name.sql() }
}

impl TryFrom<String> for QualifiedName {
    type Error = InvalidName;

    fn try_from(path: String) -> Result<Self, InvalidName> {
        let unquoted = |part: &str| part.strip_prefix('"').and_then(|part| part.strip_suffix('"')).map_or_else(|| part.to_owned(), |quoted| quoted.replace("\"\"", "\""));
        split_path(&path).map(|[schema, name, _]| Self { schema: unquoted(schema), name: unquoted(name) }).ok_or(InvalidName(path))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no name with its schema")]
pub struct InvalidName(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(with = "f64", description = "Part of a whole, above zero and up to one, such as `0.5`.", extend("exclusiveMinimum" = 0, "maximum" = 1)))]
#[serde(try_from = "f64", into = "f64")]
#[display("{}%", f64::from(_0.get()) / 1e4)]
pub struct Fraction(NonZero<u32>);

impl Fraction {
    pub const HALF: Self = Self(const { NonZero::new(500_000).unwrap() });

    #[cfg(feature = "client")]
    pub(crate) fn of(self, amount: u64) -> u64 { u64::try_from(u128::from(amount) * u128::from(self.0.get()) / 1_000_000).unwrap_or(amount) }
}

impl TryFrom<f64> for Fraction {
    type Error = InvalidFraction;

    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "The fraction lies between zero and one")]
    fn try_from(fraction: f64) -> Result<Self, Self::Error> {
        let millionths = (0.0..=1.0).contains(&fraction).then(|| (fraction * 1.0e6).round() as u32);
        millionths.and_then(NonZero::new).map(Self).ok_or(InvalidFraction(fraction))
    }
}

impl From<Fraction> for f64 {
    fn from(Fraction(millionths): Fraction) -> Self { Self::from(millionths.get()) / 1.0e6 }
}

#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("a part of a whole is above zero and at most one, and {0} is not")]
pub struct InvalidFraction(f64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleNames {
    pub writer: String,
    pub reader: String,
    pub owner: String,
    pub editor: String,
    pub viewer: String,
    pub additional: Vec<String>,
}

impl RoleNames {
    pub fn derived(database: &str) -> Self {
        let named = |purpose: &str| format!("{database}_{purpose}");
        Self { writer: database.to_owned(), reader: named("read"), owner: named("owner"), editor: named("write"), viewer: named("view"), additional: Vec::new() }
    }

    pub fn single(login: &str) -> Self {
        let [writer, reader, owner, editor, viewer] = [login; 5].map(str::to_owned);
        Self { writer, reader, owner, editor, viewer, additional: Vec::new() }
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> { self.runtime().into_iter().chain([self.owner.as_str()]).chain(self.groups()).chain(self.additional.iter().map(String::as_str)) }
    pub fn runtime(&self) -> [&str; 2] { [&self.writer, &self.reader] }
    pub fn groups(&self) -> [&str; 2] { [&self.editor, &self.viewer] }
    pub fn database_owner(&self, declared_schema: bool) -> &str { if declared_schema { &self.owner } else { &self.writer } }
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
            "anon" | "pg_hint_plan" | "pg_ivm" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pgactive" | "pgaudit" | "vchord" => Some(Self::Preload),
            "h3" | "h3_postgis" | "pgrouting" | "pointcloud" | "pointcloud_postgis" | "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" => Some(Self::Spatial),
            "pg_repack" | "pg_squeeze" | "timescaledb" => Some(Self::Unavailable),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
        let dedicated = required.iter().filter_map(|(_, requirement, databases)| if let Requirement::Worker(setting) = requirement { Some((*setting, databases)) } else { None });
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = dedicated.partition_map(|(setting, databases)| match databases.iter().exactly_one() {
            Ok(database) => Either::Left((setting.to_owned(), (*database).to_owned())),
            Err(several) => Either::Right(InvalidSetting::new(setting, format!("names one database of a server, requested by {}", several.format(", ")))),
        });
        let unavailable = required.iter().filter(|(_, requirement, _)| *requirement == Requirement::Unavailable);
        let unavailable = unavailable.map(|(name, ..)| InvalidSetting::new("shared_preload_libraries", format!("requires the `{name}` library, which the bundled PostgreSQL images do not contain")));
        accepted(conflicts.into_iter().chain(unavailable))?;
        let (spatial, libraries): (Vec<_>, Vec<_>) = required.into_iter().partition(|(_, requirement, _)| *requirement == Requirement::Spatial);
        Ok(Self { spatial: !spatial.is_empty(), libraries: libraries.into_iter().map(|(name, ..)| name.to_owned()).collect(), databases })
    }

    pub const fn is_spatial(&self) -> bool { self.spatial }

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, InvalidSettings> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        let conflicts = previous.into_iter().flat_map(|installed| &installed.databases).filter_map(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested != owner).then(|| InvalidSetting::new(key, format!("already belongs to retained database {owner}, but is requested for {requested}")))
        });
        accepted(conflicts)?;
        Ok(self)
    }

    pub fn parameters(&self, settings: &BTreeMap<String, impl ToString>) -> Result<BTreeMap<String, String>, InvalidSettings> {
        let settings = settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect::<BTreeMap<_, _>>();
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
        let is_set = |held: String, wanted: &str| held == wanted || wanted == "on" && !held.is_empty() && ["true", "yes", "1"].iter().any(|word| word.starts_with(&held));
        let differing = replication.clone().filter(|&(name, wanted)| setting(name).is_some_and(|held| !is_set(held.to_ascii_lowercase(), wanted)));
        let differing = differing.map(|(name, wanted)| InvalidSetting::new(name, format!("must be `{wanted}` for pgactive")));
        let unquoted = "must list library names without quotes when an extension adds its own";
        let quoted = loaded.iter().filter(|(_, listed, _)| listed.contains('"')).map(|(name, ..)| InvalidSetting::new(name, unquoted));
        accepted(owned.chain(differing).chain(quoted))?;

        let libraries = loaded
            .into_iter()
            .map(|(name, listed, added)| {
                let listed = listed.split(',').map(str::trim_ascii).filter(|library| !library.is_empty());
                (name.to_owned(), listed.chain(added).unique().join(","))
            })
            .collect_vec();
        let defaults = replication.chain([IDLE_IN_TRANSACTION]).chain(self.databases.iter().map(|(key, database)| (key.as_str(), database.as_str())));
        Ok(defaults.map(|(name, value)| (name.to_owned(), value.to_owned())).chain(settings).chain(libraries).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn is_reserved(setting: &str) -> bool {
    matches!(
        setting,
        REVISION
            | "archive_command"
            | "archive_library"
            | "archive_mode"
            | "archive_timeout"
            | "config_file"
            | "data_directory"
            | "hba_file"
            | "ident_file"
            | "include"
            | "include_dir"
            | "include_if_exists"
            | "listen_addresses"
            | "port"
            | "primary_conninfo"
            | "primary_slot_name"
            | "recovery_target_timeline"
            | "restore_command"
            | "ssl"
            | "ssl_cert_file"
            | "ssl_key_file"
            | "synchronous_standby_names"
            | "unix_socket_directories"
    )
}

fn accepted(refused: impl IntoIterator<Item = InvalidSetting>) -> Result<(), InvalidSettings> {
    NEVec::try_from_vec(refused.into_iter().collect()).map_or(Ok(()), |refused| Err(InvalidSettings(refused)))
}
