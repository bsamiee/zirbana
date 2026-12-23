use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use backon::{BackoffBuilder, ExponentialBuilder};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection};

use crate::connection::{ADMINISTRATOR, query_error};
use crate::errors::PostgresError;
use crate::tools::{ToolSession, Tools, decode};

// --- [VALUES] --------------------------------------------------------------------------

const RESTART_ONLY: &[&str] = &["session_preload_libraries", "local_preload_libraries", "pg_net.database_name", "pg_net.username"];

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

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("cluster {found} differs from recorded cluster {expected} for PostgreSQL server `{server}`")]
    ClusterMismatch { server: String, expected: u64, found: u64 },
    #[error("postgresql.auto.conf on `{server}` overrides {}", settings.iter().format(", "))]
    Overridden { server: String, settings: NEVec<String> },
    #[error("PostgreSQL server `{server}` cannot configure {}", settings.iter().format(", "))]
    Unavailable { server: String, settings: NEVec<String> },
    #[error("PostgreSQL did not load its configuration file within {0:?}")]
    NotLoaded(Duration),
    #[error("could not decode the settings PostgreSQL reported")]
    Decode(#[from] serde_path_to_error::Error<serde_json::Error>),
}

#[derive(Debug, Clone, Copy)]
pub struct SettingsFile<'file> {
    pub revision_setting: &'file str,
}

#[derive(Debug, Deserialize)]
pub struct ServerSettings {
    system: u64,
    declared: BTreeMap<String, String>,
    contexts: BTreeMap<String, SettingContext>,
    overrides: BTreeSet<String>,
    pending: BTreeSet<String>,
    loaded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum SettingContext {
    Internal,
    Postmaster,
    Sighup,
    SuperuserBackend,
    Backend,
    Superuser,
    User,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Serialize)]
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

    fn statement(&self, sql: &str) -> String { sql.replace(":'revision'", &format!("'{}'", self.revision_setting.replace('\'', "''"))) }

    pub async fn observe(&self, connection: &mut PgConnection) -> Result<ServerSettings, PostgresError> {
        sqlx::query_scalar::<_, Json<ServerSettings>>(AssertSqlSafe(self.statement(include_str!("configuration.sql"))))
            .fetch_one(connection)
            .await
            .map(|Json(settings)| settings)
            .map_err(query_error(ADMINISTRATOR, ADMINISTRATOR))
    }

    pub async fn read<T: Tools>(&self, session: ToolSession<'_, T>) -> Result<ServerSettings, T::Failure> {
        let answer = session.psql(self.statement(include_str!("configuration.sql")).as_bytes(), &[]).await?;
        ServerSettings::decode(&answer).map_err(|error| PostgresError::from(error).into())
    }

    pub async fn is_loaded<T: Tools>(&self, session: ToolSession<'_, T>) -> Result<bool, T::Failure> { Ok(session.psql(self.statement(LOADED).as_bytes(), &[]).await?.trim_ascii() == b"t") }

    pub async fn reload<T: Tools>(&self, session: ToolSession<'_, T>, within: Duration) -> Result<(), T::Failure> {
        session.psql(RELOAD.as_bytes(), &[]).await?;
        let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
        let loaded = tokio::time::timeout(within, async {
            while !self.is_loaded(session).await? {
                tokio::time::sleep(delays.next().unwrap_or(within)).await;
            }
            Ok(())
        });
        loaded.await.unwrap_or_else(|_| Err(PostgresError::from(SettingsError::NotLoaded(within)).into()))
    }
}

impl ServerSettings {
    pub fn decode(answer: &[u8]) -> Result<Self, SettingsError> { Ok(decode(answer)?) }

    pub fn plan(self, file: SettingsFile<'_>, server: &str, desired: &BTreeMap<String, String>, expected: Option<u64>) -> Result<SettingChanges, SettingsError> {
        let Self { system, declared, contexts, overrides, mut pending, loaded } = self;
        match expected {
            Some(expected) if expected != system => return Err(SettingsError::ClusterMismatch { server: server.to_owned(), expected, found: system }),
            _ => (),
        }
        let replaced = overrides.into_iter().filter(|name| name == file.revision_setting || desired.contains_key(name)).collect();
        NEVec::try_from_vec(replaced).map_or(Ok(()), |settings| Err(SettingsError::Overridden { server: server.to_owned(), settings }))?;
        let changed = desired.keys().merge(declared.keys()).dedup().filter(|key| declared.get(*key) != desired.get(*key));
        let unsupported = changed
            .clone()
            .filter(|name| match contexts.get(*name) {
                Some(SettingContext::Internal | SettingContext::Unknown) => desired.contains_key(*name),
                None => desired.contains_key(*name) && !name.contains('.'),
                Some(_) => false,
            })
            .cloned()
            .collect();
        NEVec::try_from_vec(unsupported).map_or(Ok(()), |settings| Err(SettingsError::Unavailable { server: server.to_owned(), settings }))?;
        let (reload, mut restart): (BTreeSet<_>, _) = changed.cloned().partition(|name| {
            let reloadable = match contexts.get(name) {
                Some(context) => *context != SettingContext::Postmaster,
                None => name.contains('.'),
            };
            reloadable && !RESTART_ONLY.contains(&name.as_str())
        });
        let reconnect = reload.iter().filter(|name| matches!(contexts.get(*name), Some(SettingContext::Backend | SettingContext::SuperuserBackend))).cloned().collect();
        pending.append(&mut restart);
        Ok(SettingChanges { reload, restart: pending, reconnect, loaded })
    }
}
