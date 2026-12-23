#![feature(once_cell_try)]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "reconciliation")]
mod challenges;
#[cfg(feature = "reconciliation")]
mod changes;
mod delegation;
mod errors;
mod propagation;
mod records;
mod zones;

#[cfg(feature = "reconciliation")]
pub use changes::{ChangeId, Concurrency, RecordChange, RecordPlan};
pub use errors::DnsError;
pub use propagation::{Answer, NameServerAnswers, Propagation, propagation, withdrawal};
pub use records::{Name, RData, RecordKey, RecordSet, RecordType, Ttl};
#[cfg(feature = "reconciliation")]
pub use zones::CreatedZone;
#[cfg(feature = "azure")]
pub use zones::azure_dns;
#[cfg(feature = "google")]
pub use zones::cloud_dns;
#[cfg(feature = "cloudflare")]
pub use zones::cloudflare;
#[cfg(feature = "digitalocean")]
pub use zones::digitalocean;
#[cfg(feature = "aws")]
pub use zones::route53;
pub use zones::{FoundZone, Visibility, Zone, ZoneClient, ZoneIdentity, Zones};
