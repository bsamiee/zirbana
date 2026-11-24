//! Codegen and checks that need the Rust types.

#![feature(error_reporter)]

use std::error::Report;
use std::io::{self, ErrorKind, Write as _};
use std::path::Path;

use clap::Parser as _;
use sysexits::ExitCode;
use xtask::Command;

/// A write to stdout whose reader closed its end before the write, as a write no one needed.
fn unread(written: io::Result<()>) -> io::Result<()> { written.or_else(|source| (source.kind() == ErrorKind::BrokenPipe).ok_or(source)) }

fn main() -> ExitCode {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    match Command::try_parse().map(|command| xtask::run(command, manifest.parent().unwrap_or(manifest))) {
        Err(error) if error.use_stderr() => error.print().map(|()| ExitCode::Usage),
        Err(error) => unread(error.print()).map(|()| ExitCode::Ok),
        Ok(Ok(())) => Ok(ExitCode::Ok),
        Ok(Err(error)) => writeln!(io::stderr(), "error: {}", Report::new(&error)).map(|()| error.into()),
    }
    .unwrap_or_else(ExitCode::from)
}
