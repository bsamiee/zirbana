#![feature(error_reporter, exit_status_error)]

use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

use crate::command::Command;

mod command;
mod images;
mod packages;

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> ExitCode {
    Command::parse().run().map_or_else(
        |error| {
            drop(writeln!(io::stderr().lock(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
