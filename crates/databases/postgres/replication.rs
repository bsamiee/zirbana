use core::{iter, str::FromStr};
use std::collections::BTreeMap;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{DeserializeFromStr, SerializeDisplay};
use sqlx::PgConnection;
use sqlx::types::Text;

use crate::schema::installation::{Privileges, SchemaObjects};
use crate::{errors::PostgresError, installation::MAX_IDENTIFIER_LENGTH, server::execute, statistics::Sample};

// --- [MODULES] -------------------------------------------------------------------------

mod failover;
mod members;
mod membership;
mod modes;
mod quorum;
mod reads;
mod routing;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: SchemaObjects<'static> =
    SchemaObjects { name: "wal_positions", declaration: include_str!("replication/wal_positions.sql"), rows: "", privileges: Privileges::PublicRoutines, .. };

pub(crate) const SWITCHOVER: i64 = i64::from_be_bytes(*b"failover");

pub(crate) const UNARCHIVED: &str = "unarchived_wal";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, derive_more::Display)]
#[display("{:X}/{:08X}", _0 >> u32::BITS, _0 & u64::from(u32::MAX))]
pub struct Lsn(pub u64);

impl Lsn {
    pub const fn bytes_since(self, earlier: Self) -> u64 { self.0.saturating_sub(earlier.0) }
}

impl FromStr for Lsn {
    type Err = InvalidPosition;

    fn from_str(text: &str) -> Result<Self, InvalidPosition> {
        let is_hexadecimal = |digits: &str| digits.len() <= 8 && digits.bytes().all(|digit| digit.is_ascii_hexdigit());
        let half = |digits: &str| is_hexadecimal(digits).then(|| u32::from_str_radix(digits, 16)).and_then(Result::ok).map(u64::from);
        let halves = text.split_once('/').and_then(|(high, low)| Some((half(high)?, half(low)?)));
        halves.map(|(high, low)| Self((high << u32::BITS) | low)).ok_or_else(|| InvalidPosition(text.to_owned()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[display("timeline {id} of cluster {system}")]
pub struct Timeline {
    pub system: u64,
    pub id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, SerializeDisplay, DeserializeFromStr, derive_more::Display)]
#[display("{system}-{timeline}-{lsn}")]
pub struct Position {
    pub system: u64,
    pub timeline: u32,
    pub lsn: Lsn,
}

impl FromStr for Position {
    type Err = InvalidPosition;

    fn from_str(text: &str) -> Result<Self, InvalidPosition> {
        let parts = text.split_once('-').and_then(|(system, rest)| Some((system, rest.split_once('-')?)));
        let position = parts.and_then(|(system, (timeline, lsn))| Some(Self { system: system.parse().ok()?, timeline: timeline.parse().ok()?, lsn: lsn.parse().ok()? }));
        position.ok_or_else(|| InvalidPosition(text.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` is no position in the WAL of PostgreSQL")]
pub struct InvalidPosition(String);

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, SerializeDisplay, DeserializeFromStr, derive_more::Display)]
pub struct MemberName(String);

impl MemberName {
    pub fn unused(stem: &str, taken: impl Fn(&Self) -> bool) -> Result<Self, InvalidMemberName> {
        let own = stem.replace('-', "_");
        let numbered = (2_u32..).map(|number| {
            let suffix = format!("_{number}");
            own.chars().take(MAX_IDENTIFIER_LENGTH - suffix.len()).chain(suffix.chars()).collect::<String>()
        });
        let mut names = iter::once(own.clone()).chain(numbered).map(|name| name.parse::<Self>());
        names.find(|name| name.as_ref().map_or(true, |name| !taken(name))).unwrap_or_else(|| own.parse())
    }
}

impl FromStr for MemberName {
    type Err = InvalidMemberName;

    fn from_str(text: &str) -> Result<Self, InvalidMemberName> {
        let is_slot_name =
            matches!(text.len(), 1..=MAX_IDENTIFIER_LENGTH) && text.bytes().all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_')) && !["pg_conflict_detection", UNARCHIVED].contains(&text);
        is_slot_name.then(|| Self(text.to_owned())).ok_or_else(|| InvalidMemberName(text.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` cannot name a member, as its replication slot takes up to {MAX_IDENTIFIER_LENGTH} lowercase letters, digits and underscores")]
pub struct InvalidMemberName(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryPoint {
    pub time: Timestamp,
    pub archived_through: Option<Timestamp>,
}

impl Sample for RecoveryPoint {
    const QUERY: &'static str =
        concat!("SELECT json_build_object('time', statement_timestamp(), 'archived_through', CASE WHEN NOT pg_is_in_recovery() THEN (", include_str!("replication/archived_through.sql"), ") END)");
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn install(connection: &mut PgConnection) -> Result<(), PostgresError> { SCHEMA.reconcile(connection).await.map(drop) }

pub async fn is_followed(connection: &mut PgConnection, position: Lsn) -> Result<bool, PostgresError> {
    let followed = sqlx::query_scalar(
        r#"SELECT NOT EXISTS (SELECT FROM pg_stat_replication WHERE state IS DISTINCT FROM 'backup' AND coalesce(coalesce(replay_lsn, flush_lsn) < lsn, true))
            AND NOT EXISTS (SELECT FROM pg_replication_slots WHERE slot_type = 'physical' AND invalidation_reason IS NULL AND restart_lsn < lsn)
            AND (current_setting('archive_mode') = 'off'
                OR NOT EXISTS (SELECT FROM pg_stat_archiver WHERE last_failed_time > coalesce(last_archived_time, '-infinity'))
                AND NOT EXISTS (SELECT FROM pg_ls_archive_statusdir() WHERE name ~ '^[0-9A-F]{8}(\.history|[0-9A-F]{16})\.ready$'
                    AND (name LIKE '%.history.ready' OR substr(name, 9, 16) COLLATE "C" < substr(pg_walfile_name(lsn), 9))))
        FROM CAST($1 AS pg_lsn) lsn"#,
    );
    let sees_followers = sqlx::query_scalar::<_, bool>("SELECT pg_has_role('pg_monitor', 'USAGE')").fetch_one(&mut *connection).await?;
    if sees_followers { Ok(followed.bind(Text(position)).fetch_one(connection).await?) } else { Ok(true) }
}

pub async fn archive_again(connection: &mut PgConnection, since: Lsn) -> Result<(), PostgresError> { Ok(execute(connection, archiving_again(since)).await?) }

pub(crate) fn control_file(printed: &str) -> BTreeMap<&str, &str> { printed.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name, value.trim())).collect() }

pub(crate) fn recorded_position(control: &BTreeMap<&str, &str>, timeline: &str, lsn: &str) -> Result<Position, InvalidPosition> {
    ["Database system identifier", timeline, lsn].map(|name| control.get(name).copied().unwrap_or_default()).join("-").parse()
}

pub(crate) fn archiving_again(since: Lsn) -> String {
    format!(
        r#"COPY (
            SELECT max(name COLLATE "C") FROM pg_ls_waldir() WHERE name ~ '^[0-9A-F]{{24}}$' AND substr(name, 9) COLLATE "C" >= substr(pg_walfile_name('{since}'), 9) GROUP BY substr(name, 9)
            UNION ALL SELECT name FROM pg_ls_waldir() WHERE name LIKE '%.history'
        ) TO PROGRAM 'set -e; cd pg_wal/archive_status; while read -r name; do [ ! -e $name.done ] || mv $name.done $name.ready; done; sync .'; SELECT pg_reload_conf()"#
    )
}

pub async fn archived_through(connection: &mut PgConnection) -> Result<Option<Timestamp>, PostgresError> { Ok(RecoveryPoint::observe(connection).await?.archived_through) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::failover::{Election, ElectionError, Fence, Former, LastPosition, Loss, Objection, Promotion};
#[cfg(feature = "docker")]
pub(crate) use self::failover::{KEEP_PASSED, UNDO_PASSING};
pub use self::members::{Member, Role, Standby};
#[cfg(feature = "docker")]
pub(crate) use self::membership::{AUTHORITY, expose};
pub use self::membership::{Address, Membership};
pub use self::modes::{DataDirectory, Mode, Verdict};
pub use self::quorum::{Nonvoter, Policy, Quorum};
pub use self::reads::{Isolation, Unreached};
pub use self::routing::{Activity, BootTime, Reading, Routing};
