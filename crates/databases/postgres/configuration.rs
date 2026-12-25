use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::fmt::friendly::SpanPrinter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use sqlx::types::Json;
use tokio::time::sleep;

use crate::connection::pauses;
use crate::errors::PostgresError;
use crate::installation::REVISION;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingChanges {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub reconnect: BTreeSet<String>,
    #[serde(default)]
    pub loaded: bool,
    #[serde(default, skip_serializing)]
    pub outdated: Vec<i32>,
}

#[derive(Deserialize)]
struct Reading {
    system: u64,
    overridden: Vec<String>,
    unavailable: Vec<String>,
    errors: Vec<String>,
    stale: Option<String>,
    #[serde(flatten)]
    changes: SettingChanges,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn render(inherited: &str, settings: &BTreeMap<String, String>) -> Vec<u8> {
    let literal = |value: &str| value.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r");
    let parameters = core::iter::once(("include_if_exists", inherited)).chain(settings.iter().map(|(name, value)| (name.as_str(), value.as_str())));
    let body = parameters.map(|(name, value)| format!("{name} = '{}'\n", literal(value))).join("");
    let revision = hex::encode(Sha256::digest(&body));
    format!("{body}{REVISION} = '{revision}'\n").into_bytes()
}

pub async fn plan(connection: &mut PgConnection, desired: &BTreeMap<String, String>, recorded: Option<u64>) -> Result<SettingChanges, PostgresError> {
    let Reading { system: found, overridden, unavailable, errors, stale, changes } = read(connection, desired).await?;
    recorded.filter(|&expected| expected != found).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found }))?;
    let refusals = [
        (!overridden.is_empty()).then(|| format!("overrides {} in postgresql.auto.conf or on its command line", overridden.iter().format(", "))),
        (!unavailable.is_empty()).then(|| format!("cannot configure {}", unavailable.iter().format(", "))),
    ];
    let refusal = refusals.into_iter().flatten().join(", ");
    refusal.is_empty().ok_or_else(|| PostgresError::refused("server", refusal))?;
    Ok(SettingChanges { loaded: errors.is_empty() && stale.is_none(), ..changes })
}

pub async fn stated(connection: &mut PgConnection) -> Result<BTreeMap<String, String>, PostgresError> {
    let settings = sqlx::query_scalar::<_, Json<_>>(
        "WITH files AS MATERIALIZED (
             SELECT lower(name) AS name, setting, applied FROM pg_file_settings WHERE sourcefile = current_setting('config_file')
         ), pending AS (
             SELECT lower(name) AS name, current_setting(name) AS running FROM pg_settings WHERE pending_restart AND EXISTS (SELECT FROM files)
         )
         SELECT coalesce(jsonb_object_agg(name, coalesce(running, setting)), '{}') FROM files LEFT JOIN pending USING (name)
         WHERE (applied OR running IS NOT NULL) AND name <> $1",
    );
    Ok(settings.bind(REVISION).fetch_one(connection).await?.0)
}

pub async fn reload(connection: &mut PgConnection, within: Duration) -> Result<Vec<i32>, PostgresError> {
    let usable = |errors: &[String]| errors.is_empty().ok_or_else(|| PostgresError::refused("server", format_args!("cannot use its configuration files: {}", errors.iter().format(", "))));
    usable(&read(connection, const { &BTreeMap::new() }).await?.errors)?;
    let signalled = sqlx::query_scalar::<_, bool>("SELECT pg_reload_conf()").fetch_one(&mut *connection).await?;
    signalled.ok_or_else(|| PostgresError::refused("server", "could not signal a reload of its configuration"))?;
    let overdue = |reason: String| {
        let within = SpanPrinter::new().unsigned_duration_to_string(&within);
        PostgresError::refused("server", format_args!("did not load its configuration file within {within}, as {reason}"))
    };
    let mut pauses = pauses(within);
    loop {
        let Reading { errors, stale, changes, .. } = read(connection, const { &BTreeMap::new() }).await?;
        let loaded = usable(&errors).and_then(|()| stale.map_or(Ok(changes.outdated), |reason| Err(overdue(reason))));
        match (loaded, pauses.next()) {
            (Err(_), Some(pause)) => sleep(pause).await,
            (settled, _) => break settled,
        }
    }
}

async fn read(connection: &mut PgConnection, desired: &BTreeMap<String, String>) -> Result<Reading, PostgresError> {
    let Json(reading) = sqlx::query_scalar(include_str!("configuration.sql")).bind(Json(desired)).bind(REVISION).fetch_one(connection).await?;
    Ok(reading)
}
