use core::{iter, num::NonZero, ops::Range, time::Duration};

use itertools::{Itertools, chain};
use jiff::civil::{DateTime, date};
use jiff::{SignedDuration, Span, Timestamp, Unit, tz::Offset};
use serde::Deserialize;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, PgConnection};

use super::retirement::{Change, Stage};
use super::{CalendarSpan, Length, Partitioning};
use crate::installation::{MAX_IDENTIFIER_LENGTH, QualifiedName};
use crate::server::{execute, literal, milliseconds};
use crate::{errors::PostgresError, roles, schema::digest};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST_MONDAY: DateTime = date(1, 1, 1).at(0, 0, 0, 0);

const PARTITIONS_AHEAD: i64 = 4;

const SHORTEST_ADVANCE: SignedDuration = SignedDuration::from_hours(48);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [BOUNDS]

impl CalendarSpan {
    fn after(self, position: i128, times: i64) -> Option<i128> { microseconds(datetime(position)?.checked_add(Span::from(self).checked_mul(times).ok()?).ok()?) }

    fn cell(self, position: i128) -> Option<Range<i128>> {
        let elapsed = |unit| FIRST_MONDAY.until((unit, datetime(position)?)).ok();
        let index = match self.0 {
            Length::Hours(hours) => elapsed(Unit::Hour)?.get_hours() / hours,
            Length::Months(months) => elapsed(Unit::Month)?.get_months() / months,
        };
        let bound = |index: i32| self.after(microseconds(FIRST_MONDAY)?, index.into());
        Some(bound(index)?..bound(index + 1)?)
    }
}

impl Partitioning {
    const fn divides(&self, key: Key) -> bool {
        match (self, key) {
            (Self::Time { every: CalendarSpan(Length::Hours(hours)), .. }, Key::Date) => hours.rem_euclid(24) == 0,
            (Self::Time { .. }, Key::Date | Key::Timestamp | Key::Timestamptz | Key::Uuid) | (Self::Count { .. }, Key::Int2 | Key::Int4 | Key::Int8) => true,
            (Self::Time { .. }, Key::Int2 | Key::Int4 | Key::Int8) | (Self::Count { .. }, Key::Date | Key::Timestamp | Key::Timestamptz | Key::Uuid) => false,
        }
    }

    pub(crate) const fn retires(&self) -> bool { matches!(self, Self::Time { keep: Some(_), .. } | Self::Count { keep: Some(_), .. }) }

    fn cell(&self, position: i128) -> Option<Range<i128>> {
        match *self {
            Self::Time { every, .. } => every.cell(position),
            Self::Count { every, .. } => {
                let size = NonZero::<i128>::from(every).get();
                let start = position - position.rem_euclid(size);
                Some(start..start + size)
            }
        }
    }

    fn expiry(&self, newest: i128) -> Option<i128> {
        match *self {
            Self::Time { keep, .. } => keep?.after(newest, -1),
            Self::Count { keep, .. } => Some(newest.saturating_sub(keep?.get().into())),
        }
    }

    fn advance(&self, position: i128) -> Option<i128> {
        match *self {
            Self::Time { ahead: Some(ahead), .. } => ahead.after(position, 1),
            Self::Count { ahead: Some(ahead), .. } => Some(position + i128::from(ahead.get())),
            Self::Time { ahead: None, .. } | Self::Count { ahead: None, .. } => self.default_advance(position),
        }
    }

    fn default_advance(&self, position: i128) -> Option<i128> {
        match *self {
            Self::Time { every, .. } => Some(every.after(position, PARTITIONS_AHEAD)?.max(position + SHORTEST_ADVANCE.as_micros())),
            Self::Count { every, .. } => Some(position + i128::from(every.get()) * i128::from(PARTITIONS_AHEAD)),
        }
    }

    fn count(&self, position: i128) -> Option<i128> {
        let (cell, oldest) = (self.cell(position)?, self.expiry(position).unwrap_or(position));
        Some((self.advance(position)? - oldest) / (cell.end - cell.start) + 1)
    }
}

struct Window {
    oldest: i128,
    regular: i128,
    advance: i128,
}

// --- [CATALOG]

#[derive(Debug, Clone, Copy, strum::EnumString)]
#[strum(serialize_all = "lowercase")]
enum Key {
    Date,
    Int2,
    Int4,
    Int8,
    Timestamp,
    Timestamptz,
    Uuid,
}

impl Key {
    fn literal(self, position: i128) -> Option<String> {
        let within = |greatest: i64| (position <= greatest.into()).then(|| format!("'{position}'"));
        match self {
            Self::Date => datetime(position).map(|at| format!("'{}'", at.date())),
            Self::Int2 => within(i16::MAX.into()),
            Self::Int4 => within(i32::MAX.into()),
            Self::Int8 => within(i64::MAX),
            Self::Timestamp => datetime(position).map(|at| format!("'{at}'")),
            Self::Timestamptz => datetime(position).map(|at| format!("'{at}+00'")),
            Self::Uuid => u64::try_from(position / 1000).ok().map(|time| format!("'{:08x}-{:04x}-7000-8000-000000000000'", time >> 16, time & 0xFFFF)),
        }
    }

    fn suffix(self, position: i128) -> Option<String> {
        match self {
            Self::Int2 | Self::Int4 | Self::Int8 => Some(position.to_string()),
            Self::Date | Self::Timestamp | Self::Timestamptz | Self::Uuid => datetime(position).map(|at| match (at.hour(), at.minute(), at.second()) {
                (0, 0, 0) => at.strftime("%Y%m%d").to_string(),
                _ => at.strftime("%Y%m%d_%H%M%S").to_string(),
            }),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct Observed {
    owner: String,
    storage: String,
    has_default: bool,
    key: Option<String>,
    column: Option<String>,
    next: i64,
    locks_per_partition: u64,
    available_locks: u64,
    partitions: Vec<Partition>,
}

impl Observed {
    fn admit(self, partitioning: &Partitioning) -> Result<(Key, String, Self), Refusal> {
        let (data_type, column) = self.key.as_deref().zip(self.column.clone()).ok_or(Refusal::Unpartitioned)?;
        let key = data_type.parse::<Key>().ok().filter(|&key| partitioning.divides(key)).ok_or_else(|| Refusal::Key { data_type: data_type.to_owned() })?;
        (!(self.has_default && partitioning.retires())).ok_or(Refusal::DefaultPartition)?;
        Ok((key, column, self))
    }
}

#[derive(Debug, Deserialize)]
struct Partition {
    name: QualifiedName,
    lower: Option<i64>,
    upper: Option<i64>,
    stage: Stage,
    is_retired: bool,
    has_storage: bool,
}

impl Partition {
    fn range(&self) -> Range<i128> { self.lower.map_or(i128::MIN, i128::from)..self.upper.map_or(i128::MAX, i128::from) }
}

// --- [TABLES]

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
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

#[derive(Debug)]
pub(crate) struct Table<'declared> {
    pub(crate) name: &'declared QualifiedName,
    partitioning: &'declared Partitioning,
    owner: String,
    storage: String,
    key: Key,
    column: String,
    next: i128,
    newest: Option<i128>,
    locks_per_partition: u64,
    available_locks: u64,
    partitions: Vec<Partition>,
}

impl<'declared> Table<'declared> {
    pub(crate) const QUERY: &str = include_str!("table.sql");

    pub(crate) fn new(name: &'declared QualifiedName, partitioning: &'declared Partitioning, observed: Option<Observed>) -> Result<Self, Refusal> {
        let (key, column, Observed { owner, storage, next, locks_per_partition, available_locks, partitions, .. }) = observed.ok_or(Refusal::Absent)?.admit(partitioning)?;
        let next = i128::from(next);
        let newest = match partitioning {
            Partitioning::Time { .. } => Some(next),
            Partitioning::Count { .. } => None,
        };
        Ok(Self { name, partitioning, owner, storage, key, column, next, newest, locks_per_partition, available_locks, partitions })
    }

    pub(crate) async fn read(connection: &mut PgConnection, name: &'declared QualifiedName, partitioning: &'declared Partitioning) -> Result<Result<Self, Refusal>, sqlx::Error> {
        let observed = sqlx::query_scalar::<_, Json<Observed>>(Self::QUERY).bind(name.sql()).fetch_optional(&mut *connection).await?;
        match Self::new(name, partitioning, observed.map(|Json(observed)| observed)) {
            Ok(table @ Self { newest: None, .. }) => {
                let newest = highest(connection, &table.column, &table.partitions).await?.map(i128::from);
                Ok(Ok(Self { newest, ..table }))
            }
            table => Ok(table),
        }
    }

    pub(crate) fn excess(&self) -> Option<Refusal> {
        let declared = self.partitioning.count(self.position()).and_then(|count| u64::try_from(count).ok());
        let existing = u64::try_from(self.partitions.len()).unwrap_or(u64::MAX);
        let needed = declared.map_or(existing, |declared| declared.max(existing)).saturating_mul(self.locks_per_partition);
        (needed > self.available_locks).then_some(Refusal::Locks { needed, available: self.available_locks })
    }

    pub(crate) fn missing(&self) -> Vec<MissingPartition<'_>> {
        self.window().map_or_default(|Window { oldest, regular, advance }| {
            let (partitioning, position) = (self.partitioning, self.position());
            let ranges = self.partitions.iter().map(Partition::range);
            let ends = chain!([oldest], ranges.clone().map(|range| range.end));
            let starts = chain!(ranges.map(|range| range.start), [i128::MAX]);
            let gaps = iter::zip(ends, starts).map(|(end, start)| end.max(oldest)..start).filter(|gap| !gap.is_empty() && gap.start <= advance);
            let cell = move |at: i128| if at < regular { Some(oldest..regular) } else { partitioning.cell(at) };
            let cells = gaps.flat_map(move |gap| {
                let cells = iter::successors(cell(gap.start), move |previous| cell(previous.end));
                cells.map(move |cell| cell.start.max(gap.start)..cell.end.min(gap.end)).take_while(move |cell| !cell.is_empty() && cell.start <= advance)
            });
            let (past, due): (Vec<_>, Vec<_>) = cells.partition(|cell| cell.end <= position);
            chain!(due, past.into_iter().rev()).filter_map(|cell| self.partition(&cell)).collect()
        })
    }

    fn position(&self) -> i128 { self.newest.map_or(self.next, |newest| newest.max(self.next)) }

    fn window(&self) -> Option<Window> {
        let (partitioning, position, excess) = (self.partitioning, self.position(), self.excess());
        let current = partitioning.cell(position)?.start;
        let advance = if excess.is_none() { partitioning.advance(position)? } else { partitioning.default_advance(position)? };
        let bounds = self.partitions.iter().map(Partition::range).flat_map(|range| [range.start, range.end]);
        let (first, last) = bounds.filter(|&bound| bound <= position).minmax().into_option().unwrap_or((current, current));
        let since = |earliest: i128| partitioning.cell(earliest).map_or(first, |cell| cell.start.max(first));
        let (oldest, regular) = match (partitioning, partitioning.expiry(position)) {
            (Partitioning::Count { .. }, _) => (last.max(current), last.max(current)),
            (Partitioning::Time { .. }, Some(expiry)) if excess.is_none() => (since(expiry), since(expiry)),
            (Partitioning::Time { .. }, expiry) => {
                let oldest = expiry.map_or(first, since);
                (oldest, since(2 * position - advance).max(oldest))
            }
        };
        Some(Window { oldest, regular, advance })
    }

    pub(crate) fn detachments(&self) -> impl Iterator<Item = Change<'_>> {
        let by_progress = self.partitions.iter().sorted_by_key(|partition| partition.stage == Stage::Attached);
        by_progress.filter_map(move |partition| match (partition.stage, self.is_expired(partition)) {
            (stage, true) => Some(Change::retirement(self.name, &partition.name, stage)),
            (Stage::Detaching, false) => Some(Change::completion(self.name, &partition.name)),
            (Stage::Attached | Stage::Detached | Stage::Unrelated, false) => None,
        })
    }

    pub(crate) fn retentions(&self) -> impl Iterator<Item = Change<'_>> {
        let retained = self.partitions.iter().filter(move |partition| partition.is_retired && partition.stage == Stage::Attached && !self.is_expired(partition));
        retained.map(|partition| Change::retention(&partition.name))
    }

    fn is_expired(&self, partition: &Partition) -> bool { self.newest.and_then(|newest| self.partitioning.expiry(newest)).is_some_and(|expiry| partition.range().end <= expiry) }

    fn partition(&self, range: &Range<i128>) -> Option<MissingPartition<'_>> {
        let (table, suffix) = (&self.name.name, self.key.suffix(range.start)?);
        let room = MAX_IDENTIFIER_LENGTH - "_".len() - suffix.len();
        let name = match table.split_at(table.floor_char_boundary(room)) {
            (whole, "") => format!("{whole}_{suffix}"),
            (..) => {
                let distinction = format!("_{:.8}", digest([table]));
                format!("{}{distinction}_{suffix}", table.split_at(table.floor_char_boundary(room - distinction.len())).0)
            }
        };
        let bounds = format!("FROM ({}) TO ({})", self.key.literal(range.start)?, self.key.literal(range.end).as_deref().unwrap_or("MAXVALUE"));
        Some(MissingPartition { table: self, name: QualifiedName { schema: self.name.schema.clone(), name }, bounds })
    }
}

#[derive(Debug, derive_more::Display)]
#[display(
    "CREATE TABLE {child} (LIKE {parent} INCLUDING ALL EXCLUDING IDENTITY EXCLUDING INDEXES EXCLUDING STATISTICS) {storage}; ALTER TABLE ONLY {parent} ATTACH PARTITION {child} FOR VALUES {bounds}",
    child = name.sql(), parent = table.name.sql(), storage = table.storage
)]
pub(crate) struct MissingPartition<'table> {
    table: &'table Table<'table>,
    pub(crate) name: QualifiedName,
    bounds: String,
}

impl MissingPartition<'_> {
    pub(crate) async fn create(&self, connection: &mut PgConnection, lock_timeout: Duration) -> Result<(), PostgresError> {
        const CREATION: &str = include_str!("creation.sql");
        let Self { table: Table { name: table, owner, .. }, name, .. } = self;
        roles::assume(&mut *connection, &[owner]).await?;
        let limit = milliseconds(lock_timeout).max(1).to_string();
        let settings = [
            ("lock_timeout", limit.clone()),
            ("statement_timeout", limit),
            ("role", owner.clone()),
            ("partitions.parent", table.sql()),
            ("partitions.name", name.sql()),
            ("partitions.creation", self.to_string()),
        ];
        let settings = settings.iter().format_with("; ", |(setting, value), write| write(&format_args!("SET LOCAL {setting} = {}", literal(value))));
        Ok(execute(connection, format!("{settings};\n{CREATION}")).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn highest(connection: &mut PgConnection, column: &str, partitions: &[Partition]) -> Result<Option<i64>, sqlx::Error> {
    for Partition { name, .. } in partitions.iter().rev().filter(|partition| partition.has_storage) {
        let value = sqlx::query_scalar::<_, Option<i64>>(AssertSqlSafe(format!("SELECT max({column})::bigint FROM {}", name.sql()))).fetch_one(&mut *connection).await?;
        if value.is_some() {
            return Ok(value);
        }
    }
    Ok(None)
}

fn datetime(position: i128) -> Option<DateTime> { Timestamp::from_microsecond(i64::try_from(position).ok()?).ok().map(|time| Offset::UTC.to_datetime(time)) }

fn microseconds(time: DateTime) -> Option<i128> { Offset::UTC.to_timestamp(time).ok().map(|time| time.as_microsecond().into()) }
