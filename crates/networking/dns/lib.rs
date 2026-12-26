// --- [MODULES] -------------------------------------------------------------------------

pub mod changes;
mod delegation;
mod errors;
pub mod propagation;
pub mod publications;
pub mod records;
pub mod zones;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::DnsError;
pub use publications::Publication;
pub use zones::{ZoneClient, ZoneProvider};
