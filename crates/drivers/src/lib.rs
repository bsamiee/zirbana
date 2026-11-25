//! Drivers make resources real: each one reads a live system, compares, and changes it.
#![feature(deref_patterns, error_reporter, nonpoison_mutex, sync_nonpoison)]

pub mod docker;
pub mod fetch;
pub mod git;
pub mod machine;
pub mod postgres;
pub mod procedure;
pub mod seaweedfs;
pub mod secrets;
pub mod ssh;
pub mod supervisor;
pub mod tend;
pub mod valkey;
