use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use itertools::{EitherOrBoth, Itertools};
use jiff::Timestamp;
use secrecy::SecretString;
use serde::Serialize;
use sqlx::Connection;

use super::server::{SUPERUSER, admin, refused};
use crate::error::SharesError;

// --- [SNAPSHOT] ------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Snapshot<'transaction> {
    pub identity: &'transaction str,
    pub captured: Timestamp,
    pub system: u64,
}

impl Snapshot<'_> {
    pub async fn read<T, E>(port: NonZero<u16>, administrator: &SecretString, database: &str, read: impl for<'snapshot> AsyncFnOnce(Snapshot<'snapshot>) -> Result<T, E>) -> Result<T, E>
    where E: From<SharesError> {
        let rejected = refused(SUPERUSER, database);
        let mut connection = admin(port, administrator, database).await?;
        let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await.map_err(&rejected)?;
        let (identity, micros, system): (String, i64, i64) = sqlx::query_as(
            "SELECT pg_catalog.pg_export_snapshot(), (extract(epoch FROM pg_catalog.transaction_timestamp()) * 1000000)::bigint,
                    (pg_catalog.pg_control_system()).system_identifier",
        )
        .fetch_one(&mut *transaction)
        .await
        .map_err(&rejected)?;
        let captured = Timestamp::from_microsecond(micros).map_err(io::Error::other).map_err(SharesError::from)?;
        let outcome = read(Snapshot { identity: &identity, captured, system: system.cast_unsigned() }).await;
        let released = transaction.rollback().await.map_err(&rejected);
        let closed = connection.close().await.map_err(rejected);
        outcome.and_then(|value| released.and(closed).map(|()| value).map_err(E::from))
    }
}

// --- [EVIDENCE] ------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Restored {
    pub relations: usize,
    pub rows: u128,
    pub large_objects: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    #[error("PostgreSQL did not return a recovery inventory")]
    Inventory,
    #[error("could not decode a PostgreSQL recovery inventory")]
    Decode(#[from] serde_json::Error),
    #[error("restored {schema}.{relation} has {restored:?} rows and the source snapshot has {source_rows:?}")]
    Relation { schema: String, relation: String, source_rows: Option<u64>, restored: Option<u64> },
    #[error("restored large-object inventory {restored:?} differs from source {source_objects:?}")]
    LargeObjects { source_objects: [u64; 2], restored: [u64; 2] },
}

pub const INVENTORY: &str = include_str!("recovery.sql");

impl Restored {
    pub fn compare(source: &[u8], restored: &[u8]) -> Result<Self, RecoveryError> {
        let (source_objects, source_rows) = inventory(source)?;
        let (objects, restored_rows) = inventory(restored)?;
        (source_objects == objects).then_some(()).ok_or(RecoveryError::LargeObjects { source_objects, restored: objects })?;
        let relations = source_rows.len();
        let rows = source_rows
            .into_iter()
            .merge_join_by(restored_rows, |(left, _), (right, _)| left.cmp(right))
            .map(|entry| {
                let ((schema, relation), source_rows, restored) = match entry {
                    EitherOrBoth::Both((_, source), (_, restored)) if source == restored => return Ok(u128::from(source)),
                    EitherOrBoth::Both((name, source), (_, restored)) => (name, Some(source), Some(restored)),
                    EitherOrBoth::Left((name, source)) => (name, Some(source), None),
                    EitherOrBoth::Right((name, restored)) => (name, None, Some(restored)),
                };
                Err(RecoveryError::Relation { schema, relation, source_rows, restored })
            })
            .sum::<Result<u128, _>>()?;
        Ok(Self { relations, rows, large_objects: objects[0] })
    }
}

fn inventory(answer: &[u8]) -> Result<([u64; 2], BTreeMap<(String, String), u64>), RecoveryError> {
    let mut rows = answer.trim_ascii_end().split(|&byte| byte == b'\n');
    let objects = serde_json::from_slice(rows.next().filter(|line| !line.is_empty()).ok_or(RecoveryError::Inventory)?)?;
    let counts = rows
        .map(|line| {
            let (schema, relation, count): (String, String, u64) = serde_json::from_slice(line)?;
            Ok(((schema, relation), count))
        })
        .collect::<Result<_, RecoveryError>>()?;
    Ok((objects, counts))
}
