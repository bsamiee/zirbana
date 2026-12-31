#![feature(default_field_values)]

use zirbana_accounts::Provider;

// --- [MODULES] -------------------------------------------------------------------------

#[expect(unnameable_types, reason = "only the contract of the suppliers names a native object")]
mod tunnels;
mod zones;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use tunnels::connectors::{Connection, Connector, Replica, RunParameters};
pub use tunnels::routes::{Route, Routes};
pub use tunnels::{Tunnel, Tunnels};
pub use zones::Zone;
