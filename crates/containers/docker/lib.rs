#![feature(default_field_values, deref_patterns, iter_next_chunk, once_cell_try)]

mod command;
mod resources;
pub mod access;
pub mod archive;
pub mod container;
pub mod deadline;
pub mod download;
pub mod endpoint;
pub mod error;
pub mod group;
pub mod guest;
pub mod network;
pub mod project;
pub mod readiness;
pub mod replacement;
pub mod rollout;
pub mod sweep;
