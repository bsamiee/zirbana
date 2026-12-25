use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "client")]
mod console;

#[cfg(feature = "client")]
pub use console::{Pool, PoolerSample};

// --- [VALUES] --------------------------------------------------------------------------

pub const NAME: &str = "pgbouncer";

pub const PORT: NonZero<u16> = NonZero::new(6432).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PoolerLimits {
    pub clients: u64,
    pub users: BTreeMap<String, UserLimits>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserLimits {
    pub pool_size: u64,
    pub connections: u64,
    pub clients: u64,
}

impl fmt::Display for PoolerLimits {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "max_client_conn = {}\n\n[users]\n", self.clients)?;
        self.users.iter().filter(|(role, _)| !role.contains('\'')).try_for_each(|(role, UserLimits { pool_size, connections, clients })| {
            writeln!(out, "'{role}' = pool_size={pool_size} max_user_connections={connections} max_user_client_connections={clients}")
        })
    }
}
