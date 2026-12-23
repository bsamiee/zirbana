use core::num::NonZero;
use core::{fmt, iter};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use secrecy::{ExposeSecret, SecretString};
use serde::de::value::MapAccessDeserializer;
use serde::de::{self, MapAccess};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::{MapPreventDuplicates, TryFromInto, serde_as};
use strum::VariantArray;

use crate::catalog::{Service, ServiceMode, Upload};
use crate::measure::Duration;
use crate::names::{Folder, Name};
use crate::process::{Probe, Ready, Signal, Stop};
use crate::secret::Generated;
use crate::wire::{ExternallyTagged, Tagged};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "An extension name from the server catalog, optionally pinned to a PostgreSQL extension version.")]
#[serde(untagged, deny_unknown_fields)]
pub enum Extension {
    Name(String),
    Version { name: String, version: String },
}

impl Extension {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Version { name, .. } => name,
        }
    }

    #[must_use]
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Name(_) => None,
            Self::Version { version, .. } => Some(version),
        }
    }
}

impl From<&str> for Extension {
    fn from(name: &str) -> Self { Self::Name(name.to_owned()) }
}

impl fmt::Display for Extension {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { f.write_str(self.name()) }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "PostgresSetting", description = "A PostgreSQL setting. Use text for units, lists, decimal values and other PostgreSQL syntax.")]
#[serde(untagged)]
pub enum Setting {
    Text(String),
    Integer(i64),
    Boolean(bool),
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(value) => f.write_str(value),
            Self::Integer(value) => write!(f, "{value}"),
            Self::Boolean(value) => write!(f, "{value}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
    Reader,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const ENGINE_ROLE_SUFFIX: usize = {
    const fn longest(roles: &[EngineRole]) -> usize {
        match roles {
            [] => 0,
            [role, rest @ ..] => {
                let (length, remaining) = (suffix(*role).len(), longest(rest));
                if length > remaining { length } else { remaining }
            }
        }
    }
    longest(EngineRole::VARIANTS)
};

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub const USER: (u32, u32) = (999, 999);

pub const PASSWORD: &str = "POSTGRES_PASSWORD";

pub const POOLER: &str = "pgbouncer";

pub const VOLUME: &str = "/var/lib/postgresql";

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();

pub(crate) const PORTS: [NonZero<u16>; 2] = [PORT, POOLER_PORT];

// --- [MODELS] --------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A request of a PostgreSQL database.")]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    #[schemars(description = "Extensions the database creates, each named once.")]
    #[serde(default, deserialize_with = "extensions", skip_serializing_if = "BTreeSet::is_empty")]
    pub extensions: BTreeSet<Extension>,
    #[schemars(description = "Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde_as(deserialize_as = "MapPreventDuplicates<_, _>")]
    pub settings: BTreeMap<String, Setting> = BTreeMap::new(),
    #[schemars(description = "Wanted structure of the database, written as its folder alone or with the hazards a change may carry.")]
    #[serde_as(deserialize_as = "Option<ExternallyTagged<Structure>>")]
    #[schemars(schema_with = "folder_or_structure")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<Structure>,
}

fn extensions<'de, D: Deserializer<'de>>(deserializer: D) -> Result<BTreeSet<Extension>, D::Error> {
    let extensions = Vec::<Extension>::deserialize(deserializer)?;
    let mut names = BTreeSet::new();
    extensions.iter().try_for_each(|extension| {
        let reason = match (extension.name(), extension.version()) {
            (name, _) if name.is_empty() || name.contains('\0') => Some("extension name cannot be empty or contain NUL".to_owned()),
            (name, Some(version)) if version.is_empty() || version.contains('\0') => Some(format!("extension `{name}` version cannot be empty or contain NUL")),
            (name, _) if !names.insert(name) => Some(format!("extension {name} is named more than once")),
            _ => None,
        };
        reason.map_or(Ok(()), |message| Err(<D::Error as de::Error>::custom(message)))
    })?;
    Ok(extensions.into_iter().collect())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, strum::AsRefStr, strum::Display)]
#[serde(rename_all = "kebab-case")]
#[strum(serialize_all = "kebab-case")]
pub enum SchemaRisk {
    DropSchema,
    DropTable,
    DropColumn,
    DropSequence,
    DropType,
    AlterColumnType,
    RestartSequence,
}

fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema {
    let (folder, structure) = (generator.subschema_for::<Folder>(), generator.subschema_for::<Structure>());
    json_schema!({ "anyOf": [folder, structure, { "type": "null" }] })
}

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Wanted structure of a database: a folder of SQL in its app's folder, and the hazards a change of it may carry.")]
#[serde(deny_unknown_fields)]
pub struct Structure {
    #[schemars(description = "Folder of SQL.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Kinds of potentially destructive changes permitted when reconciling this database.")]
    #[serde(default)]
    pub allow: BTreeSet<SchemaRisk>,
}

impl<'de> Tagged<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Folder::try_from(PathBuf::from(word)).map(|folder| Self { folder, allow: BTreeSet::new() }).map_err(E::custom)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Self::deserialize(MapAccessDeserializer::new(map))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn engine_role(spelling: &str, role: EngineRole) -> String { format!("{spelling}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
        EngineRole::Reader => "_read",
    }
}

pub(super) fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    let host = match port {
        POOLER_PORT => "--host=127.0.0.1",
        _ => "--host=/var/run/postgresql",
    };
    let probe = Probe::Exec(nev![
        "psql".to_owned(),
        host.to_owned(),
        format!("--port={port}"),
        "--username=postgres".to_owned(),
        "--no-align".to_owned(),
        "--tuples-only".to_owned(),
        "--set=ON_ERROR_STOP=1".to_owned(),
        "--command=select 1 / (current_setting('listen_addresses') <> '' and not pg_is_in_recovery() and not current_setting('transaction_read_only')::boolean)::int".to_owned()
    ]);
    Ready::Probe { probe, .. }
}

pub fn setting_names(settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, &Setting>, DuplicateSetting> {
    let mut names = BTreeMap::new();
    settings.iter().try_for_each(|(name, value)| match names.entry(name.to_ascii_lowercase()) {
        Entry::Vacant(place) => {
            place.insert(value);
            Ok(())
        }
        Entry::Occupied(place) => Err(DuplicateSetting(place.key().clone())),
    })?;
    Ok(names)
}

pub(crate) fn services(instance: &Name, serving: ServiceMode, secrets: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    const UNKEPT: [&str; 3] = ["fsync=off", "synchronous_commit=off", "full_page_writes=off"];
    const INI: &str = "/etc/pgbouncer/pgbouncer.ini";
    const USERLIST: &str = "/etc/pgbouncer/userlist.txt";
    let [port, pooler] = PORTS;
    let password = &secrets[&Generated::Password];
    let unkept: &[&str] = match serving {
        ServiceMode::Deployed => &[],
        ServiceMode::Fixture => &UNKEPT,
    };
    let upload = |path, text: String| Upload { path, uid: USER.0, gid: USER.1, bytes: text.into_bytes().into() };
    let ini = format!(
        "[databases]
* = host={instance} port={port}

[pgbouncer]
listen_addr = *
auth_type = scram-sha-256
auth_file = {USERLIST}
auth_user = postgres
auth_dbname = postgres
admin_users = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
%include {LIMITS}
"
    );
    let settings = iter::chain(["listen_addresses=*"], unkept.iter().copied()).flat_map(|setting| ["-c", setting]).map(str::to_owned);
    let userlist = format!("\"postgres\" \"{}\"\n", password.expose_secret().replace('"', "\"\""));
    let server = Service {
        command: NEVec::from(("postgres".to_owned(), settings.collect())),
        env: BTreeMap::from([(Generated::Password, (PASSWORD, password.clone()))]),
        port,
        volume: Some(VOLUME),
        ready: ready(port),
        stop: Stop { within: Duration::from_secs(const { NonZero::new(60).unwrap() }), .. },
        ..
    };
    let pgbouncer = Service {
        name: Some(POOLER),
        command: nev!["sh".to_owned(), "-c".to_owned(), format!("ulimit -n \"$(ulimit -Hn)\" && exec pgbouncer {INI}")],
        env: BTreeMap::from([(Generated::Password, ("PGPASSWORD", password.clone()))]),
        user: Some("postgres"),
        port: pooler,
        ready: ready(pooler),
        stop: Stop { signal: Some(Signal::Int), within: Duration::from_secs(const { NonZero::new(90).unwrap() }) },
        uploads: vec![upload(INI, ini), upload(USERLIST, userlist), upload(LIMITS, String::new())],
        ..
    };
    nev![server, pgbouncer]
}

// --- [COMPOSITION] ---------------------------------------------------------------------

pub mod installation;

use installation::DatabaseWorker;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("PostgreSQL setting `{0}` is named more than once")]
pub struct DuplicateSetting(pub String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{worker} runs in one database per server, requested by {}", databases.iter().format(", "))]
pub struct WorkerConflict {
    pub worker: DatabaseWorker,
    pub databases: NEBTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstallationError {
    #[error("{}", .0.iter().format(", "))]
    Parameters(Box<NEVec<Self>>),
    #[error(transparent)]
    DuplicateSetting(#[from] DuplicateSetting),
    #[error("{}", .0.iter().format(", "))]
    WorkerOwners(NEVec<WorkerConflict>),
    #[error("{setting} already belongs to retained database {owner}, but is requested for {requested}")]
    RetainedOwner { setting: String, owner: String, requested: String },
    #[error("invalid PostgreSQL configuration entry {}", .0.iter().format_with(", ", |name, write| write(&format_args!("`{name}`"))))]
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
