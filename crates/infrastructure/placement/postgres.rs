use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use strum::VariantArray;
use zirbana::app::source::ImageDigest;
use zirbana::errors::grouped;
use zirbana::resource::postgres::{Extension, InvalidSetting, InvalidSettings, Setting, check_settings};

use crate::catalog::{IMAGES, ServiceEngine};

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

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
    Reader,
}

#[derive(Clone, Copy)]
enum ExtensionRequirement {
    Installed,
    Spatial,
    Preload,
    Worker(&'static str),
}

impl From<&str> for ExtensionRequirement {
    fn from(name: &str) -> Self {
        match name {
            "pg_cron" => Self::Worker("cron.database_name"),
            "pg_net" => Self::Worker("pg_net.database_name"),
            "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" | "pointcloud" | "pointcloud_postgis" | "pgrouting" | "h3" | "h3_postgis" => Self::Spatial,
            "timescaledb" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pg_ivm" | "pg_squeeze" | "pgactive" | "pgaudit" | "vchord" => Self::Preload,
            _ => Self::Installed,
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
    pub fn requested<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Self, InvalidSettings> {
        let requests = requests.into_iter().flat_map(|(database, extensions)| extensions.iter().map(move |extension| (extension.name(), [database])));
        let requested = grouped::<_, _, BTreeSet<_>>(requests);
        let requirements = requested.iter().map(|(&name, databases)| (name, ExtensionRequirement::from(name), databases));
        let spatial = requirements.clone().any(|(_, requirement, _)| matches!(requirement, ExtensionRequirement::Spatial));
        let libraries =
            requirements.clone().filter(|(_, requirement, _)| matches!(requirement, ExtensionRequirement::Preload | ExtensionRequirement::Worker(_))).map(|(name, _, _)| name.to_owned()).collect();
        let workers = requirements.filter_map(|(_, requirement, databases)| match requirement {
            ExtensionRequirement::Worker(setting) => Some((setting, databases)),
            ExtensionRequirement::Installed | ExtensionRequirement::Spatial | ExtensionRequirement::Preload => None,
        });
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = workers
            .map(|(setting, databases)| match databases.iter().exactly_one() {
                Ok(database) => Ok((setting.to_owned(), (*database).to_owned())),
                Err(several) => Err(InvalidSetting { name: setting.to_owned(), reason: format!("names one database of a server, requested by {}", several.format(", ")).into() }),
            })
            .partition_result();
        NEVec::try_from_vec(conflicts).map_or(Ok(Self { spatial, libraries, databases }), |conflicts| Err(InvalidSettings(conflicts)))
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
        NEVec::try_from_vec(conflicts.collect()).map_or(Ok(self), |conflicts| Err(InvalidSettings(conflicts)))
    }

    #[must_use]
    #[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
    pub fn image(&self) -> ImageDigest { if self.spatial { IMAGES.get("postgres_spatial").expect("a published OCI image") } else { ServiceEngine::Postgres.image() }.clone() }

    pub fn parameters(&self, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, InvalidSettings> {
        let mut values = settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect::<BTreeMap<_, _>>();
        let (active, squeeze) = (self.libraries.contains("pgactive"), self.libraries.contains("pg_squeeze"));
        let states = |name: &str, refuses: &dyn Fn(&str) -> bool| values.get(name).is_some_and(|value| refuses(value.trim_ascii()));
        let owned = self.databases.iter().filter_map(|(key, database)| {
            let configured = values.get(key).filter(|configured| *configured != database)?;
            Some(InvalidSetting { name: key.clone(), reason: format!("names {configured}, but the extension belongs to {database}").into() })
        });
        let replication = [
            ("wal_level", "must be `logical` for pgactive", active && states("wal_level", &|wal| !wal.eq_ignore_ascii_case("logical"))),
            ("track_commit_timestamp", "must be `on` for pgactive", active && states("track_commit_timestamp", &|enabled| !pg_bool_true(enabled))),
            ("wal_level", "must be `replica` or `logical` for pg_squeeze", squeeze && !active && states("wal_level", &|wal| wal.eq_ignore_ascii_case("minimal"))),
        ];
        let replication = replication.into_iter().filter(|(.., refused)| *refused).map(|(name, reason, _)| InvalidSetting { name: name.to_owned(), reason: reason.into() });
        NEVec::try_from_vec(check_settings(settings).chain(owned).chain(replication).collect()).map_or(Ok(()), |problems| Err(InvalidSettings(problems)))?;
        values.entry(IDLE_IN_TRANSACTION.0.to_owned()).or_insert_with(|| IDLE_IN_TRANSACTION.1.to_owned());
        self.databases.iter().for_each(|(key, database)| {
            values.entry(key.clone()).or_insert_with(|| database.clone());
        });
        active.then(|| {
            values.entry("wal_level".to_owned()).or_insert_with(|| "logical".to_owned());
            values.entry("track_commit_timestamp".to_owned()).or_insert_with(|| "on".to_owned());
        });
        (active || squeeze).then(|| {
            let output = values.entry("output_plugin_libraries".to_owned()).or_insert_with(|| "pgoutput, test_decoding".to_owned());
            extend_libraries(output, [(active, "pgactive"), (squeeze, "pg_squeeze")].into_iter().filter_map(|(required, library)| required.then_some(library)));
        });
        if !self.libraries.is_empty() {
            let preload = values.entry("shared_preload_libraries".to_owned()).or_default();
            extend_libraries(preload, self.libraries.iter().map(String::as_str));
        }
        Ok(values)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn extend_libraries<'name>(value: &mut String, required: impl Iterator<Item = &'name str>) {
    let mut quoted = false;
    let additional = {
        let explicit = value
            .split(|character| {
                quoted ^= character == '"';
                character == ',' && !quoted
            })
            .map(|raw| {
                let name = raw.trim_ascii();
                let name = name.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(name);
                name.strip_prefix("$libdir/").unwrap_or(name)
            })
            .collect::<BTreeSet<_>>();
        required.filter(|&name| !explicit.contains(name)).join(",")
    };
    if !additional.is_empty() {
        let len = if quoted { value.len() } else { value.trim_end_matches(|character: char| character.is_ascii_whitespace() || character == ',').len() };
        value.truncate(len);
        if !value.is_empty() {
            value.push(',');
        }
        value.push_str(&additional);
    }
}
