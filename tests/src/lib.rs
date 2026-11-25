//! Tests of the workspace as one package: golden documents under `fixtures`, and the metrics of every crate.
#![cfg(test)]
#![feature(default_field_values, deref_patterns)]

mod access;
mod apps;
mod bases;
mod bucket;
mod catalog;
mod deadline;
mod docker;
mod document;
mod environments;
mod executor;
mod guest;
mod local;
mod machine;
mod members;
mod metrics;
mod parts;
mod placement;
mod plan;
mod probe;
mod registry;
mod resolver;
mod resources;
mod secrets;
mod session;
mod shares;
mod spellings;
mod store;
mod streams;
mod supervisor;
mod tend;
mod users;
mod variables;
mod vendors;
