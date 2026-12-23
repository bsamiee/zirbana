use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use itertools::Itertools;
use serde::{Deserialize, Serialize};

use crate::errors::PostgresError;
use crate::tools::{ToolSession, Tools, decode};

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

const LOADED: &str = "
SELECT coalesce(bool_and(setting = current_setting(:'revision', true) AND applied), false)
FROM pg_file_settings WHERE sourcefile = current_setting('config_file') AND name = :'revision'";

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

    pub async fn plan<T: Tools>(&self, session: ToolSession<'_, T>, desired: &BTreeMap<String, String>, system: Option<u64>) -> Result<SettingChanges, T::Failure> {
        #[derive(Deserialize)]
        struct Answer {
            system: u64,
            overridden: Vec<String>,
            unavailable: Vec<String>,
            #[serde(flatten)]
            changes: SettingChanges,
        }
        let answer = self.query(session, include_str!("configuration.sql"), &["-v", &format!("desired={}", serde_json::json!(desired))]).await?;
        let Answer { system: found, overridden, unavailable, changes } = decode(&answer).map_err(|source| PostgresError::Decode { tool: "psql", source })?;
        let refusals = [
            system.filter(|expected| *expected != found).map(|expected| format!("is cluster {found} in place of the recorded cluster {expected}")),
            (!overridden.is_empty()).then(|| format!("overrides {} in postgresql.auto.conf", overridden.iter().format(", "))),
            (!unavailable.is_empty()).then(|| format!("cannot configure {}", unavailable.iter().format(", "))),
        ];
        let refusal = refusals.into_iter().flatten().join(", ");
        refusal.is_empty().then_some(changes).ok_or_else(|| PostgresError::refused("server", refusal).into())
    }

    async fn query<T: Tools>(&self, session: ToolSession<'_, T>, sql: &str, options: &[&str]) -> Result<Vec<u8>, T::Failure> {
        let revision = format!("revision={}", self.revision_setting);
        session.psql(sql.as_bytes(), &[&["-v", &revision], options].concat()).await
    }

    pub async fn is_loaded<T: Tools>(&self, session: ToolSession<'_, T>) -> Result<bool, T::Failure> { Ok(self.query(session, LOADED, &[]).await?.trim_ascii() == b"t") }

    pub async fn reload<T: Tools>(&self, session: ToolSession<'_, T>, within: Duration) -> Result<(), T::Failure> {
        session.psql(RELOAD.as_bytes(), &[]).await?;
        let loaded = async || self.is_loaded(session).await.map_err(Some)?.then_some(()).ok_or(None);
        let delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times();
        let settled = tokio::time::timeout(within, loaded.retry(delays).when(Option::is_none)).await;
        settled.unwrap_or(Err(None)).map_err(|failure| failure.unwrap_or_else(|| PostgresError::NotLoaded(within).into()))
    }
}
