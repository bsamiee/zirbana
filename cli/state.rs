use core::fmt;
use core::num::NonZero;

use itertools::Itertools;
use serde::Serialize;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::inspection;
use zirbana_document::definition::Document;
use zirbana_document::names::Name;
use zirbana_state::error::StateFailure;
use zirbana_state::unit::Revision;

use crate::error::CliError;
use crate::invocation::NamedReport;
use crate::project::Project;
use crate::report::{show, show_partial};

#[derive(Debug, clap::Args)]
pub(crate) struct State {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    #[command(about = "Read stored release identities, claims, assignments and operation receipts")]
    Inspect(NamedReport),
    #[command(about = "List retained deployment revisions with the newest first")]
    History {
        #[command(flatten)]
        selection: NamedReport,
        #[arg(long, help = "Maximum number of revisions to print")]
        limit: Option<NonZero<usize>>,
    },
    #[command(about = "Import a former bucket layout, including committed history")]
    Import(NamedReport),
    #[command(about = "Settle interrupted operations from their recorded and native evidence")]
    Repair {
        #[command(flatten)]
        selection: NamedReport,
        #[arg(long, help = "Limit recovery to this machine and its assigned operations")]
        machine: Option<Name>,
    },
    #[command(about = "Record the native identity of a declared existing machine")]
    Adopt {
        #[command(flatten)]
        selection: NamedReport,
        #[arg(help = "The declared machine to adopt")]
        machine: Name,
    },
}

impl State {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        project.run("state", async |run, _, document, host| match self.action {
            Action::Inspect(NamedReport { environment, json }) => show(&inspection::inspect(run, document, host, &environment).await?, json),
            Action::History { selection: NamedReport { environment, json }, limit } => show(&history(run, document, host, &environment, limit).await?, json),
            Action::Import(NamedReport { environment, json }) => show(&inspection::import(run, document, host, &environment).await?, json),
            Action::Repair { selection: NamedReport { environment, json }, machine } => {
                let report = inspection::repair(run, document, host, &environment, machine.as_ref()).await?;
                show_partial(&report, json, report.partial(), "state recovery operations")
            }
            Action::Adopt { selection: NamedReport { environment, json }, machine } => show(&inspection::adopt(run, document, host, &environment, &machine).await?, json),
        })
    }
}

#[derive(Serialize)]
pub(crate) struct History {
    environment: Name,
    revisions: Vec<Revision>,
}

impl fmt::Display for History {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Revision history for {}", self.environment)?;
        self.revisions.iter().try_for_each(|revision| writeln!(out, "  {revision}"))
    }
}

pub(crate) async fn history(run: &mut Run, document: &Document, host: &Host, environment: &Name, limit: Option<NonZero<usize>>) -> Result<History, DeploymentError> {
    let inspection = inspection::inspect(run, document, host, environment).await?;
    let revisions = match inspection.state {
        inspection::State::Recorded(recorded) => recorded.revisions.into_iter().sorted_unstable_by(|left, right| right.cmp(left)).take(limit.map_or(usize::MAX, NonZero::get)).collect(),
        inspection::State::Absent { .. } => Vec::new(),
        inspection::State::OtherLayout { bucket, object } => return Err(StateFailure::Occupied { bucket, object }.into()),
    };
    Ok(History { environment: inspection.environment, revisions })
}
