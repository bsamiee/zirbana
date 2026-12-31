#![feature(default_field_values)]
#![cfg_attr(
    not(all(feature = "aws", feature = "azure", feature = "cloudflare", feature = "digitalocean", feature = "google")),
    allow(dead_code, reason = "the suppliers share steps that a build without one of them does not call")
)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod capabilities;
pub mod challenges;
mod changes;
pub mod delegation;
mod errors;
pub mod moves;
pub mod name_servers;
pub mod propagation;
mod publications;
pub mod records;
pub mod zones;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use changes::{RecordChange, Write};
pub use errors::DnsError;
pub use publications::{Cached, Convergence, Ownership, Progress, Publication, Stage};
pub use zones::{ZoneClient, ZoneProvider};
