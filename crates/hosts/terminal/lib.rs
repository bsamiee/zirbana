#![feature(error_reporter, nonpoison_mutex, panic_update_hook, sync_nonpoison, type_changing_struct_update, waker_fn)]
#![cfg_attr(feature = "status-lines", feature(nonpoison_condvar))]

// --- [MODULES] -------------------------------------------------------------------------

pub mod capture;
pub mod console;
mod errors;
pub mod process;
#[cfg(feature = "program")]
pub mod program;
pub mod raw_mode;
pub mod signals;
pub mod standard_streams;
#[cfg(feature = "status-lines")]
pub mod status_lines;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use errors::TerminalError;
