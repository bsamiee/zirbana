#![feature(default_field_values)]
#![cfg_attr(feature = "provisioning", feature(error_reporter))]

// --- [MODULES] -------------------------------------------------------------------------

#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
pub mod autoscaling;
pub mod copies;
pub mod rollout;
