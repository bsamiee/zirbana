#![feature(error_reporter, nonpoison_mutex, panic_update_hook, sync_nonpoison, type_changing_struct_update, waker_fn)]

// --- [MODULES] -------------------------------------------------------------------------

pub mod capture;
pub mod console;
pub mod process;
#[cfg(feature = "program")]
pub mod program;
pub mod pty;
pub mod raw_mode;
pub mod standard_streams;

// --- [EXPORTS] -------------------------------------------------------------------------

pub use raw_mode::TerminalError;
