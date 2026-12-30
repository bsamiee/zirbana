#![feature(array_try_map)]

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

pub use errors::DnsError;
pub use publications::{Cached, Convergence, Ownership, Progress, Publication, Stage};
pub use zones::{ZoneClient, ZoneProvider};
