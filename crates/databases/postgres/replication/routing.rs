use core::time::Duration;
use std::collections::BTreeMap;

use rustix::time::{ClockId, clock_gettime};
use sqlx::PgConnection;
use sqlx::types::Text;

use super::{Lsn, MemberName, Position, SWITCHOVER, Timeline};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct BootTime(pub Duration);

impl BootTime {
    pub fn now() -> Self {
        const CLOCK: ClockId = cfg_select! {
            target_os = "linux" => ClockId::Boottime,
            _ => ClockId::Monotonic,
        };
        Self(Duration::try_from(clock_gettime(CLOCK)).unwrap_or_default())
    }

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

#[derive(Debug, Clone)]
pub struct Routing {
    timeline: Timeline,
    window: Duration,
    written: Vec<(BootTime, Lsn)>,
    readings: BTreeMap<MemberName, Reading>,
}

impl Routing {
    pub const fn new(timeline: Timeline, window: Duration) -> Self { Self { timeline, window, written: Vec::new(), readings: BTreeMap::new() } }

    pub fn observe(self, readings: BTreeMap<MemberName, Reading>) -> Self {
        let is_member = |(name, reading): &(MemberName, Reading)| reading.position.system == self.timeline.system && reading.name.as_ref().is_none_or(|own| own == name);
        let readings = readings.into_iter().filter(is_member).collect::<BTreeMap<_, _>>();
        let latest = readings.values().map(|reading| reading.position.timeline).fold(self.timeline.id, u32::max);
        let timeline = Timeline { id: latest, ..self.timeline };
        let next = Self { timeline, written: Vec::new(), readings, ..self };
        let latest = match next.writers().as_slice() {
            [(name, activity)] if *activity == Activity::Writing || timeline == self.timeline && !self.written.is_empty() =>
                next.readings.get(*name).map(|reading| (reading.asked, reading.position.lsn)),
            _ => None,
        };
        let now = next.readings.values().map(|reading| reading.asked).max();
        let is_needed = |&(time, lsn): &(BootTime, Lsn)| now.is_none_or(|now| now.since(time) <= next.window) && latest.is_none_or(|(_, end)| lsn < end);
        let earlier = self.written.into_iter().filter(|entry| timeline == self.timeline && is_needed(entry));
        Self { written: earlier.chain(latest).collect(), ..next }
    }

    pub const fn timeline(&self) -> Timeline { self.timeline }

    pub fn writers(&self) -> Vec<(&MemberName, Activity)> {
        let writers = self.readings.iter().filter(|(_, reading)| reading.position.timeline == self.timeline.id && reading.activity != Activity::Following);
        writers.map(|(name, reading)| (name, reading.activity)).collect()
    }

    pub fn age(&self, member: &MemberName, now: BootTime) -> Option<Duration> {
        let &Reading { position, activity, .. } = self.readings.get(member)?;
        let is_following = activity == Activity::Following && position.timeline == self.timeline.id;
        let passed = self.written.iter().rfind(|(_, lsn)| *lsn <= position.lsn).filter(|_| is_following);
        passed.map(|&(time, _)| now.since(time))
    }

    pub fn reader<K: Ord>(&self, max_staleness: Duration, now: BootTime, distance: impl Fn(&MemberName) -> K) -> Option<&MemberName> {
        let is_led = self.writers().len() < 2;
        self.readings.keys().filter(|name| is_led && self.age(name, now).is_some_and(|age| age <= max_staleness)).min_by_key(|name| distance(name))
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
