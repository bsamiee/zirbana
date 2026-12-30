use core::time::Duration;

use sqlx::types::Text;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Postgres, Transaction};

use super::Position;
use crate::{errors::PostgresError, server::milliseconds};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    ReadCommitted,
    RepeatableRead,
}

impl Isolation {
    const fn begin(self) -> &'static str {
        match self {
            Self::ReadCommitted => "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
            Self::RepeatableRead => "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY",
        }
    }
}

#[derive(Debug)]
pub enum Read<'connection> {
    Here(Transaction<'connection, Postgres>),
    OnWriter(Unreached),
}

#[derive(Debug, thiserror::Error)]
pub enum Unreached {
    #[error("this server did not replay the write in time")]
    Timeout,
    #[error("this server is on another timeline or in another cluster than the write")]
    History,
    #[error(transparent)]
    Failed(#[from] PostgresError),
}

#[derive(Debug, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
enum Status {
    Success,
    Timeout,
    #[strum(serialize = "not in recovery")]
    NotInRecovery,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Position {
    pub async fn current(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let Text(position) = sqlx::query_scalar("SELECT wal_positions.current()").fetch_one(connection).await?;
        Ok(position)
    }

    pub async fn wait(self, connection: &mut PgConnection, isolation: Isolation, within: Duration) -> Read<'_> {
        let waiting = async move {
            let mut transaction = connection.begin_with(isolation.begin()).await?;
            let timeout = milliseconds(within).clamp(1, i32::MAX.cast_unsigned().into());
            let wait = AssertSqlSafe(format!("WAIT FOR LSN '{}' WITH (TIMEOUT {timeout}, NO_THROW)", self.lsn));
            let Text(status) = sqlx::query_scalar(wait).persistent(false).fetch_one(&mut *transaction).await?;
            let unreached = match status {
                Status::Timeout => Some(Unreached::Timeout),
                Status::Success | Status::NotInRecovery => {
                    let is_reached = sqlx::query_scalar::<_, bool>("SELECT wal_positions.is_reached($1)").bind(Text(self)).fetch_one(&mut *transaction).await?;
                    (!is_reached).then_some(Unreached::History)
                }
            };
            match unreached {
                None => Ok(Read::Here(transaction)),
                Some(reason) => transaction.rollback().await.map(|()| Read::OnWriter(reason)),
            }
        };
        waiting.await.unwrap_or_else(|failure: sqlx::Error| Read::OnWriter(Unreached::Failed(failure.into())))
    }
}
