#![feature(error_reporter, iter_next_chunk, mut_restriction, nonpoison_mutex, panic_update_hook, sync_nonpoison, type_changing_struct_update)]
#![cfg_attr(feature = "logs", feature(default_field_values))]
#![cfg_attr(feature = "status-lines", feature(nonpoison_condvar))]

use std::io::{self, ErrorKind};

// --- [MODULES] -------------------------------------------------------------------------

pub mod capture;
pub mod console;
#[cfg(feature = "logs")]
pub mod logs;
pub mod process;
#[cfg(feature = "program")]
pub mod program;
pub mod raw_mode;
pub mod signals;
pub mod standard_streams;
#[cfg(feature = "status-lines")]
pub mod status_lines;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("could not {operation}")]
pub struct TerminalError {
    pub operation: &'static str,
    pub source: io::Error,
}

impl TerminalError {
    pub fn kind(&self) -> ErrorKind { self.source.kind() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn during<Source: Into<io::Error>>(operation: &'static str) -> impl Fn(Source) -> TerminalError + Copy { move |source| TerminalError { operation, source: source.into() } }
