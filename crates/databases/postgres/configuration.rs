use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use sqlx::types::Json;

use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

const RELOAD: &str = "
DO $reload$
DECLARE reason text;
BEGIN
    SELECT string_agg(format('%s:%s %s %s', sourcefile, sourceline, name, error), E'\n')
    INTO reason FROM pg_file_settings WHERE error IS NOT NULL;
    IF reason IS NOT NULL THEN RAISE EXCEPTION '%', reason; END IF;
    IF NOT pg_reload_conf() THEN RAISE EXCEPTION 'PostgreSQL could not reload configuration'; END IF;
END
$reload$";

const LOADED: &str = "SELECT coalesce(bool_and(setting = current_setting($1, true) AND applied), false)
FROM pg_file_settings WHERE sourcefile = current_setting('config_file') AND name = $1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct SettingsFile<'file> {
    pub revision_setting: &'file str,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SettingChanges {
    pub reload: BTreeSet<String>,
    pub restart: BTreeSet<String>,
    pub reconnect: BTreeSet<String>,
    pub loaded: bool,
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
        #[derive(Deserialize)]
        struct Answer {
            system: u64,
            overridden: Vec<String>,
            unavailable: Vec<String>,
            #[serde(flatten)]
            changes: SettingChanges,
        }
        let answer = sqlx::query_scalar::<_, Json<Answer>>(include_str!("configuration.sql")).bind(Json(desired)).bind(self.revision_setting).fetch_one(connection).await?;
        let Json(Answer { system: found, overridden, unavailable, changes }) = answer;
        recorded.filter(|&expected| expected != found).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found }))?;
        let refusals = [
            (!overridden.is_empty()).then(|| format!("overrides {} in postgresql.auto.conf", overridden.iter().format(", "))),
            (!unavailable.is_empty()).then(|| format!("cannot configure {}", unavailable.iter().format(", "))),
        ];
        let refusal = refusals.into_iter().flatten().join(", ");
        refusal.is_empty().then_some(changes).ok_or_else(|| PostgresError::refused("server", refusal))
    }

    pub async fn stated(&self, connection: &mut PgConnection) -> Result<BTreeMap<String, String>, PostgresError> {
        let stated = "SELECT coalesce(jsonb_object_agg(name, setting), '{}') FROM pg_file_settings WHERE applied AND sourcefile = current_setting('config_file') AND name <> $1";
        let Json(settings) = sqlx::query_scalar(stated).bind(self.revision_setting).fetch_one(connection).await?;
        Ok(settings)
    }

    pub async fn is_loaded(&self, connection: &mut PgConnection) -> Result<bool, PostgresError> { Ok(sqlx::query_scalar(LOADED).bind(self.revision_setting).fetch_one(connection).await?) }

    pub async fn reload(&self, connection: &mut PgConnection, within: Duration) -> Result<(), PostgresError> {
        sqlx::raw_sql(RELOAD).execute(&mut *connection).await?;
        let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
        let loading = async {
            while !self.is_loaded(connection).await? {
                tokio::time::sleep(delays.next().unwrap_or_default()).await;
            }
            Ok(())
        };
        tokio::time::timeout(within, loading).await.unwrap_or_else(|_| Err(PostgresError::refused("server", format_args!("did not load its configuration file within {within:?}"))))
    }
}

#[cfg(feature = "docker")]
#[must_use]
pub(crate) fn memory_settings(bytes: u64) -> [(&'static str, String); 3] {
    let kibibytes = bytes >> 10;
    let shared = (kibibytes / 4).max(128 << 10);
    [("shared_buffers", shared), ("effective_cache_size", shared * 3), ("maintenance_work_mem", (kibibytes / 16).clamp(64 << 10, 2 << 20))].map(|(name, size)| (name, format!("{size}kB")))
}
