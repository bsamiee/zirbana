#![feature(error_reporter)]

use core::error::Error;
use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use cargo_metadata::MetadataCommand;
use clap::Parser;
use tokio::runtime::Builder;

// --- [MODULES] -------------------------------------------------------------------------

mod images;
mod packages;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about)]
enum Command {
    #[command(about = "Regenerate the declarations, connection types and worker protocol of the SDKs")]
    Generate,
    #[command(about = "Update image pins from their registry tags")]
    PinImages {
        #[arg(value_name = "KEY", help = "Image names to pin, with all images selected by default")]
        keys: Vec<String>,
    },
}

impl Command {
    fn run(self) -> Result<(), Box<dyn Error>> {
        let workspace = MetadataCommand::new().no_deps().exec()?;
        match self {
            Self::Generate => packages::generate(workspace.workspace_root.as_std_path()),
            Self::PinImages { keys } => Builder::new_current_thread().enable_all().build()?.block_on(images::pin(&workspace, &keys.into_iter().collect())),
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
