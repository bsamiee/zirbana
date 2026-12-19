use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use serde::{Deserialize, Serialize};

use super::{Extension, PIN, SPATIAL, Setting, setting_names};
use crate::{Pin, Service, grouped};

// --- [MODELS] --------------------------------------------------------------------------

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
    pub fn requested<'request>(requests: impl IntoIterator<Item = (&'request str, &'request BTreeSet<Extension>)>) -> Result<Self, String> {
        let requests = requests.into_iter().flat_map(|(database, extensions)| extensions.iter().map(move |extension| (extension.name(), [database])));
        let requested = grouped::<_, _, BTreeSet<_>>(requests);
        let spatial = requested
            .keys()
            .any(|name| matches!(*name, "postgis" | "postgis_raster" | "postgis_sfcgal" | "postgis_topology" | "pointcloud" | "pointcloud_postgis" | "pgrouting" | "h3" | "h3_postgis"));
        let libraries = requested
            .keys()
            .copied()
            .filter(|name| matches!(*name, "pg_cron" | "pg_net" | "pg_stat_statements" | "pg_textsearch" | "pg_tle" | "pg_ivm" | "pg_squeeze" | "pgactive" | "pgaudit" | "vchord"))
            .map(str::to_owned)
            .collect();
        let owners = [("pg_cron", "cron.database_name"), ("pg_net", "pg_net.database_name")];
        let (databases, conflicts): (BTreeMap<_, _>, Vec<_>) = owners
            .into_iter()
            .filter_map(|(name, key)| {
                let named = requested.get(name)?;
                Some(
                    named
                        .iter()
                        .exactly_one()
                        .map(|database| (key.to_owned(), (*database).to_owned()))
                        .map_err(|_| format!("{name} runs in one database per server, requested by {}", named.iter().format(", "))),
                )
            })
            .partition_result();
        conflicts.is_empty().then_some(Self { spatial, libraries, databases }).ok_or_else(|| conflicts.join(", "))
    }

    #[must_use]
    pub const fn dedicated(&self) -> bool { !self.databases.is_empty() }

    pub fn preserving(mut self, previous: Option<&Self>) -> Result<Self, String> {
        self.spatial |= previous.is_none_or(|installed| installed.spatial);
        if let Some(installed) = previous {
            self.libraries.extend(installed.libraries.iter().cloned());
            for (key, owner) in &installed.databases {
                let requested = self.databases.entry(key.clone()).or_insert_with(|| owner.clone());
                if requested != owner {
                    return Err(format!("{key} already belongs to retained database {owner}, but is requested for {requested}"));
                }
            }
        }
        Ok(self)
    }

    #[must_use]
    pub const fn image(&self) -> Pin { if self.spatial { const { Pin::published(SPATIAL).unwrap() } } else { const { Pin::published(PIN).unwrap() } } }

    #[must_use]
    pub const fn worker_restart_settings() -> &'static [&'static str] { &["pg_net.database_name", "pg_net.username"] }

    pub fn parameters(&self, settings: &BTreeMap<String, Setting>) -> Result<BTreeMap<String, String>, String> {
        const OWNED: &[&str] =
            &["port", "listen_addresses", "unix_socket_directories", "data_directory", "config_file", "hba_file", "ident_file", "include", "include_if_exists", "include_dir", "zirbana.revision"];
        let mut values = setting_names(settings)?.into_iter().map(|(key, value)| (key, value.to_string())).collect::<BTreeMap<_, _>>();
        let malformed = values
            .iter()
            .filter(|(key, value)| {
                value.contains('\0')
                    || key.split('.').any(|segment| !segment.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_') || !segment.bytes().all(|ch| ch.is_ascii_alphanumeric() || ch == b'_'))
            })
            .map(|(name, _)| format!("{name:?}"))
            .join(", ");
        if !malformed.is_empty() {
            return Err(format!("invalid PostgreSQL configuration entry {malformed}"));
        }
        let reserved = values.keys().filter(|key| OWNED.contains(&key.as_str())).join(", ");
        if !reserved.is_empty() {
            return Err(format!("PostgreSQL service owns {reserved}"));
        }
        self.databases.iter().try_for_each(|(key, database)| {
            let configured = values.entry(key.clone()).or_insert_with(|| database.clone());
            (configured == database).then_some(()).ok_or_else(|| format!("{key} names {configured}, but the extension belongs to {database}"))
        })?;
        let plugins = ["pg_squeeze", "pgactive"].into_iter().filter(|name| self.libraries.contains(*name));
        if plugins.clone().next().is_some() {
            let output = values.entry("output_plugin_libraries".to_owned()).or_insert_with(|| "pgoutput, test_decoding".to_owned());
            extend_libraries(output, plugins);
        }
        if self.libraries.contains("pgactive") {
            let wal = values.entry("wal_level".to_owned()).or_insert_with(|| "logical".to_owned());
            if !wal.eq_ignore_ascii_case("logical") {
                return Err("pgactive requires wal_level=logical".to_owned());
            }
            let enabled = values.entry("track_commit_timestamp".to_owned()).or_insert_with(|| "on".to_owned());
            if !matches!(enabled.to_ascii_lowercase().as_str(), "true" | "on" | "1" | "yes") {
                return Err("pgactive requires track_commit_timestamp=on".to_owned());
            }
        } else if self.libraries.contains("pg_squeeze") && values.get("wal_level").is_some_and(|wal| wal.eq_ignore_ascii_case("minimal")) {
            return Err("pg_squeeze requires wal_level=replica or logical".to_owned());
        }
        if !self.libraries.is_empty() {
            let preload = values.entry("shared_preload_libraries".to_owned()).or_default();
            extend_libraries(preload, self.libraries.iter().map(String::as_str));
        }
        Ok(values)
    }

    pub fn configure(&self, service: &mut Service, settings: &BTreeMap<String, Setting>) -> Result<(), String> {
        let arguments = self.parameters(settings)?;
        service.command.extend(arguments.into_iter().flat_map(|(name, value)| ["-c".to_owned(), format!("{name}={value}")]));
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn extend_libraries<'name>(value: &mut String, required: impl Iterator<Item = &'name str>) {
    let mut quoted = false;
    let explicit = value
        .split(|character| {
            quoted ^= character == '"';
            character == ',' && !quoted
        })
        .map(|name| {
            let name = name.trim_ascii();
            name.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')).unwrap_or(name)
        })
        .collect::<BTreeSet<_>>();
    let additional = required.filter(|name| !explicit.contains(name)).join(",");
    if !additional.is_empty() {
        if value.trim_ascii().is_empty() {
            value.clear();
        } else {
            value.push(',');
        }
        value.push_str(&additional);
    }
}
