#![feature(error_reporter, nonpoison_mutex, panic_update_hook, sync_nonpoison, type_changing_struct_update, waker_fn)]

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
