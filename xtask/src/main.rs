//! Codegen and checks that need the Rust types.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write as _};
use std::path::Path;

use clap::Parser as _;
use sysexits::ExitCode;
use xtask::Command;

fn main() -> ExitCode {
    Command::try_parse().map_or_else(
        |error| error.print().map_or_else(ExitCode::from, |()| if error.use_stderr() { ExitCode::Usage } else { ExitCode::Ok }),
        |command| {
            xtask::run(command, &Path::new(env!("CARGO_MANIFEST_DIR")).join(".."))
                .map_or_else(|error| writeln!(io::stderr(), "error: {}", Report::new(&error)).map_or_else(ExitCode::from, |()| error.into()), |()| ExitCode::Ok)
        },
    )
}
