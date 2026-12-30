#![feature(default_field_values)]

use zirbana_accounts::Provider;

// --- [MODULES] -------------------------------------------------------------------------

mod cache_rules;
mod certificates;
mod hostnames;
mod tunnels;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Cloudflare;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use cache_rules::CacheRules;
pub use certificates::check_certificate;
pub use tunnels::connectors::{Connector, Replica, RunParameters};
pub use tunnels::routes::{PathRoute, Routes};
pub use tunnels::{Tunnel, Tunnels};
