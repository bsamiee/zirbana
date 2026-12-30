#![feature(associated_type_defaults, default_field_values, error_reporter, nonpoison_mutex, once_cell_try, sync_nonpoison, type_changing_struct_update)]
#![cfg_attr(feature = "google-compute", feature(macro_metavar_expr_concat))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "aws-sdk")]
pub mod aws_sdk;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "cloudflare")]
pub mod cloudflare;
mod comparison;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "doppler")]
pub mod doppler;
mod errors;
pub mod github;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
pub mod hostinger;
pub mod http;
#[cfg(feature = "incus")]
pub mod incus;
mod natives;
#[cfg(feature = "neon")]
pub mod neon;
#[cfg(feature = "object-store")]
pub mod object_store;
#[cfg(feature = "openbao")]
pub mod openbao;
mod operations;
mod orders;
mod polling;
mod provider;
pub mod quotas;
pub mod reconciliation;
mod resource;
mod supplier;
mod survey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use comparison::{Comparison, Difference, SyncStatus};
pub use errors::{Answer, Call, ProviderError, Refusal, present};
pub use http::{Cache, fail_fast};
pub use natives::{Kind, Natives, observed, observed_with};
pub use operations::{MutationBatch, Operation, OperationReceipt, Progress};
pub use orders::{Guarantees, Idempotency, Recovery, Submission};
pub use polling::{Deadline, Limits, Pending, PollingBackoff, uncontended};
pub use provider::{Company, Provider, is_same};
pub use resource::{Discovery, Fixed, Holder, Identity, Location, Lookup, NativeScope, ObjectReference, Observation, Owner, Ownership, Resource, SecretVersion};
pub use supplier::{Scope, Supplier};
pub use survey::{Declaration, Records, Survey, Surveyed};
