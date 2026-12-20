use std::path::PathBuf;

use clap::{Args, Subcommand};
use itertools::Itertools;
use crate::report::{show, write};
use uuid::Uuid;
use zirbana_deployment::continuity::{self, BackupError, Database};
use zirbana_deployment::error::DeploymentError;
use zirbana_document::names::Name;

use crate::invocation::NamedReport;
use crate::project::Project;
use crate::error::CliError;

#[derive(Debug, Args)]
pub(crate) struct Command {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    #[command(about = "Capture PostgreSQL databases and publish them to the declared backup bucket")]
    Create {
        #[command(flatten)]
        selection: NamedReport,
        #[arg(long, requires = "database")]
        instance: Option<Name>,
        #[arg(long, requires = "instance")]
        database: Option<String>,
        #[arg(long, hide = true)]
        scheduled_basis: Option<String>,
    },
    #[command(about = "List archives for the environment, including databases removed from the declaration")]
    List(NamedReport),
    #[command(about = "Restore an archive into a temporary PostgreSQL instance and compare its inventory")]
    Restore {
        #[command(flatten)]
        selection: NamedReport,
        instance: Name,
        database: String,
        archive: Uuid,
        #[arg(long, help = "Use a named machine's Docker engine instead of the local engine")]
        machine: Option<Name>,
    },
    #[command(hide = true)]
    Scheduled { profile: PathBuf },
}

impl Command {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        match self.action {
            Action::Create { selection: NamedReport { environment, json }, instance, database, scheduled_basis } => project.run("backup create", async |run, _, document, controller| {
                scheduled_basis.as_deref().map(|expected| continuity::scheduled_basis(document, &environment, expected)).transpose()?;
                let selected = instance.zip(database).map(|(instance, name)| Database { instance, name });
                match continuity::backup(run, document, &environment, controller, selected.as_ref()).await {
                    Ok(report) => show(&report, json),
                    Err(DeploymentError::Backup(BackupError::Independent(report))) => {
                        show(&report, json)?;
                        Err(DeploymentError::Backup(BackupError::Independent(report)).into())
                    }
                    Err(error) => Err(error.into()),
                }
            }),
            Action::List(NamedReport { environment, json }) => project.run("backup list", async |run, _, document, controller| {
                let found = continuity::backups(run, document, &environment, controller).await?;
                write(&found, json, found.iter().format_with("", |archive, line| line(&format_args!("{archive}\n"))))
            }),
            Action::Restore { selection: NamedReport { environment, json }, instance, database, archive, machine } => project.run("backup restore", async |run, _, document, controller| {
                let database = Database { instance, name: database };
                let restored = continuity::restore(run, document, &environment, controller, &database, archive, machine.as_ref()).await?;
                show(&restored, json)
            }),
            Action::Scheduled { profile } => continuity::invoke_scheduled(&profile).map_err(CliError::from),
        }
    }
}
