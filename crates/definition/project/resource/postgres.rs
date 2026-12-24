use core::fmt;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use schemars::json_schema;
use serde::{Deserialize, Deserializer, de};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;

use crate::decoding::schema_as;
use crate::names::Folder;
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::schema::{record, words};

// --- [VALUES] --------------------------------------------------------------------------

const LOCK_TIMEOUT: Duration = Duration::from_secs(NonZero::new(3).unwrap());

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "PostgreSQL database with its own connection settings, schema, and limits.")]
pub struct Postgres {
    #[schemars(description = "PostgreSQL extensions to install. List each extension once.")]
    #[serde(deserialize_with = "extensions", skip_serializing_if = "BTreeSet::is_empty")]
    pub extensions: BTreeSet<Extension> = BTreeSet::new(),
    #[schemars(description = "Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.")]
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, Setting> = BTreeMap::new(),
    #[schemars(description = "Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.")]
    #[serde_as(as = "Option<FolderOrStructure>")]
    pub structure: Option<Structure> = None,
    #[schemars(description = "Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.")]
    pub queries: Option<Folder> = None,
    #[schemars(description = "Limits for this database's use of its PostgreSQL server.")]
    #[serde(skip_serializing_if = "is_default")]
    pub limits: Limits = Limits { .. },
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

#[record(Default, Copy, PartialOrd, Ord)]
#[schemars(rename = "PostgresLimits", description = "Connection and temporary disk space limits for one PostgreSQL database.")]
pub struct Limits {
    #[schemars(description = "Extra direct connections reserved beyond one per app replica. Defaults to one.")]
    pub reserved_connections: u32 = 1,
    #[schemars(description = "Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the \
        free space.", range(max = 100))]
    #[serde(deserialize_with = "percent")]
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

#[record(PartialOrd, Ord)]
#[schemars(description = "An extension name from the server catalog, optionally pinned to a PostgreSQL extension version.")]
#[serde(untagged)]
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

#[record(PartialOrd, Ord, derive_more::Display)]
#[schemars(rename = "SettingValue", description = "Text, a whole number or a boolean.")]
#[serde(untagged, expecting = "expected text, a whole number or a boolean")]
pub enum Setting {
    Text(String),
    Integer(i64),
    Boolean(bool),
}

#[record(PartialOrd, Ord)]
#[schemars(description = "SQL schema directory and reconciliation options.")]
pub struct Structure {
    #[schemars(description = "SQL directory relative to the application source.")]
    pub folder: Folder,
    #[schemars(description = "Kinds of potentially destructive changes permitted when reconciling this database.")]
    pub allow: BTreeSet<SchemaRisk> = BTreeSet::new(),
    #[schemars(description = "Maximum wait to acquire a statement lock before retrying. Defaults to 3 seconds.")]
    #[serde(default = "lock_timeout", skip_serializing_if = "is_default_timeout")]
    pub lock_timeout: Duration,
}

struct FolderOrStructure;

impl<'de> DeserializeAs<'de, Structure> for FolderOrStructure {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Structure, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a folder of SQL, or `{ folder, allow, lockTimeout }`")
            .string(|word| Folder::try_new(word.into()).map(|folder| Structure { folder, allow: BTreeSet::new(), lock_timeout: LOCK_TIMEOUT }).map_err(de::Error::custom))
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

#[words]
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn check_settings(settings: &BTreeMap<String, Setting>) -> impl Iterator<Item = InvalidSetting> {
    const OWNED: &[&str] =
        &["port", "listen_addresses", "unix_socket_directories", "data_directory", "config_file", "hba_file", "ident_file", "include", "include_if_exists", "include_dir", "configuration.revision"];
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
    let unnamed =
        extensions.iter().any(|extension| extension.name().is_empty() || extension.version().is_some_and(str::is_empty)).then(|| "an extension's name and version cannot be empty".to_owned());
    let twice = extensions.iter().map(Extension::name).duplicates().next().map(|name| format!("extension {name} is named more than once"));
    unnamed.or(twice).map_or(Ok(()), |reason| Err(de::Error::custom(reason)))?;
    Ok(extensions.into_iter().collect())
}

fn percent<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<NonZero<u8>>, D::Error> {
    match Option::<NonZero<u8>>::deserialize(deserializer)? {
        Some(stated) if stated.get() > 100 => Err(de::Error::invalid_value(de::Unexpected::Unsigned(stated.get().into()), &"a percentage from 1 to 100")),
        stated => Ok(stated),
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool { *value == T::default() }

const fn lock_timeout() -> Duration { LOCK_TIMEOUT }

fn is_default_timeout(timeout: &Duration) -> bool { *timeout == LOCK_TIMEOUT }
