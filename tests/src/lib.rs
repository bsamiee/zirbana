//! Tests of the workspace as one package: golden documents under `fixtures`, and the census of every crate.
#![cfg(test)]
#![feature(default_field_values)]

mod apps;
mod catalog;
mod docker;
mod document;
mod environments;
mod local;
mod metrics;
mod resolver;
mod supervisor;
mod vendors;
