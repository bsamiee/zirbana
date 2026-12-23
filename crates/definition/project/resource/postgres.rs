use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::MapAccess;
use serde::de::value::MapAccessDeserializer;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_with::{MapPreventDuplicates, TryFromInto, serde_as};

use crate::decoding::{ExternallyTagged, Tagged};
use crate::names::Folder;
use crate::quantities::Duration;

// --- [VALUES] --------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_secs(NonZero::new(3).unwrap());

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[schemars(description = "Share of its server the database may hold.")]
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub limits: Limits = Limits { .. },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "PostgresLimits", description = "Share of a PostgreSQL server one database may hold.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    #[schemars(description = "Connections to the server kept for direct sessions beyond one for each replica of its app, one unless stated.")]
    pub reserved_connections: u32 = 1,
    #[schemars(description = "Percent of the disk's free space its queries may fill with temporary files, divided among its sessions. Unless stated, \
        the sessions of every database share half of the free space.")]
    #[schemars(range(max = 100))]
    #[serde(deserialize_with = "percent", skip_serializing_if = "Option::is_none")]
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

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

// --- [SCHEMA]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "Wanted structure of a database: a folder of SQL in its app's folder, the hazards a change of it may carry and how long it waits for a lock.")]
#[serde(deny_unknown_fields)]
pub struct Structure {
    #[schemars(description = "Folder of SQL.")]
    #[serde_as(deserialize_as = "TryFromInto<PathBuf>")]
    pub folder: Folder,
    #[schemars(description = "Kinds of potentially destructive changes permitted when reconciling this database.")]
    #[serde(default)]
    pub allow: BTreeSet<SchemaRisk>,
    #[schemars(description = "How long a statement waits for a lock before it leaves the queue and tries again: 3 seconds unless stated.")]
    #[serde(rename = "lockTimeout", default = "lock_timeout", skip_serializing_if = "is_default_lock_timeout")]
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

impl<'de> Tagged<'de> for Structure {
    const EXPECTED: &'static str = "a folder of SQL, or `{ folder, allow, lockTimeout }`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: de::Error {
        Folder::try_from(PathBuf::from(word)).map(|folder| Self { folder, allow: BTreeSet::new(), .. }).map_err(E::custom)
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        Self::deserialize(MapAccessDeserializer::new(map))
    }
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

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("PostgreSQL setting `{name}` {reason}")]
pub struct InvalidSetting {
    pub name: String,
    pub reason: Cow<'static, str>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", _0.iter().format(", "))]
pub struct InvalidSettings(pub NEVec<InvalidSetting>);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn check_settings(settings: &BTreeMap<String, Setting>) -> impl Iterator<Item = InvalidSetting> {
    const OWNED: &[&str] =
        &["port", "listen_addresses", "unix_socket_directories", "data_directory", "config_file", "hba_file", "ident_file", "include", "include_if_exists", "include_dir", "zirbana.revision"];
    let is_identifier = |segment: &str| segment.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') && segment.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_');
    let spelled = settings.keys().map(|name| name.to_ascii_lowercase()).counts();
    settings
        .iter()
        .flat_map(move |(name, value)| {
            let lowercase = name.to_ascii_lowercase();
            [
                (spelled.get(&lowercase).is_some_and(|&count| count > 1)).then_some("is stated more than once"),
                (!name.split('.').all(is_identifier)).then_some("is not the name of a setting"),
                matches!(value, Setting::Text(text) if text.contains('\0')).then_some("holds a NUL character"),
                OWNED.contains(&lowercase.as_str()).then_some("belongs to the PostgreSQL service"),
            ]
            .map(|refused| refused.map(|reason| InvalidSetting { name: name.clone(), reason: reason.into() }))
        })
        .flatten()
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

fn percent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<NonZero<u8>>, D::Error> {
    match Option::<NonZero<u8>>::deserialize(deserializer)? {
        Some(stated) if stated.get() > 100 => Err(de::Error::invalid_value(de::Unexpected::Unsigned(stated.get().into()), &"a percentage from 1 to 100")),
        stated => Ok(stated),
    }
}

const fn lock_timeout() -> Duration { LOCK_TIMEOUT }

fn is_default_lock_timeout(timeout: &Duration) -> bool { *timeout == LOCK_TIMEOUT }

fn folder_or_structure(generator: &mut SchemaGenerator) -> Schema {
    let (folder, structure) = (generator.subschema_for::<Folder>(), generator.subschema_for::<Structure>());
    json_schema!({ "anyOf": [folder, structure, { "type": "null" }] })
}
