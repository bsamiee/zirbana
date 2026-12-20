use zirbana_deployment::inspection;
use zirbana_document::names::Name;

use crate::invocation::NamedReport;
use crate::project::Project;
use crate::error::CliError;
use crate::report::show;

#[derive(Debug, clap::Args)]
pub(crate) struct State {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, clap::Subcommand)]
enum Action {
    #[command(about = "Read stored release identities, claims, assignments and operation receipts")]
    Inspect(NamedReport),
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
        project.run("state", async |run, _, document, host| {
            match self.action {
                Action::Inspect(NamedReport { environment, json }) => show(&inspection::inspect(run, document, host, &environment).await?, json),
                Action::Import(NamedReport { environment, json }) => show(&inspection::import(run, document, host, &environment).await?, json),
                Action::Repair { selection: NamedReport { environment, json }, machine } => {
                    let report = inspection::repair(run, document, host, &environment, machine.as_ref()).await?;
                    show(&report, json)?;
                    (!report.partial()).then_some(()).ok_or(CliError::Partial("state recovery operations"))
                }
                Action::Adopt { selection: NamedReport { environment, json }, machine } => show(&inspection::adopt(run, document, host, &environment, &machine).await?, json),
            }
        })
    }
}
