use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserializer, de::Error};
use serde_untagged::UntaggedEnumVisitor;
use serde_with::DeserializeAs;
use zirbana_postgres::hazards::{Hazard, HazardKind, Renames};
use zirbana_postgres::installation::{ADMINISTRATOR, Fraction, LOCK_TIMEOUT, MAX_IDENTIFIER_LENGTH, QualifiedName, is_reserved};
use zirbana_postgres::partitions::Partitioning;

use crate::decoding::Either;
use crate::errors::{Refusal, Site, grouped};
use crate::names::{Folder, VariableName, text};
use crate::quantities::Duration;
use crate::reference::ResourceOptions;
use crate::schema::record;
use crate::values::SettingValue;

// --- [VALUES] --------------------------------------------------------------------------

const EXTENSION: &str = r"[^-/\x00]+(?:-[^-/\x00]+)*";

const TABLE: &str = r"[^.\x00]+\.[^.\x00]+";

// --- [TYPES] ---------------------------------------------------------------------------

#[record(Default)]
#[schemars(description = "PostgreSQL database with its own connection settings, schema, and limits.")]
pub struct Postgres {
    #[schemars(description = "PostgreSQL extensions to install. List each extension once, by its name or with one version.")]
    pub extensions: BTreeSet<Extension> = BTreeSet::new(),
    #[schemars(description = "Database-wide connection defaults. Omitted settings inherit the PostgreSQL server configuration.")]
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
    #[schemars(description = "Desired schema, specified by a SQL folder path or a schema configuration with renames, allowed changes and partitions.", with = "Option<Either<Folder, Structure>>")]
    #[serde_as(deserialize_as = "Option<FolderOrStructure>")]
    pub structure: Option<Structure> = None,
    #[schemars(description = "Folder of named SQL statements relative to the app. Generation describes them in an isolated PostgreSQL database and writes a typed function for each.")]
    pub queries: Option<Folder> = None,
    #[schemars(description = "Limits for this database's use of its PostgreSQL server.")]
    pub limits: Limits = Limits { .. },
    #[schemars(description = "How old the data may be that `readUrl` returns, such as `10s`. Standbys at most this far behind the writer then answer, and the writer where there is none. \
        A read can miss a commit from just before it. Omit to read from the writer.")]
    pub max_staleness: Option<Duration> = None,
    #[schemars(description = "How to make a sanitized copy of this database. State `{}` to copy it unchanged. Omit to keep its rows where they are, so a copy starts with the schema and seeds.")]
    pub copies: Option<Copies> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Postgres {
    #[must_use]
    pub fn check(&self, at: &Site) -> Vec<Refusal> {
        let repeated = self.extensions.iter().map(Extension::name).duplicates();
        let repeated = repeated.map(|name| at.key("extensions").refuse(format!("`{name}` is listed more than once. State one version of it, or none")));
        repeated.chain(check_settings(at.key("settings"), &self.settings)).collect()
    }
}

#[record(Default)]
#[schemars(rename = "PostgresCopies", description = "What a sanitized copy of a database, from which a checkout or preview starts, leaves out and changes.")]
pub struct Copies {
    #[schemars(description = "Tables whose rows stay behind, such as `audit.*`. The copy has them empty.")]
    pub omit: BTreeSet<TablePattern> = BTreeSet::new(),
    #[schemars(description = "Folder of SQL files relative to the application source. They run in name order in an isolated server before `omit` empties its tables, \
        as an administrator from whom row-level security hides nothing.")]
    pub sanitize: Option<Folder> = None,
}

#[record(Default, Copy, PartialOrd, Ord)]
#[schemars(rename = "PostgresLimits", description = "Limits for the connections and the disk space of one PostgreSQL database.")]
pub struct Limits {
    #[schemars(description = "Extra direct connections reserved beyond one per app replica. Defaults to one.")]
    pub reserved_connections: u32 = 1,
    #[schemars(description = "Part of the free disk for temporary files of queries, divided among the sessions. By default, all databases share half of it.")]
    pub temp_files: Option<Fraction> = None,
    #[schemars(description = "Part of a table that may be unused space before maintenance rewrites it, beside its readers and writers. Defaults to 0.5.")]
    pub unused_space: Fraction = Fraction::HALF,
}

text! {
    ExtensionName(named "the name of an extension such as `vector` or `uuid-ossp`: at most 63 characters, with no `/` and single hyphens between other characters", EXTENSION, MAX_IDENTIFIER_LENGTH);
    TablePattern(named "a table such as `public.sessions` or tables such as `audit.*`: schema and name, where `*` stands for any characters", TABLE) like "audit.*";
    TableName(named "a table with its schema, such as `public.events`", TABLE) like "public.events";
    ExtensionVersion(named "the version of an extension such as `0.8.1`: any text with no `/` and single hyphens between other characters", EXTENSION);
}

crate::Rewrite! { ExtensionName, ExtensionVersion, Fraction, Partitioning, Renames, TableName, TablePattern }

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

#[record(PartialOrd, Ord)]
#[schemars(description = "SQL schema directory and reconciliation options.")]
pub struct Structure {
    #[schemars(description = "SQL directory relative to the application source.")]
    pub folder: Folder,
    #[schemars(description = "Longest time the app waits for a change of the schema. A change that finds no moment for its lock in that time tries again. Defaults to 3 seconds.")]
    pub lock_timeout: Duration = Duration::from_secs(const { NonZero::new(LOCK_TIMEOUT.as_secs().checked_cast().unwrap()).unwrap() }),
    #[schemars(description = "New names by the former identity of an object as a plan prints it, such as `public.orders.note` or `public.total(integer)`. While a release that knows the former name \
        can still run, both names work. Several former names can lead to one, for environments at different releases. Entries can stay after the rename.")]
    pub renames: Renames = Renames::new(),
    #[schemars(description = "Changes that lose data or show rows to more readers, by kind and with the objects as a plan names them. Others are refused.")]
    pub allow: BTreeMap<HazardKind, BTreeSet<String>> = BTreeMap::new(),
    #[schemars(description = "Tables partitioned by range whose partitions are created ahead of time and dropped by age. The SQL directory declares the table without partitions.")]
    pub partitions: BTreeMap<TableName, Partitioning> = BTreeMap::new(),
}

impl Structure {
    #[must_use]
    pub fn approved(&self) -> BTreeSet<Hazard> { self.allow.iter().flat_map(|(&kind, paths)| paths.iter().map(move |path| Hazard { kind, path: path.clone() })).collect() }

    #[must_use]
    pub fn partitioned(&self) -> BTreeMap<QualifiedName, Partitioning> {
        let tables = self.partitions.iter().filter_map(|(table, &partitioning)| Some((AsRef::<str>::as_ref(table).split_once('.')?, partitioning)));
        tables.map(|((schema, name), partitioning)| (QualifiedName { schema: schema.to_owned(), name: name.to_owned() }, partitioning)).collect()
    }
}

impl From<Folder> for Structure {
    fn from(folder: Folder) -> Self { Self { folder, .. } }
}

struct FolderOrStructure;

impl<'de> DeserializeAs<'de, Structure> for FolderOrStructure {
    #[expect(clippy::redundant_closure_for_method_calls, reason = "The method's own lifetimes bind too early for the visitor")]
    fn deserialize_as<D: Deserializer<'de>>(deserializer: D) -> Result<Structure, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("a folder of SQL, or `{ folder, lockTimeout, renames, allow, partitions }`")
            .string(|folder| Folder::try_new(folder).map(Structure::from).map_err(Error::custom))
            .map(|options| options.deserialize())
            .deserialize(deserializer)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn reserves_login(login: &str) -> bool { login == ADMINISTRATOR || login.starts_with("pg_") }

pub(crate) fn check_settings(at: Site, settings: &BTreeMap<String, SettingValue>) -> impl Iterator<Item = Refusal> {
    let spellings = grouped::<_, _, Vec<_>>(settings.keys().map(|name| (name.to_ascii_lowercase(), [name.as_str()])));
    spellings.into_iter().flat_map(move |(setting, names)| {
        let reason = match names.as_slice() {
            _ if is_reserved(&setting) => Some("belongs to the PostgreSQL service, which the engine configures".to_owned()),
            _ if setting.split('.').any(|part| part.parse::<VariableName>().is_err()) => Some("is not the name of a setting, such as `work_mem` or `auto_explain.log_min_duration`".to_owned()),
            [_, _, ..] => Some(format!("is stated in more than one spelling. PostgreSQL ignores case, so state `{setting}` once")),
            _ => None,
        };
        names.into_iter().filter_map(|name| Some(at.key(name).refuse(reason.clone()?))).collect_vec()
    })
}
