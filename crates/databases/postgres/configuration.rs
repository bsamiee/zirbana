use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::RetryableWithContext;
use itertools::Itertools;
use jiff::fmt::friendly::SpanPrinter;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::connection::pauses;
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

const STATED: &str = "
WITH files AS MATERIALIZED (
    SELECT lower(name) AS name, setting, applied FROM pg_file_settings WHERE sourcefile = current_setting('config_file')
), pending AS (
    SELECT lower(name) AS name, current_setting(name) AS running FROM pg_settings WHERE pending_restart AND EXISTS (SELECT FROM files)
)
SELECT coalesce(jsonb_object_agg(name, coalesce(running, setting)), '{}') FROM files LEFT JOIN pending USING (name) WHERE (applied OR running IS NOT NULL) AND name <> $1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SettingsFile<'file> {
    pub revision_setting: &'file str,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingChanges {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub reconnect: BTreeSet<String>,
    pub loaded: bool,
}

#[derive(Deserialize)]
struct Reading {
    system: u64,
    overridden: Vec<String>,
    unavailable: Vec<String>,
    errors: Vec<String>,
    stale: Option<String>,
    reload: BTreeSet<String>,
    restart: BTreeSet<String>,
    reconnect: BTreeSet<String>,
}

impl Reading {
    fn accepted(self) -> Result<Self, PostgresError> {
        self.errors.is_empty().ok_or_else(|| PostgresError::refused("server", format_args!("cannot use its configuration files: {}", self.errors.iter().format(", ")))).map(|()| self)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl SettingsFile<'_> {
    #[must_use]
    pub fn render(&self, inherited: &str, settings: &BTreeMap<String, String>) -> Vec<u8> {
        let literal = |value: &str| value.replace('\\', "\\\\").replace('\'', "''").replace('\n', "\\n").replace('\r', "\\r");
        let parameters = core::iter::once(("include_if_exists", inherited))
            .chain(settings.iter().map(|(name, value)| (name.as_str(), value.as_str())))
            .format_with("", |(name, value), out| out(&format_args!("{name} = '{}'\n", literal(value))));
        let body = parameters.to_string();
        let revision = hex::encode(hmac_sha256::Hash::hash(body.as_bytes()));
        format!("{body}{} = '{revision}'\n", self.revision_setting).into_bytes()
    }

    pub async fn plan(&self, connection: &mut PgConnection, desired: &BTreeMap<String, String>, recorded: Option<u64>) -> Result<SettingChanges, PostgresError> {
        let Reading { system: found, overridden, unavailable, errors, stale, reload, restart, reconnect } = self.read(connection, desired).await?;
        recorded.filter(|&expected| expected != found).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found }))?;
        let refusals = [
            (!overridden.is_empty()).then(|| format!("overrides {} in postgresql.auto.conf or on its command line", overridden.iter().format(", "))),
            (!unavailable.is_empty()).then(|| format!("cannot configure {}", unavailable.iter().format(", "))),
        ];
        let refusal = refusals.into_iter().flatten().join(", ");
        let changes = SettingChanges { reload, restart, reconnect, loaded: errors.is_empty() && stale.is_none() };
        refusal.is_empty().then_some(changes).ok_or_else(|| PostgresError::refused("server", refusal))
    }

    pub async fn stated(&self, connection: &mut PgConnection) -> Result<BTreeMap<String, String>, PostgresError> {
        let Json(settings) = sqlx::query_scalar(STATED).bind(self.revision_setting).fetch_one(connection).await?;
        Ok(settings)
    }

    pub async fn reload(&self, connection: &mut PgConnection, within: Duration) -> Result<(), PostgresError> {
        self.read(connection, const { &BTreeMap::new() }).await?.accepted()?;
        let signalled = sqlx::query_scalar::<_, bool>("SELECT pg_reload_conf()").fetch_one(&mut *connection).await?;
        signalled.ok_or_else(|| PostgresError::refused("server", "could not signal a reload of its configuration"))?;
        let loading = (|connection| self.loaded(connection, within)).retry(pauses(within)).when(|failure| matches!(failure, PostgresError::Refused { .. })).context(connection);
        loading.await.1
    }

    async fn loaded<'session>(&self, connection: &'session mut PgConnection, within: Duration) -> (&'session mut PgConnection, Result<(), PostgresError>) {
        let reading = self.read(connection, const { &BTreeMap::new() }).await.and_then(Reading::accepted);
        let overdue = |reason: String| {
            let within = SpanPrinter::new().unsigned_duration_to_string(&within);
            Err(PostgresError::refused("server", format_args!("did not load its configuration file within {within}, as {reason}")))
        };
        let loaded = reading.and_then(|Reading { stale, .. }| stale.map_or(Ok(()), overdue));
        (connection, loaded)
    }

    async fn read(&self, connection: &mut PgConnection, desired: &BTreeMap<String, String>) -> Result<Reading, PostgresError> {
        let Json(reading) = sqlx::query_scalar(include_str!("configuration.sql")).bind(Json(desired)).bind(self.revision_setting).fetch_one(connection).await?;
        Ok(reading)
    }
}

#[cfg(feature = "docker")]
#[must_use]
pub(crate) fn memory_settings(bytes: u64) -> [(&'static str, String); 3] {
    let kibibytes = bytes >> 10;
    let quarter = kibibytes / 4;
    let sizes = [("shared_buffers", quarter), ("effective_cache_size", quarter * 3), ("maintenance_work_mem", (kibibytes / 16).clamp(64 << 10, 2 << 20))];
    sizes.map(|(name, size)| (name, format!("{size}kB")))
}
