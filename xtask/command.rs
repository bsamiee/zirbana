use core::error::Error;

use cargo_metadata::MetadataCommand;
use clap::Parser;
use semver::Version;

use crate::{images, packages};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Parser)]
#[command(about)]
pub(crate) enum Command {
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

impl Command {
    pub(crate) fn run(self) -> Result<(), Box<dyn Error>> {
        let workspace = MetadataCommand::new().no_deps().exec()?;
        match self {
            Self::Generate { version } => packages::generate(workspace.workspace_root.as_std_path(), version.as_ref()),
            Self::Images { keys } => tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(images::pin(&workspace, &keys)),
        }
    }
}
