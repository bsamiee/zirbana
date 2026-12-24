#![feature(default_field_values, error_reporter, io_error_too_many_open_files, nonpoison_mutex, sync_nonpoison)]

mod client;
#[cfg(unix)]
pub mod endpoint;
mod errors;
#[cfg(unix)]
mod process;
mod protocol;
pub mod server;

pub use client::{Client, Handle, Isolation, Lease, LeaseKey, LeaseRequest, LeaseState, ReleaseMode, Status};
pub use errors::{LeaseError, Refusal};
#[cfg(unix)]
pub use process::Process;
