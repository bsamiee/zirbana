#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;

// --- [MODULES] -------------------------------------------------------------------------

mod sdks;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about)]
enum Command {
    #[command(about = "Regenerate definitions, connection types, operation bindings and worker protocol")]
    Generate,
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> ExitCode {
    let Command::Generate = Command::parse();
    sdks::generate().map_or_else(
        |error| {
            drop(writeln!(io::stderr(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
