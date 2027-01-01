use core::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection, types::Json};

use super::Partitioning;
use crate::installation::QualifiedName;
use crate::maintenance::Work;
use crate::server::{execute, literal, milliseconds, rolled_back};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    #[error("does not exist")]
    Absent,
    #[error("is not partitioned by the range of one column")]
    Unpartitioned,
    #[error("is partitioned by a column of type {data_type}, which the declared span does not divide")]
    Key { data_type: String },
    #[error("has a default partition, beside which PostgreSQL detaches no other one concurrently")]
    DefaultPartition,
    #[error("comes to so many partitions that a query over all of them takes {needed} locks, where the server has room for {available}. State longer spans, or raise `max_locks_per_transaction`")]
    Locks { needed: u64, available: u64 },
}

#[derive(Debug, Deserialize)]
pub(crate) struct MissingPartition {
    pub(crate) name: QualifiedName,
    pub(crate) statement: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct Table {
    pub(crate) name: QualifiedName,
    pub(crate) excess: Option<Refusal>,
    pub(crate) missing: Vec<MissingPartition>,
    pub(crate) retirement: Vec<Work>,
}

impl Table {
    pub(crate) const QUERY: &str = include_str!("table.sql");
    pub(crate) const ZONE: &str = "SET LOCAL timezone = 'UTC'";

    pub(crate) async fn read(connection: &mut PgConnection, name: &QualifiedName, partitioning: &Partitioning) -> Result<Result<Self, Refusal>, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        let reading = async {
            execute(&mut transaction, Self::ZONE.to_owned()).await?;
            sqlx::query_scalar(Self::QUERY).bind(Self::request(name, partitioning)).fetch_one(&mut *transaction).await.map(|Json(table)| table)
        };
        let table = reading.await;
        rolled_back(transaction, table).await
    }

    pub(crate) fn request(name: &QualifiedName, partitioning: &Partitioning) -> Value { json!({ "table": name, "partitioning": partitioning }) }

    pub(crate) fn creation(&self, MissingPartition { name, statement }: &MissingPartition, lock_timeout: Duration) -> String {
        let limit = milliseconds(lock_timeout).max(1).to_string();
        let settings = [("lock_timeout", &limit), ("statement_timeout", &limit), ("partitions.parent", &self.name.sql()), ("partitions.name", &name.sql()), ("partitions.creation", statement)];
        format!("{}{}", settings.map(|(setting, value)| format!("SET LOCAL {setting} = {};\n", literal(value))).concat(), include_str!("creation.sql"))
    }
}
