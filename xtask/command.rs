use core::error::Error;
use std::error::Report;
use std::io::{self, Write};
use std::process::ExitCode;

use cargo_metadata::MetadataCommand;
use clap::Parser;
use semver::Version;

use crate::{images, packages};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about)]
pub(crate) enum Command {
    #[command(about = "Regenerate the TypeScript and Python declarations")]
    Generate {
        #[arg(long, help = "Set the shared package version before generating")]
        version: Option<Version>,
    },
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
            Self::Generate { version } => packages::generate(&workspace, version.as_ref()),
            Self::PinImages { keys } => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(images::pin(&workspace, &keys)),
        }
    }
}

pub(crate) fn execute() -> ExitCode {
    Command::parse().run().map_or_else(
        |error| {
            drop(writeln!(io::stderr().lock(), "error: {}", Report::new(error.as_ref())));
            ExitCode::FAILURE
        },
        |()| ExitCode::SUCCESS,
    )
}
