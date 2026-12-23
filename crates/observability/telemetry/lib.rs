#![cfg_attr(feature = "receiver", feature(error_reporter))]

pub mod availability;
#[cfg(feature = "docker")]
pub mod docker;
pub mod errors;
pub mod exceptions;
#[cfg(feature = "history")]
pub mod history;
pub mod host;
mod measurements;
pub mod otlp;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "prometheus")]
pub mod prometheus;
#[cfg(feature = "receiver")]
pub mod receiver;
pub mod records;
#[cfg(feature = "redis")]
pub mod redis;
#[cfg(feature = "history")]
pub mod report;
