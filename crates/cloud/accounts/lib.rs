#![feature(associated_type_defaults, default_field_values, error_reporter, mut_restriction, nonpoison_mutex, once_cell_try, sync_nonpoison, trait_alias, type_changing_struct_update)]
#![cfg_attr(feature = "google-compute", feature(macro_metavar_expr_concat))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "aws-sdk")]
pub mod aws_sdk;
#[cfg(feature = "azure")]
pub mod azure;
pub mod cloudflare;
mod comparison;
pub mod digitalocean;
pub mod doppler;
mod errors;
pub mod github;
#[cfg(feature = "google")]
pub mod google;
pub mod hostinger;
pub mod http;
pub mod incus;
mod natives;
pub mod neon;
#[cfg(feature = "object-store")]
pub mod object_store;
pub mod openbao;
mod operations;
mod orders;
mod polling;
mod provider;
pub mod quotas;
mod resource;
mod supplier;
mod survey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use comparison::{Comparison, Difference, SyncStatus};
pub use errors::{Answer, Call, ProviderError, Refusal, Status, present};
pub use http::{Cache, fail_fast};
pub use natives::{Endpoint, Kind, Natives};
pub use operations::{Mutations, Operation, Progress, gone};
pub use orders::{Act, Awaiting, Conclusion, Evidence, Guarantees, Idempotency, Intent, Journal, Order, Submission};
pub use polling::{Deadline, Limits, Pending, PollingBackoff, uncontended};
pub use provider::{Login, Provider};
pub use resource::{Condition, Discovery, Identity, Location, Lookup, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource, SecretVersion};
pub use supplier::{Scope, Supplier};
pub use survey::{Holder, Records, Survey, Surveyed};
