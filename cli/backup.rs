use core::fmt;
use std::path::PathBuf;
use std::process;

use clap::{Args, Subcommand};
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;
use zirbana_deployment::continuity::{self, Archive, BackupError, Database};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_document::definition::Document;
use zirbana_document::names::Name;

use crate::error::{CliError, Operation};
use crate::invocation::{EnvironmentReport, EnvironmentSelection, NamedReport, Outcome};
use crate::project::Project;
use crate::report::show;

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
        #[command(flatten)]
        database: DatabaseSelection,
        #[arg(long, hide = true)]
        scheduled_basis: Option<String>,
    },
    #[command(about = "List archives for the environment, including databases removed from the declaration")]
    List {
        #[command(flatten)]
        selection: NamedReport,
        #[command(flatten)]
        database: DatabaseSelection,
    },
    #[command(about = "Restore an archive into a temporary PostgreSQL instance and compare its inventory")]
    Verify {
        #[command(flatten)]
        selection: NamedReport,
        instance: Name,
        database: String,
        #[arg(required_unless_present = "latest", conflicts_with = "latest")]
        archive: Option<ArchiveId>,
        #[arg(long, help = "Use the newest retained archive for this database")]
        latest: bool,
        #[arg(long, help = "Use a named machine's Docker engine instead of the local engine")]
        machine: Option<Name>,
    },
    #[command(about = "Capture and verify a live PostgreSQL request in isolation")]
    Snapshot {
        #[arg(help = "Database request in app.request form")]
        request: String,
        #[command(flatten)]
        report: EnvironmentReport,
    },
    #[command(hide = true)]
    Scheduled { profile: PathBuf },
}

#[derive(Debug, Args)]
struct DatabaseSelection {
    #[arg(long, requires = "database")]
    instance: Option<Name>,
    #[arg(long, requires = "instance")]
    database: Option<String>,
}

impl DatabaseSelection {
    fn database(self) -> Option<Database> { self.instance.zip(self.database).map(|(instance, name)| Database { instance, name }) }
}

#[derive(Debug, Clone, Copy, JsonSchema)]
#[schemars(with = "String", description = "An archive UUID or latest")]
pub(crate) enum ArchiveId {
    Exact(Uuid),
    Latest,
}

impl core::str::FromStr for ArchiveId {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        match text {
            "latest" => Ok(Self::Latest),
            _ => text.parse().map(Self::Exact),
        }
    }
}

impl<'de> Deserialize<'de> for ArchiveId {
    fn deserialize<D: Deserializer<'de>>(reader: D) -> Result<Self, D::Error> { String::deserialize(reader)?.parse().map_err(serde::de::Error::custom) }
}

impl Command {
    pub(crate) fn run(self, project: &Project) -> Result<Outcome, CliError> {
        let result = match self.action {
            Action::Create { selection: NamedReport { environment, json }, database, scheduled_basis } => project.run("backup create", async |run, _, document, controller| {
                scheduled_basis.as_deref().map(|expected| continuity::scheduled_basis(document, &environment, expected)).transpose()?;
                let selected = database.database();
                match continuity::backup(run, document, &environment, controller, selected.as_ref()).await {
                    Ok(report) => show(&report, json),
                    Err(DeploymentError::Backup(BackupError::Independent(report))) => {
                        let printed = show(&report, json);
                        CliError::multiple(printed.err().into_iter().chain([CliError::Partial("database backups")]))
                    }
                    Err(error) => Err(error.into()),
                }
            }),
            Action::List { selection: NamedReport { environment, json }, database } =>
                project.run("backup list", async |run, _, document, controller| show(&archives(run, document, &environment, controller, database.database().as_ref()).await?, json)),
            Action::Verify { selection: NamedReport { environment, json }, instance, database, archive, latest: _, machine } => project.run("backup verify", async |run, _, document, controller| {
                let database = Database { instance, name: database };
                let restored = verify(run, document, &environment, controller, &database, archive.unwrap_or(ArchiveId::Latest), machine.as_ref()).await?;
                show(&restored, json)
            }),
            Action::Snapshot { request, report: EnvironmentReport { environment: EnvironmentSelection { environment }, json } } =>
                project.run("backup snapshot", async |run, _, document, host| show(&continuity::recover(run, document, &environment, host, &request).await?, json)),
            Action::Scheduled { profile } => {
                let path = if profile.is_absolute() { profile } else { project.directory()?.join(profile) };
                return Ok(Outcome::Replace { operation: Operation::ScheduledBackup, command: Box::new(continuity::scheduled_invocation(&path)?) });
            }
        };
        result.map(|()| Outcome::Exit(process::ExitCode::SUCCESS))
    }
}

#[derive(Serialize)]
pub(crate) struct ArchiveList {
    archives: Vec<Archive>,
}

impl fmt::Display for ArchiveList {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.archives.iter().try_for_each(|archive| writeln!(out, "{archive}")) }
}

pub(crate) async fn archives(run: &mut Run, document: &Document, environment: &Name, host: &Host, database: Option<&Database>) -> Result<ArchiveList, DeploymentError> {
    let archives = continuity::backups(run, document, environment, host, database).await?;
    Ok(ArchiveList { archives })
}

pub(crate) async fn verify(
    run: &mut Run,
    document: &Document,
    environment: &Name,
    host: &Host,
    database: &Database,
    archive: ArchiveId,
    machine: Option<&Name>,
) -> Result<continuity::Recovery, CliError> {
    let id = match archive {
        ArchiveId::Exact(id) => id,
        ArchiveId::Latest =>
            continuity::backups(run, document, environment, host, Some(database)).await?.first().map(|archive| archive.id).ok_or_else(|| CliError::ArchiveMissing(database.clone()))?,
    };
    Ok(continuity::restore(run, document, environment, host, database, id, machine).await?)
}
