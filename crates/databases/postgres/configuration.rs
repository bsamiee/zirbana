use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::fmt::friendly::SpanPrinter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, types::Json};

use crate::{errors::PostgresError, installation::REVISION, server::poll};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct SettingChanges {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub reconnect: BTreeSet<String>,
    #[serde(default, rename = "afterReplay", skip_serializing_if = "BTreeSet::is_empty")]
    pub after_replay: BTreeSet<String>,
    #[serde(default)]
    pub loaded: bool,
}

#[derive(Deserialize)]
struct Reading {
    overridden: Vec<String>,
    unavailable: Vec<String>,
    errors: Vec<String>,
    stale: Option<String>,
    configured: BTreeMap<String, String>,
    #[cfg(feature = "docker")]
    outdated: Vec<i32>,
    #[serde(flatten)]
    changes: SettingChanges,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn lines<'setting>(settings: impl IntoIterator<Item = (&'setting str, &'setting str)>) -> String {
    let literal = |value: &str| value.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r");
    settings.into_iter().map(|(name, value)| format!("{name} = '{}'\n", literal(value))).join("")
}

pub(crate) fn render(inherited: &[&str], settings: &BTreeMap<String, String>, overriding: &[&str]) -> Vec<u8> {
    let [inherited, overriding] = [inherited, overriding].map(|files| files.iter().map(|&file| ("include_if_exists", file)));
    let body = lines(inherited.chain(settings.iter().map(|(name, value)| (name.as_str(), value.as_str()))).chain(overriding));
    let revision = hex::encode(Sha256::digest(&body));
    format!("{body}{REVISION} = '{revision}'\n").into_bytes()
}

pub(crate) async fn plan(connection: &mut PgConnection, desired: &BTreeMap<String, String>) -> Result<SettingChanges, PostgresError> {
    let Reading { overridden, unavailable, errors, stale, changes, .. } = read(connection, desired).await?;
    let refusals = [
        (!overridden.is_empty()).then(|| format!("overrides {} in postgresql.auto.conf or on its command line", overridden.iter().format(", "))),
        (!unavailable.is_empty()).then(|| format!("cannot configure {}", unavailable.iter().format(", "))),
    ];
    PostgresError::unless("server", refusals.into_iter().flatten())?;
    Ok(SettingChanges { loaded: errors.is_empty() && stale.is_none(), ..changes })
}

pub(crate) async fn configured_settings(connection: &mut PgConnection) -> Result<BTreeMap<String, String>, PostgresError> { Ok(read(connection, const { &BTreeMap::new() }).await?.configured) }

pub(crate) async fn reload(connection: &mut PgConnection, within: Duration) -> Result<(), PostgresError> {
    let usable = |errors: &[String]| errors.is_empty().ok_or_else(|| PostgresError::refused("server", format_args!("cannot use its configuration files: {}", errors.iter().format(", "))));
    usable(&read(connection, const { &BTreeMap::new() }).await?.errors)?;
    let signalled = sqlx::query_scalar::<_, bool>("SELECT pg_reload_conf()").fetch_one(&mut *connection).await?;
    signalled.ok_or_else(|| PostgresError::refused("server", "could not signal a reload of its configuration"))?;
    let overdue = |reason: String| {
        let within = SpanPrinter::new().unsigned_duration_to_string(&within);
        PostgresError::refused("server", format_args!("did not load its configuration file within {within}, as {reason}"))
    };
    let loading = poll(within, async || {
        let Reading { errors, stale, .. } = read(connection, const { &BTreeMap::new() }).await?;
        Ok(usable(&errors).and_then(|()| stale.map_or(Ok(()), |reason| Err(overdue(reason)))))
    });
    loading.await?.map_err(|pending| pending.unwrap_or_else(|| overdue("it does not answer".to_owned())))
}

#[cfg(feature = "docker")]
pub(crate) async fn outdated(connection: &mut PgConnection) -> Result<Vec<i32>, PostgresError> { Ok(read(connection, const { &BTreeMap::new() }).await?.outdated) }

async fn read(connection: &mut PgConnection, desired: &BTreeMap<String, String>) -> Result<Reading, PostgresError> {
    Ok(sqlx::query_scalar::<_, Json<Reading>>(include_str!("configuration.sql")).bind(Json(desired)).bind(REVISION).fetch_one(connection).await?.0)
}
