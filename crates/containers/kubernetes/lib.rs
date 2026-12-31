#![feature(default_field_values, error_reporter, mut_restriction)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod claims;
mod client;
mod errors;
pub mod files;
mod namespaces;
pub mod nodes;
pub mod objects;
mod pods;
pub mod program;
pub mod proposal;
mod quotas;
pub mod routes;
pub mod services;
pub mod sessions;
pub mod tasks;
pub mod traffic;
pub mod versions;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use client::{Access, Cluster, Namespace, Owner, Scope};
pub use errors::{KubernetesError, ObjectName};
pub use namespaces::NamespaceStatus;
pub use pods::Obstacle;
pub use quotas::Room;
