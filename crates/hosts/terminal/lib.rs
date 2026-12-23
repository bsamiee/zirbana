#![feature(error_reporter, nonpoison_mutex, sync_nonpoison)]

pub mod capture;
pub mod console;
mod errors;
pub mod process;
#[cfg(feature = "program")]
pub mod program;
pub mod pty;
pub mod raw_mode;
pub mod standard_streams;

pub use errors::{Operation, TerminalError};
