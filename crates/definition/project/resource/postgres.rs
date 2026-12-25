use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;
use zirbana_postgres::installation::{ADMINISTRATOR, KEPT_SETTINGS, LOCK_TIMEOUT};

use crate::decoding::Either;
use crate::errors::{InvalidValue, Refusal, Site, grouped};
use crate::names::{Folder, VariableName, text};
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::schema::{record, words};

// --- [VALUES] --------------------------------------------------------------------------

const EXTENSION: &str = r"[^-/\x00]+(?:-[^-/\x00]+)*";

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "PostgreSQL database with its own connection settings, schema, and limits.")]
pub struct Postgres {
    #[schemars(description = "PostgreSQL extensions to install. List each extension once, by its name or with one version.")]
    pub extensions: BTreeSet<Extension> = BTreeSet::new(),
    #[schemars(description = "Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.")]
    pub settings: BTreeMap<String, Setting> = BTreeMap::new(),
    #[schemars(description = "Desired schema, specified by a SQL folder path or a schema configuration with allowed changes.", with = "Option<Either<Folder, Structure>>")]
    #[serde_as(deserialize_as = "Option<FolderOrStructure>")]
    pub structure: Option<Structure> = None,
    #[schemars(description = "Folder of named SQL statements relative to the Node or Python app. Generation describes them in an isolated PostgreSQL database.")]
    pub queries: Option<Folder> = None,
    #[schemars(description = "Limits for this database's use of its PostgreSQL server.")]
    pub limits: Limits = Limits { .. },
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Postgres {
    #[must_use]
    pub fn check(&self, at: &Site) -> Vec<Refusal> {
        let repeated = self.extensions.iter().map(Extension::name).duplicates();
        let repeated = repeated.map(|name| at.key("extensions").refuse(format!("`{name}` is listed more than once. State one version of it, or none")));
        let settings = check_settings(&self.settings).map(|(name, reason)| at.keys(&["settings", name]).refuse(reason));
        repeated.chain(settings).collect()
    }
}

#[record(Default, Copy, PartialOrd, Ord)]
#[schemars(rename = "PostgresLimits", description = "Connection and temporary disk space limits for one PostgreSQL database.")]
pub struct Limits {
    #[schemars(description = "Extra direct connections reserved beyond one per app replica. Defaults to one.")]
    pub reserved_connections: u32 = 1,
    #[schemars(description = "Percentage of free disk space available for temporary query files, divided among sessions. By default, all databases share half of the \
        free space.", with = "Option<NonZero<u8>>", range(max = 100))]
    pub temp_file_percent: Option<Percent> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(try_from = "u8")]
pub struct Percent(NonZero<u8>);

impl Percent {
    #[must_use]
    pub const fn get(self) -> NonZero<u8> { self.0 }
}

impl TryFrom<u8> for Percent {
    type Error = InvalidValue;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        NonZero::new(value).filter(|percent| percent.get() <= 100).map(Self).ok_or_else(|| InvalidValue::new("a percentage from 1 to 100", value.to_string()))
    }
}

text! {
    ExtensionName(named "the name of an extension such as `vector` or `uuid-ossp`: at most 63 characters, with no `/` and single hyphens between other characters", EXTENSION, 63);
    ExtensionVersion(named "the version of an extension such as `0.8.1`: any text with no `/` and single hyphens between other characters", EXTENSION);
}

#[record(PartialOrd, Ord, derive_more::Display, derive_more::From)]
#[schemars(description = "An extension name from the server catalog, optionally pinned to one of its versions.")]
#[serde(untagged, expecting = "expected an extension such as `vector`, or `{ name, version }`, both as the server's catalog spells them")]
pub enum Extension {
    Name(ExtensionName),
    #[display("{name} {version}")]
    Version {
        name: ExtensionName,
        version: ExtensionVersion,
    },
}

impl Extension {
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Name(name) | Self::Version { name, .. } => name.as_ref(),
        }
    }

    #[must_use]
    pub fn version(&self) -> Option<&str> {
        match self {
            Self::Name(_) => None,
            Self::Version { version, .. } => Some(version.as_ref()),
        }
    }
}

#[record(PartialOrd, Ord, strum::IntoStaticStr, derive_more::Display, derive_more::From)]
#[schemars(rename = "SettingValue", description = "Text, a whole number or a boolean.")]
#[serde(untagged, expecting = "expected text, a whole number or a boolean. Write a fraction as text, such as `\"1.1\"`")]
pub enum Setting {
    #[from(&str, String)]
    #[strum(serialize = "text")]
    Text(String),
    #[strum(serialize = "a whole number")]
    Integer(i64),
    #[strum(serialize = "a boolean")]
    Boolean(bool),
}

#[record(PartialOrd, Ord)]
#[schemars(description = "SQL schema directory and reconciliation options.")]
pub struct Structure {
    #[schemars(description = "SQL directory relative to the application source.")]
    pub folder: Folder,
    #[schemars(description = "Kinds of potentially destructive changes permitted when reconciling this database.")]
    pub allow: BTreeSet<SchemaRisk> = BTreeSet::new(),
    #[schemars(description = "Longest wait of one statement for a lock that blocks the app. Defaults to 3 seconds.")]
    #[serde(default = "lock_timeout")]
    pub lock_timeout: Duration,
}

impl From<Folder> for Structure {
    fn from(folder: Folder) -> Self { Self { folder, lock_timeout: lock_timeout(), .. } }
}

struct FolderOrStructure;

impl<'de> DeserializeAs<'de, Structure> for FolderOrStructure {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Structure, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a folder of SQL, or `{ folder, allow, lockTimeout }`")
            .string(|folder| Folder::try_new(folder).map(Structure::from).map_err(Error::custom))
            .map(|options| options.deserialize())
            .deserialize(deserializer)
    }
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
    ExposeRows,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reserves_login(login: &str) -> bool { login == ADMINISTRATOR || login.starts_with("pg_") }

pub fn check_settings(settings: &BTreeMap<String, Setting>) -> impl Iterator<Item = (&str, String)> {
    let spellings = grouped::<_, _, Vec<_>>(settings.keys().map(|name| (name.to_ascii_lowercase(), [name.as_str()])));
    spellings.into_iter().flat_map(|(setting, names)| {
        let reason = match names.as_slice() {
            _ if KEPT_SETTINGS.contains(&setting.as_str()) => Some("belongs to the PostgreSQL service, which the engine configures".to_owned()),
            _ if setting.split('.').any(|part| part.parse::<VariableName>().is_err()) => Some("is not the name of a setting, such as `work_mem` or `auto_explain.log_min_duration`".to_owned()),
            [_, _, ..] => Some(format!("is stated in more than one spelling. PostgreSQL ignores case, so state `{setting}` once")),
            _ => None,
        };
        names.into_iter().filter_map(move |name| Some((name, reason.clone()?)))
    })
}

#[expect(clippy::expect_used, reason = "A definition states every time in whole seconds")]
fn lock_timeout() -> Duration { Duration::try_from(LOCK_TIMEOUT).expect("three seconds") }
