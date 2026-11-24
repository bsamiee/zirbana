//! Tests of the workspace as one package: golden documents under `fixtures`, and the census of every crate.
#![cfg(test)]
#![feature(default_field_values)]

mod apps;
mod catalog;
mod census;
mod docker;
mod document;
mod environments;
mod resolver;
mod shapes;
mod supervisor;
mod vendors;
