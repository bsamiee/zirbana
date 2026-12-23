use core::num::NonZero;

use itertools::Itertools;
use nonempty_collections::{NEBTreeSet, NEVec};
use strum::VariantArray;
use zirbana::resource::postgres::SettingsError;

use self::installation::DatabaseWorker;

// --- [MODULES] -------------------------------------------------------------------------

pub mod installation;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ENGINE_ROLE_SUFFIX: usize = {
    const fn longest(roles: &[EngineRole]) -> usize {
        match roles {
            [] => 0,
            [role, rest @ ..] => {
                let (length, remaining) = (suffix(*role).len(), longest(rest));
                if length > remaining { length } else { remaining }
            }
        }
    }
    longest(EngineRole::VARIANTS)
};

pub const MAX_IDENTIFIER_LENGTH: usize = 63;

pub const IDLE_IN_TRANSACTION: (&str, &str) = ("idle_in_transaction_session_timeout", "1min");

pub const POOLER: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(5432).unwrap();

pub const POOLER_PORT: NonZero<u16> = NonZero::new(6432).unwrap();

pub(crate) const PORTS: [NonZero<u16>; 2] = [PORT, POOLER_PORT];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, strum::VariantArray)]
pub enum EngineRole {
    Migrator,
    Mover,
    Reader,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{worker} runs in one database per server, requested by {}", databases.iter().format(", "))]
pub struct WorkerConflict {
    pub worker: DatabaseWorker,
    pub databases: NEBTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstallationError {
    #[error("{}", .0.iter().format(", "))]
    Parameters(Box<NEVec<Self>>),
    #[error(transparent)]
    Settings(#[from] SettingsError),
    #[error("{}", .0.iter().format(", "))]
    WorkerOwners(NEVec<WorkerConflict>),
    #[error("{setting} already belongs to retained database {owner}, but is requested for {requested}")]
    RetainedOwner { setting: String, owner: String, requested: String },
    #[error("{setting} names {configured}, but the extension belongs to {owner}")]
    ConfiguredOwner { setting: String, configured: String, owner: String },
    #[error("pgactive requires wal_level=logical")]
    ActiveWal,
    #[error("pgactive requires track_commit_timestamp=on")]
    CommitTimestamp,
    #[error("pg_squeeze requires wal_level=replica or logical")]
    SqueezeWal,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn engine_role(spelling: &str, role: EngineRole) -> String { format!("{spelling}{}", suffix(role)) }

const fn suffix(role: EngineRole) -> &'static str {
    match role {
        EngineRole::Migrator => "_owner",
        EngineRole::Mover => "_mover",
        EngineRole::Reader => "_read",
    }
}
