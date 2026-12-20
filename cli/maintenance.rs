use core::num::NonZero;
use core::time::Duration;
use zirbana_document::host::{SYSTEM, Scope};
use zirbana_plan::folder::EngineHome;
use zirbana_document::process::Ready;
use zirbana_supervisor::endpoint::Endpoint;
use zirbana_supervisor::probe::wait;
use crate::error::CliError;

use crate::project::{Project, blocked};
use crate::invocation::waited;

#[derive(Debug, clap::Subcommand)]
pub(crate) enum Maintenance {
    #[command(about = "Manage local fixture sessions", long_about = None)]
    #[command(subcommand)]
    Session(Session),
    #[command(about = "Renew active lifetimes and reclaim expired resources and abandoned sessions", long_about = None)]
    Tend {
        #[arg(long)]
        system: bool,
    },
    #[command(hide = true)]
    Work,
    #[command(about = "Waits until a daemon its supervisor started answers its probe, as its unit runs it after each start", long_about = None)]
    #[command(hide = true)]
    Probe {
        #[arg(long)]
        system: bool,
        #[arg(help = "The daemon's name as its supervisor knows it", long_help = None)]
        name: String,
        #[arg(help = "The daemon's `keep.ready`, in the document's JSON form", long_help = None)]
        ready: Ready<NonZero<u16>>,
    },
}

#[derive(Debug, clap::Subcommand)]
#[command(about = "`zirbana session`, each in the engine's folder of user scope", long_about = None)]
pub(crate) enum Session {
    #[command(about = "Counts the connections holding each session label and removes a label's objects once its last closes, as `attach` starts \
        it", long_about = None)]
    #[command(hide = true)]
    Serve {
        #[arg(long, hide = true, default_value = "10s", value_parser = waited, help = "Delay before removing objects after the last connection closes")]
        due: Duration,
        #[arg(long, hide = true, default_value = "1m", value_parser = waited, help = "Delay before exiting with no active labels or removals")]
        idle: Duration,
    },
    #[command(about = "Holds the session label of its caller's test runner until its own input closes, printing the answer to its \
        hold", long_about = None)]
    Attach,
}

impl Maintenance {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        match self {
            Self::Session(Session::Serve { due, idle }) => Ok(zirbana_deployment::session::serve(&project.home()?, due, idle)?),
            Self::Session(Session::Attach) => Ok(zirbana_deployment::session::attach(&project.home()?)?),
            Self::Tend { system } => {
                let home = (!system).then(|| project.home()).transpose()?;
                let sweep = home.as_deref().map_or(EngineHome::System, EngineHome::User);
                blocked(async { Ok(zirbana_deployment::housekeeping::sweep(sweep).await?) })
            }
            Self::Work => blocked(async { Ok(zirbana_deployment::worker::run().await?) }),
            Self::Probe { system, name, ready } => blocked(async {
                let scope = match system { true => Scope::System, false => Scope::User };
                Ok(wait(Endpoint::Here(SYSTEM), scope, &name, &ready).await?)
            }),
        }
    }
}
