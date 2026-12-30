use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::LazyLock;

use itertools::{Either, Itertools};
use serde::{Deserialize, Serialize};
use sqlx::postgres::{PgAdvisoryLock, PgConnection};
use sqlx::types::Text;
use tokio::time::{Instant, timeout_at};

use super::{Lsn, MemberName};
use crate::errors::PostgresError;
use crate::server::{execute, identifier, poll};

// --- [VALUES] --------------------------------------------------------------------------

static LOCK: LazyLock<PgAdvisoryLock> = LazyLock::new(|| PgAdvisoryLock::new("synchronous_standby_names"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Policy {
    #[cfg_attr(feature = "schema", schemars(with = "BTreeSet<String>"))]
    voters: BTreeSet<MemberName>,
    synchronous: usize,
}

impl Policy {
    pub fn new(voters: BTreeSet<MemberName>, synchronous: usize) -> Result<Self, InvalidPolicy> {
        let refusal = InvalidPolicy { voters: voters.len(), synchronous };
        (synchronous <= voters.len()).ok_or(refusal).map(|()| Self { voters, synchronous })
    }

    #[must_use]
    pub const fn voters(&self) -> &BTreeSet<MemberName> { &self.voters }

    #[must_use]
    pub const fn synchronous(&self) -> usize { self.synchronous }

    #[must_use]
    pub fn synchronous_standby_names(&self) -> String {
        match self.synchronous {
            0 => String::new(),
            count => format!("ANY {count} ({})", self.voters.iter().map(|name| identifier(&name.0)).format(", ")),
        }
    }

    fn of_setting(synchronous_standby_names: &str) -> Option<Self> {
        let (synchronous, voters) = synchronous_standby_names.strip_prefix("ANY ")?.strip_suffix(')')?.split_once(" (")?;
        let voters = voters.split(", ").map(|name| name.trim_matches('"').parse::<MemberName>()).collect::<Result<BTreeSet<_>, _>>().ok()?;
        Self::new(voters, synchronous.parse().ok()?).ok()
    }

    fn follows_from(&self, other: &Self) -> bool { self.synchronous + other.voters.difference(&self.voters).count() <= other.synchronous }

    fn weakest(&self, other: &Self) -> Self { Self { voters: &self.voters | &other.voters, synchronous: self.synchronous.min(other.synchronous) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{synchronous} of {voters} standbys cannot flush each commit, so every commit would wait forever")]
pub struct InvalidPolicy {
    pub voters: usize,
    pub synchronous: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Quorum {
    timeline: u32,
    #[serde(flatten)]
    policy: Policy,
}

impl Quorum {
    #[must_use]
    pub const fn timeline(&self) -> u32 { self.timeline }

    #[must_use]
    pub const fn policy(&self) -> &Policy { &self.policy }

    #[must_use]
    pub fn knows_every_commit(&self, has_answered: impl Fn(&MemberName) -> bool) -> bool {
        let Policy { voters, synchronous } = &self.policy;
        voters.iter().filter(|name| has_answered(name)).count() + synchronous > voters.len()
    }

    #[must_use]
    pub fn without(&self, member: &MemberName) -> Self {
        let Self { timeline, policy: Policy { voters, synchronous } } = self;
        let others = voters.iter().filter(|name| *name != member).cloned().collect::<BTreeSet<_>>();
        let synchronous = synchronous.saturating_sub(voters.len() - others.len());
        Self { timeline: *timeline, policy: Policy { voters: others, synchronous } }
    }

    fn is_kept(&self, timeline: u32, synchronous_standby_names: &str) -> bool {
        let is_implied = || Policy::of_setting(synchronous_standby_names).is_some_and(|running| self.policy.follows_from(&running));
        self.timeline == timeline && (self.policy.synchronous == 0 || is_implied())
    }
}

#[derive(Debug)]
pub struct Nonvoter<'record>(&'record MemberName);

impl<'record> Nonvoter<'record> {
    pub fn new(member: &'record MemberName, recorded: Option<&'record Quorum>) -> Result<Self, StillVoting> {
        let relying = recorded.filter(|quorum| quorum.policy.synchronous > 0 && quorum.policy.voters.contains(member));
        relying.map_or(Ok(Self(member)), |quorum| Err(StillVoting { member: member.clone(), timeline: quorum.timeline }))
    }

    #[must_use]
    pub const fn member(&self) -> &MemberName { self.0 }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{member} still votes on timeline {timeline}, so it can be the only one with an acknowledged commit. Record the quorum without it before its data is replaced")]
pub struct StillVoting {
    pub member: MemberName,
    pub timeline: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Policy {
    pub async fn enforce<E: From<PostgresError>>(
        self,
        recorded: Option<&Quorum>,
        connection: &mut PgConnection,
        within: Duration,
        configure: impl AsyncFnOnce(&str) -> Result<(), E>,
        record: impl AsyncFnMut(&Quorum) -> Result<(), E>,
    ) -> Result<Quorum, E> {
        let Either::Left(mut session) = LOCK.try_acquire(connection).await.map_err(PostgresError::from)? else {
            return Err(PostgresError::refused("quorum", "is being changed by another caller. Repeat the change once that one has ended").into());
        };
        let changed = self.change(recorded, session.as_mut(), within, configure, record).await;
        drop(session.release_now().await);
        changed
    }

    async fn change<E: From<PostgresError>>(
        self,
        recorded: Option<&Quorum>,
        connection: &mut PgConnection,
        within: Duration,
        configure: impl AsyncFnOnce(&str) -> Result<(), E>,
        mut record: impl AsyncFnMut(&Quorum) -> Result<(), E>,
    ) -> Result<Quorum, E> {
        const RUNNING: &str = "SELECT (pg_split_walfile_name(pg_walfile_name(pg_current_wal_flush_lsn()))).timeline_id::int, current_setting('synchronous_standby_names')";
        let (timeline, running) = sqlx::query_as::<_, (i32, String)>(RUNNING).fetch_one(&mut *connection).await.map_err(PostgresError::from)?;
        let timeline = timeline.cast_unsigned();
        let kept = recorded.filter(|quorum| quorum.is_kept(timeline, &running)).map_or_else(|| Self { voters: BTreeSet::new(), synchronous: 0 }, |quorum| quorum.policy.clone());
        let [during, quorum] = [kept.weakest(&self), self].map(|policy| Quorum { timeline, policy });
        if recorded != Some(&during) {
            record(&during).await?;
        }
        let deadline = Instant::now() + within;
        configure(&quorum.policy.synchronous_standby_names()).await?;
        quorum.policy.await_setting(connection, deadline).await?;
        if during != quorum {
            quorum.policy.await_commits(connection, deadline).await?;
            record(&quorum).await?;
        }
        Ok(quorum)
    }

    async fn await_setting(&self, connection: &mut PgConnection, deadline: Instant) -> Result<(), PostgresError> {
        let (names, voters) = (self.synchronous_standby_names(), self.names());
        let loading = poll(deadline.saturating_duration_since(Instant::now()), async || {
            let pending = sqlx::query_scalar::<_, Option<String>>(
                "SELECT CASE
                    WHEN current_setting('synchronous_standby_names') <> $1 THEN format('the writer runs with `synchronous_standby_names` %L', current_setting('synchronous_standby_names'))
                    WHEN EXISTS (SELECT FROM pg_stat_replication WHERE state <> 'backup' AND (sync_priority > 0) <> ($1 <> '' AND application_name = ANY($2))) THEN 'a WAL sender of the writer uses \
                        the former names'
                END",
            );
            Ok(pending.bind(&names).bind(&voters).fetch_one(&mut *connection).await?.map_or(Ok(()), Err))
        });
        loading.await?.map_err(overdue)
    }

    async fn await_commits(&self, connection: &mut PgConnection, deadline: Instant) -> Result<(), PostgresError> {
        if self.synchronous == 0 {
            return Ok(());
        }
        let checkpoints = async {
            for _ in 0..2 {
                execute(connection, "CHECKPOINT".to_owned()).await?;
            }
            Ok::<_, sqlx::Error>(())
        };
        timeout_at(deadline, checkpoints).await.map_err(|_elapsed| overdue(Some("the writer still writes a checkpoint".to_owned())))??;
        let Text(lsn) = sqlx::query_scalar::<_, Text<Lsn>>("SELECT pg_current_wal_flush_lsn()::text").fetch_one(&mut *connection).await?;
        let voters = self.names();
        let flushing = poll(deadline.saturating_duration_since(Instant::now()), async || {
            let missing = sqlx::query_scalar::<_, Vec<String>>(
                "SELECT array(SELECT voter FROM unnest($1) voter WHERE NOT EXISTS (
                    SELECT FROM pg_stat_replication WHERE application_name = voter AND state = 'streaming' AND flush_lsn >= CAST($2 AS pg_lsn)))",
            );
            let missing = missing.bind(&voters).bind(Text(lsn)).fetch_one(&mut *connection).await?;
            Ok((voters.len() - missing.len() >= self.synchronous).ok_or_else(|| format!("{} have not flushed {lsn}", missing.iter().format(", "))))
        });
        flushing.await?.map_err(overdue)
    }

    fn names(&self) -> Vec<&str> { self.voters.iter().map(|name| name.0.as_str()).collect() }
}

fn overdue(reason: Option<String>) -> PostgresError { PostgresError::refused("quorum", format_args!("does not hold yet, as {}", reason.unwrap_or_else(|| "the writer does not answer".to_owned()))) }
