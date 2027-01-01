use core::{iter, str::FromStr, time::Duration};
use std::collections::BTreeMap;
use std::path::Path;

use itertools::Itertools;
use jiff::Timestamp;
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::types::Json;
use sqlx_sqlite::SqliteExecutor;
use strum::VariantArray;
use zirbana_telemetry::storage::{Database, UnixNanos};
use zirbana_telemetry::{Signal, TelemetryStore};

use crate::InvalidSetting;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, SerializeDisplay, DeserializeFromStr, derive_more::Display, schemars::JsonSchema)]
#[schemars(with = "String", description = "What a store keeps for a time: `alerts`, `checks`, or a signal such as `logs`.")]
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
}

impl MonitoringStore {
    pub fn new(path: &Path) -> Self { Self { database: Database::new(path, include_str!("storage.sql")), telemetry: TelemetryStore::new(path) } }

    pub async fn retention(&self) -> Result<BTreeMap<RetentionSubject, Duration>, StoreError> {
        Ok(self.database.retention().await?.into_iter().map(|(subject, limits)| (subject, limits.age)).collect())
    }

    pub async fn retain(&self, ages: impl IntoIterator<Item = (RetentionSubject, Duration)>, now: Timestamp) -> Result<(), StoreError> {
        let ages = ages.into_iter().map(|(subject, age)| (subject, i64::try_from(age.as_nanos()).unwrap_or(i64::MAX))).collect::<BTreeMap<_, _>>();
        let mut transaction = self.database.begin().await?;
        let retain = sqlx::query("insert into retention (subject, age) select key, value from json_each(?) where true on conflict (subject) do update set age = excluded.age");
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
        delete from monitoring_check where started < ?1 - (select age from retention where subject = 'checks') and probe in (select id from monitoring_probe) and not exists (
            select 1 from monitoring_occurrence join monitoring_probe as target on target.id = probe
            where open and opened <= started and not exists (select 1 from json_each(alert, '$.subject') as label where target.subject ->> label.key is not label.value)
        );
        delete from monitoring_probe where not exists (select 1 from monitoring_check where probe = id);
        delete from monitoring_occurrence where not open and queue = '{}' and through < ?1 - (select age from retention where subject = 'alerts');
        delete from monitoring_silence where until < ?1 - (select age from retention where subject = 'alerts');
        ",
    );
    expire.bind(UnixNanos::from(now)).execute(connection).await?;
    Ok(())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_telemetry::storage::StoreError;
