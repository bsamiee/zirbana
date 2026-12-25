#![feature(default_field_values, error_reporter, once_cell_try, type_changing_struct_update)]
#![cfg_attr(any(feature = "aws", feature = "azure", feature = "google"), feature(nonpoison_mutex, sync_nonpoison))]
#![cfg_attr(feature = "google-compute", feature(macro_metavar_expr_concat))]

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "aws")]
pub mod aws;
#[cfg(feature = "aws-sdk")]
pub mod aws_sdk;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(any(feature = "aws", feature = "azure", feature = "google"))]
mod cache;
#[cfg(feature = "google-dns")]
pub mod cloud_dns;
#[cfg(feature = "google-sql")]
pub mod cloud_sql;
#[cfg(feature = "cloudflare")]
pub mod cloudflare;
#[cfg(feature = "google-compute")]
pub mod compute_engine;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "doppler")]
pub mod doppler;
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
mod kind;
#[cfg(feature = "object-store")]
pub mod object_store;
mod provider;
mod reach;
mod resource;
#[cfg(feature = "aws-dns")]
pub mod route53;
mod supplier;
mod survey;

pub use errors::{Call, ProviderError, Refusal, present};
pub use kind::{CONCURRENT_READS, Kind, Natives};
pub use provider::{Company, Looks, Operation, Progress, Provider, Replay, Submission, Writes, uncontended};
pub use reach::look_once;
pub use resource::{Discovery, Identity, Location, Lookup, Observation, Owner, Recorded, is_same};
pub use supplier::{Fixed, Resource, Scope, Standing, Supplier};
pub use survey::{Declaration, Holder, Records, Survey, Surveyed};
