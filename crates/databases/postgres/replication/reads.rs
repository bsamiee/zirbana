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

#[derive(Debug, thiserror::Error)]
pub enum Unreached {
    #[error("this server did not replay the write in time")]
    Timeout,
    #[error("this server is on another timeline or in another cluster than the write")]
    History,
    #[error(transparent)]
    Failed(#[from] sqlx::Error),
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

    pub async fn wait(self, connection: &mut PgConnection, isolation: Isolation, within: Duration) -> Result<Transaction<'_, Postgres>, Unreached> {
        let mut transaction = connection.begin_with(isolation.begin()).await?;
        let timeout = milliseconds(within).clamp(1, i32::MAX.cast_unsigned().into());
        let waiting = AssertSqlSafe(format!("WAIT FOR LSN '{}' WITH (TIMEOUT {timeout}, NO_THROW)", self.lsn));
        let Text(status) = sqlx::query_scalar(waiting).persistent(false).fetch_one(&mut *transaction).await?;
        let reached = match status {
            Status::Timeout => Err(Unreached::Timeout),
            Status::Success | Status::NotInRecovery => {
                let is_reached = sqlx::query_scalar::<_, bool>("SELECT wal_positions.is_reached($1)").bind(Text(self)).fetch_one(&mut *transaction).await?;
                is_reached.ok_or(Unreached::History)
            }
        };
        if let Err(reason) = reached {
            transaction.rollback().await?;
            return Err(reason);
        }
        Ok(transaction)
    }
}
