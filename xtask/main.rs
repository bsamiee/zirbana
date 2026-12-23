#![feature(error_reporter, exit_status_error)]

use core::error::Error;
use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use cargo_metadata::MetadataCommand;
use clap::Parser;
use semver::Version;

mod images;
mod packages;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about = "Maintain the generated packages and pinned images of this repository")]
enum Command {
    #[command(about = "Generate the declaration packages")]
    Generate {
        #[arg(long, help = "Set the version every package shares")]
        version: Option<Version>,
    },
    #[command(about = "Pin images to the digest their tag names now")]
    Images {
        #[arg(value_name = "KEY", help = "Pin these images instead of all")]
        keys: Vec<String>,
    },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn main() -> ExitCode {
    run(Command::parse()).map_or_else(
        |error| {
            drop(writeln!(io::stderr().lock(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}

fn run(command: Command) -> Result<(), Box<dyn Error>> {
    let workspace = MetadataCommand::new().no_deps().exec()?;
    match command {
        Command::Generate { version } => packages::generate(workspace.workspace_root.as_std_path(), version),
        Command::Images { keys } => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(images::pin(&workspace, &keys)),
    }
}
