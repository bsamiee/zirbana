use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::Serialize;
use sqlx::Transaction;
use sqlx::types::Json;
use sqlx_sqlite::Sqlite;
use strum::VariantArray;

use super::retention::expire_and_commit;
use super::{StoreError, TelemetryStore};
use crate::Signal;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Subscription {
    Arrivals,
    History { endpoint: String, position: u32 },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl TelemetryStore {
    pub async fn subscribe(&self, subscriptions: &BTreeMap<String, Subscription>, now: Timestamp) -> Result<BTreeMap<String, String>, StoreError> {
        let mut transaction = self.begin().await?;
        let ended = sqlx::query_scalar::<_, String>(
            "
            SELECT DISTINCT name FROM telemetry_destination
            WHERE name NOT IN (SELECT key FROM json_each(?)) AND (endpoint IS NULL OR NOT EXISTS (SELECT 1 FROM telemetry_owed WHERE destination = name))
            ",
        );
        let ended = ended.bind(Json(subscriptions)).fetch_all(&mut *transaction).await?;
        let handover = sqlx::query(
            "
            INSERT INTO telemetry_delivery (batch, destination, signal, bytes)
            SELECT owed.batch, successor.key, owed.signal, owed.bytes
            FROM telemetry_delivery AS owed CROSS JOIN (SELECT key FROM json_each(?2) WHERE value IS NOT NULL ORDER BY value ->> 'position' LIMIT 1) AS successor
            WHERE owed.outcome IS NULL AND owed.destination IN (SELECT value FROM json_each(?1)) ORDER BY owed.sequence
            ON CONFLICT (batch, destination) DO UPDATE SET outcome = NULL
            ",
        );
        handover.bind(Json(&ended)).bind(Json(subscriptions)).execute(&mut *transaction).await?;
        end_subscriptions(&mut transaction, &ended).await?;
        let leaving = sqlx::query_as::<_, (String, String)>("SELECT DISTINCT name, endpoint FROM telemetry_destination WHERE name NOT IN (SELECT key FROM json_each(?)) AND endpoint IS NOT NULL");
        let leaving = leaving.bind(Json(subscriptions)).fetch_all(&mut *transaction).await?;
        let declaration = sqlx::query(
            "
            INSERT INTO telemetry_destination (name, signal, endpoint, position, history)
            SELECT destination.key, signal.value, destination.value ->> 'endpoint', destination.value ->> 'position',
                   iif(destination.value IS NULL, NULL, 1 + ifnull((SELECT max(sequence) FROM telemetry_batch), 0))
            FROM json_each(?1) AS destination CROSS JOIN json_each(?2) AS signal WHERE TRUE
            ON CONFLICT (name, signal) DO UPDATE SET endpoint = excluded.endpoint, position = excluded.position, store = iif(endpoint IS excluded.endpoint, store, NULL),
                history = iif(endpoint IS excluded.endpoint, history, excluded.history)
            ",
        );
        declaration.bind(Json(subscriptions)).bind(Json(Signal::VARIANTS)).execute(&mut *transaction).await?;
        expire_and_commit(transaction, now).await?;
        Ok(leaving.into_iter().collect())
    }

    pub async fn abandon(&self, destination: &str, now: Timestamp) -> Result<(), StoreError> {
        let mut transaction = self.begin().await?;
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
