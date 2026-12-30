use core::{cmp::Reverse, error::Error, fmt, ops::RangeInclusive, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bytesize::ByteSize;
use itertools::{Either, Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use super::{Lsn, Member, MemberName, Position, Quorum, Role, SWITCHOVER, Standby};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::server::{execute, milliseconds, poll};
use crate::statistics::{Sample, WalReceiverStatus};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const UNDO_PASSING: &str = "COPY (SELECT WHERE false) TO PROGRAM 'xargs --no-run-if-empty rm --force <timelines.passed; rm --force timelines.passed'; SELECT pg_wal_replay_resume()";

pub(crate) const KEEP_PASSED: &str = "COPY (SELECT WHERE false) TO PROGRAM 'rm --force timelines.passed'";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FORMER_WRITER]

pub trait Fence {
    fn member(&self) -> &MemberName;
}

#[derive(Debug, Clone, Copy)]
pub struct Former<'record> {
    pub last: LastPosition,
    pub quorum: Option<&'record Quorum>,
    pub ancestors: &'record BTreeMap<u32, Lsn>,
    pub limits: &'record BTreeMap<String, u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LastPosition {
    Final(ShutdownCheckpoint),
    Observed { position: Position, at: Timestamp },
}

impl LastPosition {
    #[must_use]
    pub fn heard_by(member: &Member) -> Option<Self> {
        match &member.role {
            Role::Writer { .. } => Some(Self::Observed { position: member.position, at: member.time }),
            Role::Standby(Standby { writer, .. }) => writer.map(|writer| Self::Observed { position: Position { lsn: writer.lsn, ..member.position }, at: writer.time }),
        }
    }

    pub fn latest(positions: impl IntoIterator<Item = Self>) -> Option<Self> {
        positions.into_iter().max_by_key(|last| {
            let (Position { timeline, lsn, .. }, at) = (last.position(), if let Self::Observed { at, .. } = last { Some(*at) } else { None });
            (timeline, at.is_none(), lsn, at)
        })
    }

    #[must_use]
    pub const fn position(&self) -> Position {
        match self {
            Self::Final(ShutdownCheckpoint(position)) | Self::Observed { position, .. } => *position,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contact {
    pub time: Timestamp,
    pub is_streaming: bool,
    pub heard_at: Option<Timestamp>,
}

impl Contact {
    #[must_use]
    pub fn silence(&self) -> Option<Duration> {
        let since = |heard| Duration::try_from(self.time.duration_since(heard)).unwrap_or_default();
        if self.is_streaming { Some(Duration::ZERO) } else { self.heard_at.map(since) }
    }
}

impl Sample for Contact {
    const QUERY: &'static str = "SELECT jsonb_build_object('time', statement_timestamp(), 'is_streaming', EXISTS (SELECT FROM pg_stat_wal_receiver WHERE status = 'streaming'),
        'heard_at', (pg_stat_file('last_position.json', true)).modification)";
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ShutdownCheckpoint(Position);

impl ShutdownCheckpoint {
    pub fn read(control_data: &str) -> Result<Self, PostgresError> {
        let facts = control_data.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name, value.trim())).collect::<BTreeMap<_, _>>();
        let fact = |name: &str| facts.get(name).copied().unwrap_or_default();
        let refused = |reason: fmt::Arguments<'_>| PostgresError::refused("control file", reason);
        let state = fact("Database cluster state");
        (state == "shut down").ok_or_else(|| refused(format_args!("is that of a server whose state is `{state}`. Only one that was `shut down` has sent all its WAL")))?;
        let position = ["Database system identifier", "Latest checkpoint's TimeLineID", "Latest checkpoint location"].map(fact).join("-");
        position.parse().map(Self).map_err(|invalid| refused(format_args!("has no checkpoint: {invalid}")))
    }
}

// --- [LOSS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "LostCommits"))]
#[serde(rename_all = "camelCase")]
pub enum Loss {
    #[display("no acknowledged commit")]
    Nothing,
    #[display("{} of WAL up to {until}", ByteSize(*bytes))]
    Exactly {
        bytes: u64,
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        until: Position,
    },
    #[display("{} of WAL up to {until}, and whatever the writer wrote after it was there at {at}", ByteSize(*bytes))]
    AtLeast {
        bytes: u64,
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        until: Position,
        #[cfg_attr(feature = "schema", schemars(with = "String"))]
        at: Timestamp,
    },
}

impl Loss {
    #[must_use]
    pub const fn is_within(&self, limit: u64) -> bool {
        match self {
            Self::Nothing => true,
            Self::Exactly { bytes, .. } => *bytes <= limit,
            Self::AtLeast { bytes, .. } => limit > 0 && *bytes <= limit,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Extent {
    until: Position,
    observed: Option<Timestamp>,
}

impl Extent {
    const fn loss(self, end: Lsn) -> Loss {
        let Self { until, observed } = self;
        match (observed, until.lsn.bytes_since(end)) {
            (Some(at), bytes) => Loss::AtLeast { bytes, until, at },
            (None, 0) => Loss::Nothing,
            (None, bytes) => Loss::Exactly { bytes, until },
        }
    }
}

// --- [ELECTION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Election {
    member: MemberName,
    position: Position,
    former: MemberName,
    extent: Extent,
    ineligible: BTreeMap<MemberName, Ineligible>,
}

impl Election {
    pub async fn hold<E: Error>(
        fence: &impl Fence,
        former: Former<'_>,
        limit: u64,
        within: Duration,
        mut ask: impl AsyncFnMut() -> BTreeMap<MemberName, Result<Member, E>>,
    ) -> Result<Self, PostgresError> {
        let settling = poll(within, async || {
            let answers = ask().await;
            Ok(if former.is_decidable(fence.member(), &answers) { Ok(answers) } else { Err(answers) })
        });
        let settled = settling.await?;
        let answers = match settled {
            Ok(answers) | Err(Some(answers)) => answers,
            Err(None) => ask().await,
        };
        Ok(former.elect(fence.member(), &answers, limit)?)
    }

    #[must_use]
    pub const fn member(&self) -> &MemberName { &self.member }

    #[must_use]
    pub const fn loss(&self) -> Loss { self.extent.loss(self.position.lsn) }

    #[must_use]
    pub const fn ineligible(&self) -> &BTreeMap<MemberName, Ineligible> { &self.ineligible }
}

impl Former<'_> {
    fn relatives<'answers, E>(&self, former: &MemberName, answers: &'answers BTreeMap<MemberName, Result<Member, E>>) -> BTreeMap<&'answers MemberName, &'answers Member> {
        let system = self.last.position().system;
        let members = answers.iter().filter_map(|(name, answer)| Some((name, answer.as_ref().ok()?)));
        members.filter(|(name, member)| *name != former && member.position.system == system).collect()
    }

    fn is_decidable<E>(&self, former: &MemberName, answers: &BTreeMap<MemberName, Result<Member, E>>) -> bool {
        let timeline = self.last.position().timeline;
        let relatives = self.relatives(former, answers);
        relatives.values().flat_map(|member| member.beginnings()).any(|began| began.timeline > timeline) || relatives.values().all(|member| member.is_settled(timeline) && !member.is_held)
    }

    fn promoted<'answers>(&self, relatives: &BTreeMap<&'answers MemberName, &'answers Member>) -> Result<Option<(&'answers MemberName, Position)>, ElectionError> {
        let last @ Position { timeline, .. } = self.last.position();
        let writing = relatives.iter().map(|(&name, &member)| (name, member)).filter(|(_, member)| member.is_writer() && member.position.timeline >= timeline).collect_vec();
        let (ended, promoted) = match writing.as_slice() {
            &[(name, member)] if let Some(fork) = member.fork_of(timeline) => (member.position.timeline, Some((name, Position { lsn: fork, ..last }))),
            [] => (timeline, None),
            [(_, member)] if member.position.timeline > timeline => (timeline, None),
            _ => return Err(ElectionError::Writing(writing.into_iter().map(|(name, _)| name.clone()).collect())),
        };
        let successor = relatives.values().flat_map(|member| member.beginnings()).filter(|began| began.timeline > ended).min_by_key(|began| began.timeline);
        successor.map_or(Ok(promoted), |began| Err(ElectionError::Superseded { ended, began }))
    }

    fn has_every_commit(&self, relatives: &BTreeMap<&MemberName, &Member>) -> bool {
        let timeline = self.last.position().timeline;
        let has_voted = |member: &Member| member.is_settled(timeline) && (member.position.timeline == timeline || member.is_writer() && member.fork_of(timeline).is_some());
        self.quorum.is_some_and(|quorum| quorum.timeline() == timeline && quorum.knows_every_commit(|voter| relatives.get(voter).is_some_and(|member| has_voted(member))))
    }

    fn elect<E: Error>(&self, former: &MemberName, answers: &BTreeMap<MemberName, Result<Member, E>>, limit: u64) -> Result<Election, ElectionError> {
        let last @ Position { system, timeline, .. } = self.last.position();
        let relatives = self.relatives(former, answers);
        let promoted = self.promoted(&relatives)?;
        let held = relatives.iter().filter(|(_, member)| member.is_held).map(|(&name, _)| name.clone()).collect::<BTreeSet<_>>();
        (promoted.is_some() || held.is_empty()).ok_or(ElectionError::Held(held))?;
        let fork = |from: u32| relatives.values().find_map(|member| member.fork(from, timeline)).or_else(|| self.ancestors.get(&from).copied());
        let end = |member: &Member| {
            let Position { timeline: own, lsn, .. } = member.position;
            let leads_to_it = own == timeline || own < timeline && fork(own).is_some_and(|fork| lsn <= fork);
            leads_to_it.then_some(lsn).or_else(|| member.ancestors.get(&timeline).copied())
        };
        let furthest = relatives.values().filter_map(|member| end(member)).max();
        let known = furthest.map_or(last.lsn, |lsn| lsn.max(last.lsn));
        let extent = match (furthest, self.last) {
            (Some(lsn), _) if self.has_every_commit(&relatives) => Extent { until: Position { lsn, ..last }, observed: None },
            (_, LastPosition::Final(_)) => Extent { until: Position { lsn: known, ..last }, observed: None },
            (_, LastPosition::Observed { at, .. }) => Extent { until: Position { lsn: known, ..last }, observed: Some(at) },
        };
        let judge = |member: &Member| -> Result<Position, Ineligible> {
            (member.position.system == system).ok_or(Ineligible::System(member.position.system))?;
            let Role::Standby(Standby { is_paused, .. }) = member.role else { return Err(Ineligible::Writing) };
            (!is_paused).ok_or(Ineligible::Paused)?;
            member.is_settled(timeline).ok_or(Ineligible::Unsettled)?;
            let held = end(member).ok_or(Ineligible::Timeline(member.position.timeline))?;
            let lower = self.limits.iter().filter(|(name, required)| member.limits.get(*name).is_none_or(|limit| limit < *required)).map(|(name, _)| name.clone()).collect_vec();
            lower.is_empty().ok_or(Ineligible::Limits(lower))?;
            let loss = extent.loss(held);
            loss.is_within(limit).ok_or(Ineligible::Loss(loss)).map(|()| member.position)
        };
        let (eligible, refused) = answers.iter().filter(|(name, _)| *name != former).partition_map::<Vec<_>, BTreeMap<_, _>, _, _, _>(|(name, answer)| {
            match answer.as_ref().map_err(|failure| Ineligible::Silent(Report::new(failure).to_string())).and_then(judge) {
                Ok(position) => Either::Left((name, position)),
                Err(reason) => Either::Right((name.clone(), reason)),
            }
        });
        let voters = self.quorum.into_iter().flat_map(|quorum| quorum.policy().voters());
        let unasked = voters.filter(|name| *name != former && !answers.contains_key(*name)).map(|name| (name.clone(), Ineligible::Unasked));
        let ineligible = chain!(refused, unasked).collect();
        let elected = match promoted {
            Some((name, position)) => {
                let loss = extent.loss(position.lsn);
                loss.is_within(limit).ok_or_else(|| ElectionError::Promoted { member: name.clone(), loss })?;
                Some((name, position))
            }
            None => eligible.into_iter().max_by_key(|&(name, Position { timeline, lsn, .. })| (lsn, timeline, Reverse(name))),
        };
        match elected {
            Some((name, position)) => Ok(Election { member: name.clone(), position, former: former.clone(), extent, ineligible }),
            None => Err(ElectionError::NoCandidate(ineligible)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum Ineligible {
    #[display("was not asked")]
    Unasked,
    #[display("did not answer: {_0}")]
    Silent(String),
    #[display("belongs to another cluster, with the system identifier {_0}")]
    System(u64),
    #[display("holds WAL of timeline {_0} that is no part of what the former writer had")]
    Timeline(u32),
    #[display("still writes on a former timeline")]
    Writing,
    #[display("has paused its replay")]
    Paused,
    #[display("still reads the WAL it holds")]
    Unsettled,
    #[display("has a lower {} than the former writer, with which PostgreSQL refuses to promote it", _0.iter().format(", "))]
    Limits(Vec<String>),
    #[display("would lose {_0}")]
    Loss(Loss),
}

impl Ineligible {
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        match self {
            Self::Unasked | Self::Silent(_) | Self::Paused | Self::Unsettled => true,
            Self::System(_) | Self::Timeline(_) | Self::Writing | Self::Limits(_) | Self::Loss(_) => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ElectionError {
    #[error("a fence holds the former writer alone, and these members can still write: {}", _0.iter().format(", "))]
    Writing(BTreeSet<MemberName>),
    #[error("a member that writes or is about to, or another election, holds {}", _0.iter().format(", "))]
    Held(BTreeSet<MemberName>),
    #[error("timeline {ended} ended at {}, where a member that did not answer was promoted to timeline {}. Fence that one and elect its successor", began.lsn, began.timeline)]
    Superseded { ended: u32, began: Position },
    #[error("{member} was promoted already and has lost {loss}, which is more than allowed")]
    Promoted { member: MemberName, loss: Loss },
    #[error("no member can take over: {}", _0.iter().format_with(", ", |(name, reason), out| out(&format_args!("{name} {reason}"))))]
    NoCandidate(BTreeMap<MemberName, Ineligible>),
    #[error("{member} was elected at {elected} and stands at {found} now. Elect again")]
    Outdated { member: MemberName, elected: Position, found: Position },
}

impl ElectionError {
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Held(_) | Self::Outdated { .. } | Self::Superseded { .. } => true,
            Self::NoCandidate(members) => members.values().any(Ineligible::is_transient),
            Self::Writing(_) | Self::Promoted { .. } => false,
        }
    }
}

// --- [PROMOTION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Promotion {
    pub member: MemberName,
    pub former: MemberName,
    pub end: Position,
    pub position: Position,
    pub loss: Loss,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Election {
    pub async fn promote<T, E: From<PostgresError>>(
        self,
        fence: &impl Fence,
        connection: &mut PgConnection,
        within: Duration,
        settle: impl AsyncFnOnce(&Promotion) -> Result<T, E>,
    ) -> Result<(Promotion, T), E> {
        let promoting = async {
            let promotion = self.take_over(fence, &mut *connection, within).await?;
            let settled = settle(&promotion).await?;
            Ok::<_, E>((promotion, settled))
        };
        let outcome = promoting.await;
        drop(sqlx::query("SELECT pg_advisory_unlock_all()").execute(connection).await);
        outcome
    }

    async fn take_over(self, fence: &impl Fence, connection: &mut PgConnection, within: Duration) -> Result<Promotion, PostgresError> {
        const HOLD: &str = "SELECT pg_try_advisory_lock(hashtextextended('promotion', 0)) AND pg_try_advisory_lock(hashtextextended('writer', 0))";
        let Self { member, position: elected, former, extent, .. } = self;
        let timeline = extent.until.timeline;
        let refused = |reason: fmt::Arguments<'_>| PostgresError::refused(format_args!("member `{member}`"), reason);
        (*fence.member() == former).ok_or_else(|| refused(format_args!("cannot take over from `{former}`, as the fence holds `{}`", fence.member())))?;
        let database = sqlx::query_scalar::<_, String>("SELECT current_database()::text").fetch_one(&mut *connection).await?;
        (database == ADMINISTRATOR).ok_or_else(|| refused(format_args!("has its locks in database `{ADMINISTRATOR}`, and this session is in `{database}`")))?;
        let is_free = sqlx::query_scalar::<_, bool>(HOLD).fetch_one(&mut *connection).await?;
        is_free.ok_or_else(|| ElectionError::Held(BTreeSet::from([member.clone()])))?;
        execute(&mut *connection, format!("SET LOCAL lock_timeout = {}; SELECT pg_advisory_lock({SWITCHOVER})", milliseconds(within).max(1))).await?;
        let Member { name, position: found, role, .. } = Member::observe(&mut *connection).await?;
        let is_elected = found.system == elected.system && name.as_ref() == Some(&member);
        is_elected.ok_or_else(|| {
            refused(format_args!("is not the server this connection leads to. That one belongs to cluster {} and has `primary_slot_name = '{}'`", found.system, name.iter().format("")))
        })?;
        let held = match role {
            Role::Writer { .. } => None,
            Role::Standby(Standby { receiver, received, replayed, .. }) => {
                let is_unchanged = found.timeline == elected.timeline && receiver != Some(WalReceiverStatus::Streaming) && (replayed == elected.lsn || received == Some(elected.lsn));
                is_unchanged.ok_or_else(|| ElectionError::Outdated { member: member.clone(), elected, found })?;
                pass_timelines(&mut *connection, &member, found.timeline + 1..=timeline, within).await?;
                sqlx::query("SELECT pg_promote(false) WHERE pg_is_in_recovery()").execute(&mut *connection).await?;
                Some(elected.lsn)
            }
        };
        let promoting = poll(within, async || {
            let observed = Member::observe(&mut *connection).await?;
            Ok(if observed.is_writer() { Ok(observed) } else { Err(()) })
        });
        let promoted = promoting.await?.map_err(|_| refused(format_args!("has not ended its recovery within {within:?}. Repeat the promotion")))?;
        execute(connection, KEEP_PASSED.to_owned()).await?;
        let position = promoted.position;
        let end = promoted.fork_of(elected.timeline).map(|lsn| Position { lsn, ..elected });
        let end = end.ok_or_else(|| refused(format_args!("writes on timeline {}, which does not begin where that of {elected} ends. Start it as a standby and elect again", position.timeline)))?;
        Ok(Promotion { member, former, end, position, loss: extent.loss(held.unwrap_or(end.lsn)) })
    }
}

async fn pass_timelines(connection: &mut PgConnection, member: &MemberName, used: RangeInclusive<u32>, within: Duration) -> Result<(), PostgresError> {
    const RECORD: &str = "COPY (SELECT WHERE false) TO PROGRAM ': >>timelines.passed; sync timelines.passed'";
    const PAUSE: &str = "SELECT pg_get_wal_replay_pause_state() = 'paused' FROM pg_wal_replay_pause()";
    if used.is_empty() {
        return Ok(());
    }
    let files = used.map(|timeline| format!("pg_wal/{timeline:08X}.history")).join(" ");
    let passing = async {
        execute(&mut *connection, RECORD.to_owned()).await?;
        let pausing = poll(within, async || Ok(sqlx::query_scalar::<_, bool>(PAUSE).fetch_one(&mut *connection).await?.ok_or(())));
        pausing.await?.map_err(|_| PostgresError::refused(format_args!("member `{member}`"), format_args!("has not paused its replay within {within:?}. Repeat the promotion")))?;
        let creating = format!("COPY (SELECT WHERE false) TO PROGRAM 'for file in {files}; do [ -e $file ] || {{ echo $file >>timelines.passed; : >$file; }}; done; sync .'");
        Ok(execute(&mut *connection, creating).await?)
    };
    match passing.await {
        Err(failure) => PostgresError::cleaned(Err(failure), execute(connection, UNDO_PASSING.to_owned()).await.map_err(PostgresError::from)),
        passed => passed,
    }
}
