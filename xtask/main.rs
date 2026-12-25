#![feature(error_reporter)]

use core::error::Error;
use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use cargo_metadata::MetadataCommand;
use clap::Parser;

// --- [MODULES] -------------------------------------------------------------------------

mod packages;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about)]
enum Command {
    #[command(about = "Regenerate the declarations, connection types and worker protocol of the SDKs")]
    Generate,
}

impl Command {
    fn run(self) -> Result<(), Box<dyn Error>> {
        let workspace = MetadataCommand::new().no_deps().exec()?;
        match self {
            Self::Generate => packages::generate(workspace.workspace_root.as_std_path()),
        }
    }
}

// --- [ENTRY_POINTS] --------------------------------------------------------------------

fn main() -> ExitCode {
    Command::parse().run().map_or_else(
        |error| {
            drop(writeln!(io::stderr(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
