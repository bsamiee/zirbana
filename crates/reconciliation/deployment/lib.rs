#![feature(default_field_values, deref_patterns, error_reporter, try_blocks, type_changing_struct_update)]

pub mod access;
mod artifact;
pub mod application;
pub mod bindings;
pub mod continuity;
pub mod delivery;
mod error;
pub mod fixture;
pub mod host;
mod hosted;
pub mod housekeeping;
mod ingress;
pub mod inspection;
pub mod inventory;
pub mod local;
pub mod metrics;
pub mod network;
pub mod observation;
pub mod plan;
mod release;
mod remote;
pub mod report;
pub mod retirement;
pub mod rollback;
pub mod rollout;
pub mod services;
pub mod session;
pub mod shares;
mod storage;
mod structure;
pub mod worker;

pub use error::{Cancel, DeploymentError, DriverError, Exchange, Operation, Recovery};
