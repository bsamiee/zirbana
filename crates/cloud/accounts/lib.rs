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
#[cfg(feature = "google-compute")]
pub mod compute_engine;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "doppler")]
pub mod doppler;
#[cfg(feature = "aws-compute")]
pub mod ec2;
mod errors;
pub mod github;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
pub mod hostinger;
pub mod http;
#[cfg(feature = "incus")]
pub mod incus;
#[cfg(feature = "object-store")]
pub mod object_store;
#[cfg(feature = "openbao")]
pub mod openbao;
mod polling;
mod provider;
mod resource;
mod supplier;
mod survey;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use comparison::{Comparison, Difference, SyncStatus};
pub use errors::{Answer, Call, ProviderError, Refusal, present};
pub use http::fail_fast;
pub use polling::{Deadline, Pending, PollingBackoff, STEP_LIMIT, uncontended};
pub use provider::{Company, MutationBatch, Operation, OperationReceipt, Progress, Provider, Replay, Submission};
pub use resource::{Discovery, Identity, Location, Lookup, NativeScope, ObjectReference, Observation, Owner, SecretVersion, is_same};
pub use supplier::{CONCURRENT_READS, Cache, Fixed, Kind, Natives, Resource, Scope, Supplier, observed, observed_with};
pub use survey::{Declaration, Holder, Records, Survey, Surveyed};
