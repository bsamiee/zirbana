#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use clap::Parser;
use xtask::Changes;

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
    Changes::new().and_then(|changes| Ok(changes.apply()?)).map_or_else(
        |error| {
            drop(writeln!(io::stderr(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
