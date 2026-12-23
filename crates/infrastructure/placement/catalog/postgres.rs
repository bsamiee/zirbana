use core::num::NonZero;

use strum::VariantArray;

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
