use std::collections::BTreeMap;

use futures::future::join_all;
use itertools::Itertools;
use sqlx::{ConnectOptions, PgConnection, types::Text};

use crate::errors::PostgresError;
use crate::replication::{Address, Lsn, Member, MemberName, Membership, host, identified};
use crate::statistics::Sample;

// --- [VALUES] --------------------------------------------------------------------------

const HOLD: &str = "SELECT pg_try_advisory_lock(hashtextextended('writer', 0))";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub struct WriterLocks(BTreeMap<MemberName, PgConnection>);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Membership {
    pub(super) async fn hold(&self, WriterLocks(mut sessions): WriterLocks) -> (WriterLocks, BTreeMap<MemberName, Result<Member, PostgresError>>) {
        let others = self.others.iter().map(|(name, address)| (name, address, sessions.remove(name))).collect_vec();
        let holding = others.into_iter().map(async |(name, address, session)| {
            let held = self.within_silence(self.hold_member(name, address, session)).await;
            let (session, answer) = held.map_or_else(|failure| (None, Err(failure)), |(session, member)| (Some(session), Ok(member)));
            (session.map(|session| (name.clone(), session)), (name.clone(), answer))
        });
        let (sessions, answers): (Vec<_>, BTreeMap<_, _>) = join_all(holding).await.into_iter().unzip();
        (WriterLocks(sessions.into_iter().flatten().collect()), answers)
    }

    async fn hold_member(&self, name: &MemberName, address: &Address, session: Option<PgConnection>) -> Result<(PgConnection, Member), PostgresError> {
        let mut session = match session {
            Some(session) => session,
            None => self.connection(address).options()?.options([("idle_session_timeout", "0")]).connect().await?,
        };
        let is_own = sqlx::query_scalar::<_, bool>(HOLD).fetch_one(&mut session).await?;
        let member = identified(name, Member::observe(&mut session).await?)?;
        Ok((session, Member { is_held: member.is_held || !is_own, ..member }))
    }

    // --- [WAL]

    pub(super) async fn reserve_wal(&self, source: &MemberName) -> Result<(), PostgresError> {
        self.with_member(source, async |connection| {
            let dropping = sqlx::query("SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = $1::text AND invalidation_reason IS NOT NULL");
            dropping.bind(self.name.to_string()).execute(&mut *connection).await?;
            let creating = sqlx::query("SELECT pg_create_physical_replication_slot($1::text::name, true) WHERE NOT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = $1::text)");
            Ok(creating.bind(self.name.to_string()).execute(connection).await.map(drop)?)
        })
        .await
    }

    pub(super) async fn is_wal_kept(&self, writer: &MemberName, since: Lsn) -> Result<bool, PostgresError> {
        self.with_member(writer, async |connection| {
            let kept =
                sqlx::query_scalar(r#"SELECT EXISTS (SELECT FROM pg_ls_waldir() WHERE name ~ '^[0-9A-F]{24}$' AND substr(name, 9) COLLATE "C" <= substr(pg_walfile_name(CAST($1 AS pg_lsn) + 1), 9))"#);
            Ok(kept.bind(Text(since)).fetch_one(connection).await?)
        })
        .await
    }

    // --- [CONNECTIONS]

    pub(super) fn conninfo_of(&self, member: &MemberName) -> Result<String, PostgresError> { Ok(self.parameters(&[self.address(member)?], "any", None)) }

    pub(super) fn sender(&self, member: &MemberName) -> Option<String> {
        let connection = self.connection(self.others.get(member)?);
        Some(format!("{}:{}", host(&connection), connection.reached_port()))
    }

    fn address(&self, member: &MemberName) -> Result<&Address, PostgresError> {
        self.others.get(member).ok_or_else(|| PostgresError::refused(format_args!("member `{member}`"), format_args!("has no address at `{}`", self.name)))
    }

    async fn with_member<T>(&self, member: &MemberName, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        self.reach(self.address(member)?, run).await
    }
}
