use std::path::Path;
use std::{env, io};

use sysexits::ExitCode;

// --- [COMPOSITION] ---------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "clap parses these arguments, which `execute` takes so that a test passes its own")]
fn main() -> ExitCode { xtask::execute(env::args_os(), Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/..")), io::stdout(), io::stderr()) }
