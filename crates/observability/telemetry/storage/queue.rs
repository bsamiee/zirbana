use core::fmt;
use std::collections::BTreeMap;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::{Json, Text};
use sqlx::{FromRow, Row, Transaction};
use sqlx_sqlite::{Sqlite, SqliteRow};
use strum::VariantArray;

use super::database::UnixNanos;
use super::queries::{QueryKind, Request, field, list};
use super::retention::expire_and_commit;
use super::{StoreError, TelemetryStore};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subscription {
    Arrivals,
    History { endpoint: String, position: u32 },
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueQuery {
    pub signal: Option<Signal>,
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Queues(pub Vec<QueueStatus>);

impl fmt::Display for Queues {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.iter().try_for_each(|queue| writeln!(out, "{queue}")) }
}

#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[derive(Debug, Serialize, Deserialize)]
pub struct QueueStatus {
    pub destination: String,
    pub signal: Signal,
    pub pending: u64,
    pub history: u64,
    pub bytes: u64,
    pub dropped: u64,
    pub refused: u64,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub oldest: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub attempted: Option<Timestamp>,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub available: Option<Timestamp>,
    pub failure: Option<String>,
}

impl fmt::Display for QueueStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(&list(" · ", [
            format!("{} {}", self.destination, self.signal),
            format!("{} pending ({} bytes, {} of them history), {} dropped, {} refused", self.pending, self.bytes, self.history, self.dropped, self.refused),
            field("oldest", self.oldest),
            field("attempted", self.attempted),
            field("available", self.available),
            self.failure.clone().unwrap_or_default(),
        ]))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn subscribe(&self, subscriptions: &BTreeMap<String, Subscription>, now: Timestamp) -> Result<BTreeMap<String, String>, StoreError> {
        let mut transaction = self.indexed_writer().await?;
        let others = sqlx::query_as::<_, (String, Option<String>)>(
            "
            SELECT DISTINCT name, iif(EXISTS (SELECT 1 FROM telemetry_owed WHERE destination = name), endpoint, NULL)
            FROM telemetry_destination WHERE name NOT IN (SELECT value FROM json_each(?))
            ",
        );
        let others = others.bind(Json(subscriptions.keys().collect::<Vec<_>>())).fetch_all(&mut *transaction).await?;
        let (leaving, ended): (_, Vec<_>) = others.into_iter().partition_map(|(name, endpoint)| match endpoint {
            Some(endpoint) => Either::Left((name, endpoint)),
            None => Either::Right(name),
        });
        end_subscriptions(&mut transaction, &ended).await?;
        let declaration = sqlx::query(
            "
            INSERT INTO telemetry_destination (name, signal, endpoint, position, history)
            SELECT destination.key, signal.value, destination.value ->> 0, destination.value ->> 1, iif(destination.value IS NULL, NULL, 1 + ifnull((SELECT max(sequence) FROM telemetry_batch), 0))
            FROM json_each(?1) AS destination CROSS JOIN json_each(?2) AS signal WHERE TRUE
            ON CONFLICT (name, signal) DO UPDATE SET endpoint = excluded.endpoint, position = excluded.position, store = iif(endpoint IS excluded.endpoint, store, NULL),
                history = iif(endpoint IS excluded.endpoint, history, excluded.history)
            ",
        );
        let stores = subscriptions.iter().map(|(destination, subscription)| match subscription {
            Subscription::Arrivals => (destination, None),
            Subscription::History { endpoint, position } => (destination, Some((endpoint, position))),
        });
        declaration.bind(Json(stores.collect::<BTreeMap<_, _>>())).bind(Json(Signal::VARIANTS)).execute(&mut *transaction).await?;
        expire_and_commit(transaction, now).await?;
        Ok(leaving)
    }

    pub async fn abandon(&self, destination: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.indexed_writer().await?;
        end_subscriptions(&mut transaction, &[destination.to_owned()]).await?;
        Ok(expire_and_commit(transaction, now).await?)
    }
}

async fn end_subscriptions(transaction: &mut Transaction<'_, Sqlite>, destinations: &[String]) -> sqlx::Result<()> {
    let end = sqlx::query(
        "
        UPDATE telemetry_delivery SET outcome = 'abandoned' WHERE destination IN (SELECT value FROM json_each(?1)) AND outcome IS NULL;
        UPDATE telemetry_destination SET endpoint = NULL, position = NULL, history = NULL, owner = NULL, available = NULL, failure = NULL WHERE name IN (SELECT value FROM json_each(?1));
        ",
    );
    end.bind(Json(destinations)).execute(&mut **transaction).await.map(drop)
}

impl Request for QueueQuery {
    type Response = Queues;

    const KIND: QueryKind = QueryKind::Exports;

    async fn answer(&self, store: &TelemetryStore, _: Timestamp) -> Result<Queues, StoreError> {
        let queues = sqlx::query_as(
            "
            SELECT target.name AS destination, target.signal, count(batch) AS pending, coalesce(sum(is_history), 0) AS history, coalesce(sum(length(payload)), 0) AS bytes,
                   dropped, refused, min(received) AS oldest, attempted, available, failure
            FROM telemetry_destination AS target LEFT JOIN telemetry_owed AS owed ON (owed.destination, owed.signal) = (target.name, target.signal)
                LEFT JOIN telemetry_batch ON sequence = batch
            WHERE ?1 IS NULL OR target.signal = ?1 GROUP BY target.name, target.signal ORDER BY target.name, target.signal
            ",
        );
        Ok(Queues(queues.bind(self.signal.map(Text)).fetch_all(&store.database.reader().await?).await?))
    }
}

impl FromRow<'_, SqliteRow> for QueueStatus {
    fn from_row(row: &SqliteRow) -> sqlx::Result<Self> {
        let time = |name: &str| row.try_get::<Option<UnixNanos>, _>(name).map(|at| at.map(Timestamp::from));
        Ok(Self {
            destination: row.try_get("destination")?,
            signal: row.try_get::<Text<Signal>, _>("signal")?.0,
            pending: row.try_get("pending")?,
            history: row.try_get("history")?,
            bytes: row.try_get("bytes")?,
            dropped: row.try_get("dropped")?,
            refused: row.try_get("refused")?,
            oldest: time("oldest")?,
            attempted: time("attempted")?,
            available: time("available")?,
            failure: row.try_get("failure")?,
        })
    }
}
