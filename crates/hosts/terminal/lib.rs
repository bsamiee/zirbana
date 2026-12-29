#![feature(error_reporter, nonpoison_condvar, nonpoison_mutex, panic_update_hook, sync_nonpoison, type_changing_struct_update, waker_fn)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod capture;
pub mod console;
pub mod process;
#[cfg(feature = "program")]
pub mod program;
pub mod raw_mode;
pub mod signals;
pub mod standard_streams;
#[cfg(feature = "status-lines")]
pub mod status_lines;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use raw_mode::TerminalError;
