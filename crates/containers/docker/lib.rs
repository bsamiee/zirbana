#![feature(default_field_values, deref_patterns, iter_next_chunk, once_cell_try)]

pub mod access;
pub mod archive;
pub mod command;
pub mod container;
pub mod deadline;
mod download;
pub mod endpoint;
mod error;
mod group;
pub mod guest;
pub mod network;
pub mod project;
pub mod readiness;
pub mod replacement;
mod resources;
pub mod rollout;
pub mod sweep;
mod volume;

pub use error::{At, DockerError, GroupRefusal, Held, Holder, Unready};
