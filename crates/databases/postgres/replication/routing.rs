use core::time::Duration;
use std::collections::BTreeMap;

use rustix::time::{ClockId, clock_gettime};
use sqlx::PgConnection;
use sqlx::types::Text;

use super::{Lsn, MemberName, Position, SWITCHOVER};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BootTime(pub Duration);

impl BootTime {
    #[must_use]
    pub fn now() -> Self {
        const CLOCK: ClockId = cfg_select! {
            target_os = "linux" => ClockId::Boottime,
            _ => ClockId::Monotonic,
        };
        Self(Duration::try_from(clock_gettime(CLOCK)).unwrap_or_default())
    }

    #[must_use]
    pub const fn since(self, earlier: Self) -> Duration { self.0.saturating_sub(earlier.0) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub asked: BootTime,
    pub name: Option<MemberName>,
    pub position: Position,
    pub activity: Activity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
pub enum Activity {
    Writing,
    Leaving,
    Following,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Writer<'routing> {
    Serving(&'routing MemberName),
    Leaving(&'routing MemberName),
    Absent,
    Several(Vec<&'routing MemberName>),
}

#[derive(Debug, Clone)]
pub struct Routing {
    system: u64,
    timeline: u32,
    window: Duration,
    written: Vec<(BootTime, Lsn)>,
    readings: BTreeMap<MemberName, Reading>,
}

impl Routing {
    #[must_use]
    pub const fn new(system: u64, timeline: u32, window: Duration) -> Self { Self { system, timeline, window, written: Vec::new(), readings: BTreeMap::new() } }

    #[must_use]
    pub fn observe(self, readings: BTreeMap<MemberName, Reading>) -> Self {
        let is_member = |(name, reading): &(MemberName, Reading)| reading.position.system == self.system && reading.name.as_ref().is_none_or(|own| own == name);
        let readings = readings.into_iter().filter(is_member).collect::<BTreeMap<_, _>>();
        let timeline = readings.values().map(|reading| reading.position.timeline).fold(self.timeline, u32::max);
        let next = Self { timeline, written: Vec::new(), readings, ..self };
        let latest = match next.writer() {
            Writer::Leaving(_) if timeline != self.timeline || self.written.is_empty() => None,
            Writer::Serving(name) | Writer::Leaving(name) => next.readings.get(name).map(|reading| (reading.asked, reading.position.lsn)),
            Writer::Absent | Writer::Several(_) => None,
        };
        let now = next.readings.values().map(|reading| reading.asked).max();
        let is_needed = |&(time, lsn): &(BootTime, Lsn)| now.is_none_or(|now| now.since(time) <= next.window) && latest.is_none_or(|(_, end)| lsn < end);
        let earlier = self.written.into_iter().filter(|entry| timeline == self.timeline && is_needed(entry));
        Self { written: earlier.chain(latest).collect(), ..next }
    }

    #[must_use]
    pub const fn timeline(&self) -> u32 { self.timeline }

    #[must_use]
    pub fn writer(&self) -> Writer<'_> {
        let writers = self.readings.iter().filter(|(_, reading)| reading.position.timeline == self.timeline && reading.activity != Activity::Following).collect::<Vec<_>>();
        match writers.as_slice() {
            [] => Writer::Absent,
            [(name, Reading { activity: Activity::Leaving, .. })] => Writer::Leaving(name),
            [(name, _)] => Writer::Serving(name),
            _ => Writer::Several(writers.into_iter().map(|(name, _)| name).collect()),
        }
    }

    #[must_use]
    pub fn age(&self, member: &MemberName, now: BootTime) -> Option<Duration> {
        let &Reading { position, activity, .. } = self.readings.get(member)?;
        let is_following = activity == Activity::Following && position.timeline == self.timeline;
        let passed = self.written.iter().rfind(|(_, lsn)| *lsn <= position.lsn).filter(|_| is_following);
        passed.map(|&(time, _)| now.since(time))
    }

    #[must_use]
    pub fn reader<K: Ord>(&self, max_staleness: Duration, now: BootTime, distance: impl Fn(&MemberName) -> K) -> Option<&MemberName> {
        self.readings.keys().filter(|name| self.age(name, now).is_some_and(|age| age <= max_staleness)).min_by_key(|name| distance(name))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Reading {
    pub async fn observe(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let asked = BootTime::now();
        let reading = sqlx::query_as::<_, (Option<Text<MemberName>>, Text<Position>, Text<Activity>)>(
            "SELECT nullif(current_setting('primary_slot_name'), ''), concat_ws('-', system_identifier, timeline, lsn),
                CASE WHEN pg_is_in_recovery() THEN 'following' WHEN pg_try_advisory_xact_lock_shared($1) THEN 'writing' ELSE 'leaving' END
            FROM pg_control_system(), LATERAL (
                SELECT last_replayed_end_lsn, last_replayed_tli::bigint FROM pg_stat_recovery
                UNION ALL SELECT lsn, (pg_split_walfile_name(pg_walfile_name(lsn))).timeline_id FROM (SELECT pg_current_wal_flush_lsn() WHERE NOT pg_is_in_recovery()) flushed(lsn)
            ) wal(lsn, timeline)",
        );
        let (name, Text(position), Text(activity)) = reading.bind(SWITCHOVER).fetch_one(connection).await?;
        Ok(Self { asked, name: name.map(|Text(name)| name), position, activity })
    }
}
