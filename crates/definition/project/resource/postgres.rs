use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::{JsonSchema, json_schema};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::{DeserializeAs, MapPreventDuplicates, serde_as};

use crate::decoding::schema_as;
use crate::errors::InvalidValue;
use crate::names::Folder;
use crate::quantities::Duration;
use crate::reference::ResourceOptions;

// --- [VALUES] --------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_secs(NonZero::new(3).unwrap());

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "PostgreSQL database with its own connection settings, schema, and limits.")]
#[serde(deny_unknown_fields)]
pub struct Postgres {
    #[schemars(description = "PostgreSQL extensions to install. List each extension once.")]
    #[serde(default, deserialize_with = "extensions", skip_serializing_if = "BTreeSet::is_empty")]
    pub extensions: BTreeSet<Extension>,
    #[schemars(description = "Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.")]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[serde_as(as = "MapPreventDuplicates<_, _>")]
    pub settings: BTreeMap<String, Setting> = BTreeMap::new(),
    #[schemars(description = "Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.")]
    #[serde_as(as = "Option<FolderOrStructure>")]
    #[serde(default)]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure: Option<Structure>,
    #[schemars(description = "Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queries: Option<Folder> = None,
    #[schemars(description = "Limits for this database's use of its PostgreSQL server.")]
    #[serde(default, skip_serializing_if = "super::is_default")]
    pub limits: Limits = Limits { .. },
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "PostgresLimits", description = "Connection and temporary disk space limits for one PostgreSQL database.")]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    #[schemars(description = "Extra direct connections reserved beyond one per app replica. Defaults to one.")]
    pub reserved_connections: u32 = 1,
    #[schemars(description = "Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the \
        free space.")]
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

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, JsonSchema)]
#[schemars(rename = "SettingValue", description = "Text, a whole number or a boolean.")]
#[serde(untagged)]
pub enum Setting {
    Text(String),
    Integer(i64),
    Boolean(bool),
}

impl Setting {
    pub(crate) fn text(value: &str) -> Result<Self, InvalidValue> {
        (!value.contains('\0')).then(|| Self::Text(value.to_owned())).ok_or_else(|| InvalidValue::new("text with no NUL character", value))
    }
}

impl<'de> Deserialize<'de> for Setting {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("text, a whole number or a boolean")
            .string(|text| Self::text(text).map_err(de::Error::custom))
            .i64(|number| Ok(Self::Integer(number)))
            .bool(|flag| Ok(Self::Boolean(flag)))
            .deserialize(deserializer)
    }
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

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "SQL schema directory and reconciliation options.")]
#[serde(deny_unknown_fields)]
pub struct Structure {
    #[schemars(description = "SQL directory relative to the application source.")]
    pub folder: Folder,
    #[schemars(description = "Kinds of potentially destructive changes permitted when reconciling this database.")]
    #[serde(default)]
    pub allow: BTreeSet<SchemaRisk>,
    #[schemars(description = "Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds.")]
    #[serde(rename = "lockTimeout", default = "lock_timeout", skip_serializing_if = "is_default_lock_timeout")]
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

struct FolderOrStructure;

impl<'de> DeserializeAs<'de, Structure> for FolderOrStructure {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Structure, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a folder of SQL, or `{ folder, allow, lockTimeout }`")
            .string(|word| Folder::try_new(word.into()).map(|folder| Structure { folder, allow: BTreeSet::new(), .. }).map_err(de::Error::custom))
            .map(|options| options.deserialize())
            .deserialize(deserializer)
    }
}

schema_as! {
    FolderOrStructure as Structure => |generator| {
        let (folder, structure) = (generator.subschema_for::<Folder>(), generator.subschema_for::<Structure>());
        json_schema!({ "anyOf": [folder, structure] })
    },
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
        .keys()
        .flat_map(move |name| {
            let lowercase = name.to_ascii_lowercase();
            [
                (spelled.get(&lowercase).is_some_and(|&count| count > 1)).then_some("is stated more than once"),
                (!name.split('.').all(is_identifier)).then_some("is not the name of a setting"),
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
