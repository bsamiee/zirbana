#![feature(default_field_values)]

// --- [MODULES] -------------------------------------------------------------------------

#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
pub mod autoscaling;
pub mod copies;
pub mod rollout;
#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
mod strategy;
