#![feature(once_cell_try)]
#![cfg_attr(feature = "azure", feature(iter_next_chunk))]
#![cfg_attr(feature = "google-compute", feature(macro_metavar_expr, macro_metavar_expr_concat))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(any(feature = "azure", feature = "google"))]
mod cache;
#[cfg(feature = "google-sql")]
pub mod cloud_sql;
#[cfg(feature = "cloudflare")]
pub mod cloudflare;
#[cfg(feature = "google-compute")]
pub mod compute_engine;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "aws-compute")]
pub mod ec2;
mod errors;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "hostinger")]
pub mod hostinger;
pub mod http;
#[cfg(feature = "incus")]
pub mod incus;
mod provider;
mod resource;

pub use errors::{Call, ProviderError, Refusal};
pub use provider::{Operation, Progress, Provider};
pub use resource::{Adoption, Discovery, Identity, Location, Lookup, Observation, Owner, Recorded, Replay, Resource, Scope, Standing, Submission, Supplier, Unrecorded, is_same};
