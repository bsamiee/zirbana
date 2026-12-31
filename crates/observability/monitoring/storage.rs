use core::{iter, str::FromStr, time::Duration};
use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::Transaction;
use sqlx::types::Json;
use sqlx_sqlite::{Sqlite, SqliteExecutor};
use strum::VariantArray;
use zirbana_telemetry::storage::{Database, UnixNanos};
use zirbana_telemetry::{Signal, TelemetryStore};

use crate::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(with = "String", description = "What a store keeps for a time: `alerts`, `checks`, or a signal such as `logs`."))]
#[display(rename_all = "lowercase")]
pub enum RetentionSubject {
    Alerts,
    Checks,
    #[display("{_0}")]
    Signal(Signal),
}

impl FromStr for RetentionSubject {
    type Err = InvalidSetting;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let subjects = || iter::chain([Self::Alerts, Self::Checks], Signal::VARIANTS.iter().copied().map(Self::Signal));
        let unknown = || InvalidSetting::new("retention subject", format!("is `{text}`, and has to be one of {}", subjects().format(", ")));
        subjects().find(|subject| subject.to_string() == text).ok_or_else(unknown)
    }
}

#[derive(Debug, Clone)]
pub struct MonitoringStore {
    pub(crate) database: Database,
    telemetry: TelemetryStore,
    pub(crate) peer_delay: Duration,
}

impl MonitoringStore {
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")), telemetry: TelemetryStore::new(path), peer_delay: Duration::ZERO } }

    pub fn with_peer_position(self, position: u32, timeout: Duration) -> Self { Self { peer_delay: timeout.saturating_mul(position), ..self } }

    pub(crate) async fn begin(&self) -> Result<Transaction<'static, Sqlite>, StoreError> { Ok(self.database.writer().await?.begin_with("BEGIN IMMEDIATE").await?) }

    // --- [RETENTION]

    pub async fn retention(&self) -> Result<BTreeMap<RetentionSubject, Duration>, StoreError> {
        Ok(self.database.retention().await?.into_iter().filter_map(|(subject, limits)| Some((subject.parse().ok()?, limits.age))).collect())
    }

    pub async fn retain(&self, ages: impl IntoIterator<Item = (RetentionSubject, Duration)>, now: Timestamp) -> Result<(), StoreError> {
        let ages = ages.into_iter().map(|(subject, age)| (subject, i64::try_from(age.as_nanos()).unwrap_or(i64::MAX))).collect::<BTreeMap<_, _>>();
        let mut transaction = self.begin().await?;
        let retain = sqlx::query("INSERT INTO retention (subject, age) SELECT key, value FROM json_each(?) WHERE TRUE ON CONFLICT (subject) DO UPDATE SET age = excluded.age");
        retain.bind(Json(&ages)).execute(&mut *transaction).await?;
        expire(&mut *transaction, now).await?;
        transaction.commit().await?;
        if ages.keys().any(|subject| matches!(subject, RetentionSubject::Signal(_))) { self.telemetry.expire(now).await } else { Ok(()) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn contents<T>(rows: Vec<Json<T>>) -> Vec<T> { rows.into_iter().map(|Json(content)| content).collect() }

pub(crate) async fn expire(connection: impl SqliteExecutor<'_>, now: Timestamp) -> Result<(), StoreError> {
    let expire = sqlx::query(
        "
        DELETE FROM monitoring_check
        WHERE probe IN (SELECT id FROM monitoring_probe) AND started < ?1 - (SELECT age FROM retention WHERE subject = 'checks') AND NOT EXISTS (
            SELECT 1 FROM monitoring_occurrence AS alert JOIN monitoring_probe AS target ON target.id = probe
            WHERE open AND opened <= started AND NOT EXISTS (SELECT key, value FROM json_each(alert.subject) EXCEPT SELECT key, value FROM json_each(target.subject))
        );
        DELETE FROM monitoring_probe WHERE NOT EXISTS (SELECT 1 FROM monitoring_check WHERE probe = id);
        DELETE FROM monitoring_occurrence
        WHERE NOT open AND through < ?1 - (SELECT age FROM retention WHERE subject = 'alerts') AND occurrence NOT IN (SELECT occurrence FROM monitoring_queue);
        DELETE FROM monitoring_silence WHERE until < ?1 - (SELECT age FROM retention WHERE subject = 'alerts');
        ",
    );
    expire.bind(UnixNanos::from(now)).execute(connection).await?;
    Ok(())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_telemetry::storage::StoreError;
