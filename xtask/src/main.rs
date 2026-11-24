//! Codegen and checks that need the Rust types.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, Write as _};
use std::path::Path;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

/// Writes and checks what the Rust types state: `zirbana.schema.json`, the generated builders, and each package's version.
#[derive(Debug, Parser)]
#[command(about)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Writes `zirbana.schema.json` and the source generated from it
    Write,
    /// Fails when a written file is stale or a package's version differs from the workspace's
    Check,
}

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    Args::try_parse()
        .map_or_else(
            |error| error.print().map_or_else(sysexits::ExitCode::from, |()| if error.use_stderr() { sysexits::ExitCode::Usage } else { sysexits::ExitCode::Ok }),
            |Args { command }| {
                match command {
                    Command::Write => xtask::write(&root),
                    Command::Check => xtask::check(&root),
                }
                .map_or_else(|error| writeln!(io::stderr(), "error: {}", Report::new(&error)).map_or_else(sysexits::ExitCode::from, |()| error.into()), |()| sysexits::ExitCode::Ok)
            },
        )
        .into()
}
