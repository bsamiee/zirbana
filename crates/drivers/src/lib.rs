//! Drivers make resources real: each one reads a live system, compares, and changes it.
#![feature(deref_patterns, error_reporter)]

pub mod docker;
pub mod fetch;
pub mod git;
pub mod postgres;
pub mod secrets;
pub mod supervisor;
pub mod tend;
