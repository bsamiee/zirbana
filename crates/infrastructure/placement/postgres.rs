use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use itertools::Itertools;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::app::source::ImageDigest;
use zirbana::errors::grouped;
use zirbana::resource::postgres::{Extension, InvalidSetting, InvalidSettings, Setting, check_settings};

use crate::catalog::{IMAGES, ServiceEngine};
use crate::errors::none;

// --- [VALUES] --------------------------------------------------------------------------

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

pub(crate) const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const IDLE_IN_TRANSACTION: (&str, &str) = ("idle_in_transaction_session_timeout", "1min");

pub const POOLER: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();

pub(crate) const PORTS: [NonZero<u16>; 2] = [PORT, POOLER_PORT];

#[expect(clippy::expect_used, reason = "The bundled TOML table names each extension's requirement once")]
static EXTENSIONS: LazyLock<BTreeMap<String, Requirement>> = LazyLock::new(|| toml::from_str(include_str!("extensions.toml")).expect("a table of extension requirements"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
    Reader,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Requirement {
    Preload,
    Worker(String),
    Spatial,
    Unavailable,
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
    pub fn requested<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Self, InvalidSettings> {
        let requests = requests.into_iter().flat_map(|(database, extensions)| extensions.iter().map(move |extension| (extension.name(), [database])));
        let required = grouped::<_, _, BTreeSet<_>>(requests).into_iter().filter_map(|(name, databases)| Some((name, EXTENSIONS.get(name)?, databases))).collect_vec();
        let spatial = required.iter().any(|(_, requirement, _)| matches!(requirement, Requirement::Spatial));
        let libraries = required.iter().filter(|(_, requirement, _)| matches!(requirement, Requirement::Preload | Requirement::Worker(_))).map(|(name, ..)| (*name).to_owned()).collect();
        let owned = required.into_iter().filter_map(|(name, requirement, databases)| match requirement {
            Requirement::Worker(setting) => Some(
                databases
                    .iter()
                    .exactly_one()
                    .map(|database| (setting.clone(), (*database).to_owned()))
                    .map_err(|several| InvalidSetting { name: setting.clone(), reason: format!("names one database of a server, requested by {}", several.format(", ")).into() }),
            ),
            Requirement::Unavailable => Some(Err(unavailable(name))),
            Requirement::Preload | Requirement::Spatial => None,
        });
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = owned.partition_result();
        none(conflicts).map_err(InvalidSettings)?;
        Ok(Self { spatial, libraries, databases })
    }

    #[must_use]
    pub const fn dedicated(&self) -> bool { !self.databases.is_empty() }

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, InvalidSettings> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        self.libraries.extend(previous.into_iter().flat_map(|installed| installed.libraries.iter().cloned()));
        let conflicts = previous.into_iter().flat_map(|installed| &installed.databases).filter_map(|(key, owner)| {
            let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
            (requested != owner).then(|| InvalidSetting { name: key.clone(), reason: format!("already belongs to retained database {owner}, but is requested for {requested}").into() })
        });
        let missing = self.libraries.iter().filter(|name| matches!(EXTENSIONS.get(*name), Some(Requirement::Unavailable))).map(|name| unavailable(name));
        none(conflicts.chain(missing)).map_err(InvalidSettings)?;
        Ok(self)
    }

    #[must_use]
    #[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
    pub fn image(&self) -> ImageDigest { if self.spatial { IMAGES.get("postgres_spatial").expect("a published OCI image") } else { ServiceEngine::Postgres.image() }.clone() }

    pub fn parameters(&self, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, InvalidSettings> {
        let stated = settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect::<BTreeMap<_, _>>();
        let setting = |name: &str| stated.get(name).map(|value| value.trim_ascii());
        let (active, squeeze) = (self.libraries.contains("pgactive"), self.libraries.contains("pg_squeeze"));
        let owned = self.databases.iter().filter_map(|(key, database)| {
            let configured = stated.get(key).filter(|configured| *configured != database)?;
            Some(InvalidSetting { name: key.clone(), reason: format!("names {configured}, but the extension belongs to {database}").into() })
        });
        let replication = [
            (active && setting("wal_level").is_some_and(|wal| !wal.eq_ignore_ascii_case("logical"))).then_some(("wal_level", "must be `logical` for pgactive")),
            (active && setting("track_commit_timestamp").is_some_and(|enabled| !pg_bool_true(enabled))).then_some(("track_commit_timestamp", "must be `on` for pgactive")),
            (squeeze && !active && setting("wal_level").is_some_and(|wal| wal.eq_ignore_ascii_case("minimal"))).then_some(("wal_level", "must be `replica` or `logical` for pg_squeeze")),
        ];
        let decoders = [(active, "pgactive"), (squeeze, "pg_squeeze")].into_iter().filter_map(|(loaded, library)| loaded.then_some(library)).collect_vec();
        let loaded = [("output_plugin_libraries", "pgoutput,test_decoding", decoders), ("shared_preload_libraries", "", self.libraries.iter().map(String::as_str).collect())];
        let loaded = loaded.into_iter().filter(|(.., added)| !added.is_empty()).map(|(name, supplied, added)| (name, setting(name).unwrap_or(supplied), added)).collect_vec();
        let quoted = loaded.iter().filter(|(_, listed, _)| listed.contains('"')).map(|(name, ..)| (*name, "must list library names without quotes when an extension adds its own"));
        let refused = replication.into_iter().flatten().chain(quoted).map(|(name, reason)| InvalidSetting { name: name.to_owned(), reason: reason.into() });
        none(check_settings(settings).chain(owned).chain(refused)).map_err(InvalidSettings)?;

        let replicated = [("wal_level", "logical"), ("track_commit_timestamp", "on")].into_iter().filter(|_| active);
        let defaults = replicated.chain([IDLE_IN_TRANSACTION]).chain(self.databases.iter().map(|(key, database)| (key.as_str(), database.as_str())));
        let libraries = loaded.iter().map(|(name, listed, added)| {
            let listed = listed.split(',').map(str::trim_ascii).filter(|library| !library.is_empty());
            ((*name).to_owned(), listed.chain(added.iter().copied()).unique().join(","))
        });
        Ok(defaults.map(|(name, value)| (name.to_owned(), value.to_owned())).chain(stated.clone()).chain(libraries).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unavailable(name: &str) -> InvalidSetting {
    InvalidSetting { name: "shared_preload_libraries".to_owned(), reason: format!("requires the `{name}` library, which the bundled PostgreSQL images do not contain").into() }
}

#[must_use]
pub fn engine_role(native_name: &str, role: EngineRole) -> String { format!("{native_name}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
        EngineRole::Reader => "_read",
    }
}

fn pg_bool_true(value: &str) -> bool { ["true", "tru", "tr", "t", "yes", "ye", "y", "on", "1"].iter().any(|word| value.eq_ignore_ascii_case(word)) }
