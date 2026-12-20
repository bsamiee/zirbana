#![feature(error_reporter, exit_status_error)]

use core::num::NonZero;
use std::error::Report;
use std::io::{self, Write};
use std::path::PathBuf;
use std::{process, thread};

use cargo_metadata::MetadataCommand;
use clap::{Parser, Subcommand};
use secrecy::SecretString;
use semver::Version;
use sysexits::ExitCode;
use zirbana_document::registry::DOCKER_AUTH_CONFIG;

mod artifacts;
mod catalog;
mod error;
mod workspace;

use crate::error::Failure;

#[derive(Debug, Parser)]
#[command(about = "Generate declaration packages and update image catalogs")]
struct Arguments {
    #[arg(long, global = true, help = "Report changes without writing files")]
    dry_run: bool,
    #[command(subcommand)]
    command: Operation,
}

#[derive(Debug, Subcommand)]
enum Operation {
    #[command(about = "Generate the document schema and declaration packages")]
    Write {
        #[arg(long, help = "Set the shared workspace version")]
        version: Option<Version>,
    },
    #[command(about = "Resolve catalog image tags to multi-platform digests")]
    Bump {
        #[arg(long = "image", value_name = "KEY", help = "Resolve these keys instead of all catalog images")]
        images: Vec<String>,
        #[arg(long, value_name = "KEY", help = "Leave these image keys pinned")]
        exclude: Vec<String>,
    },
    #[command(about = "Pin images to published OCI digests")]
    Pin {
        catalog: PathBuf,
        #[arg(value_name = "KEY=SHA256:DIGEST", required = true)]
        assignments: Vec<catalog::Assignment>,
    },
}

fn main() -> process::ExitCode {
    match Arguments::try_parse() {
        Ok(arguments) => match run(arguments) {
            Ok(()) => ExitCode::Ok,
            Err(error) => {
                drop(writeln!(io::stderr().lock(), "error: {}", Report::new(&error)));
                ExitCode::from(&error)
            }
        },
        Err(error) => {
            let status = if error.use_stderr() { ExitCode::Usage } else { ExitCode::Ok };
            drop(error.print());
            status
        }
    }
    .into()
}

fn run(Arguments { dry_run, command }: Arguments) -> Result<(), Failure> {
    let workspace = MetadataCommand::new().no_deps().exec()?;
    match command {
        Operation::Write { version } => workspace::write(&workspace, version.as_ref(), dry_run),
        Operation::Bump { images, exclude } => inspect(async |credentials, bound| catalog::bump(&workspace, &images, &exclude, credentials, bound, dry_run).await),
        Operation::Pin { catalog, assignments } => inspect(async |credentials, bound| catalog::pin(&workspace, catalog, &assignments, credentials, bound, dry_run).await),
    }
}

fn inspect(operation: impl AsyncFnOnce(Option<&SecretString>, NonZero<usize>) -> Result<(), Failure>) -> Result<(), Failure> {
    let credentials = std::env::var(DOCKER_AUTH_CONFIG).ok().filter(|value| !value.is_empty()).map(SecretString::from);
    let bound = thread::available_parallelism()?;
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(operation(credentials.as_ref(), bound))
}
