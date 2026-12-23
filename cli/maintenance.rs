use core::num::NonZero;
use core::time::Duration;
use std::{env, io};

use jiff::Timestamp;
use tokio::signal::unix::SignalKind;
use zirbana::host::paths::EngineHome;
use zirbana::host::{SYSTEM, Scope};
use zirbana::process::Ready;
use zirbana_deployment::host::Run;
use zirbana_deployment::{session, worker};
use zirbana_leases::endpoint::{detach, stdio_pipes};
use zirbana_leases::server::Readiness;
use zirbana_service_manager::endpoint::Endpoint;
use zirbana_service_manager::probe::wait;

use crate::errors::{CliError, Operation};
use crate::project::{Project, blocked, signals};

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
    Work {
        #[arg(long, env = worker::VARIABLE, hide = true)]
        encoded: String,
    },
    #[command(about = "Waits until a daemon its supervisor started answers its probe, as its unit runs it after each start", long_about = None)]
    #[command(hide = true)]
    Probe {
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
        #[arg(long, hide = true, default_value = "10s", value_parser = delay, help = "Delay before removing objects after the last connection closes")]
        due: Duration,
        #[arg(long, hide = true, default_value = "1m", value_parser = delay, help = "Delay before exiting with no active labels or removals")]
        idle: Duration,
    },
    #[command(about = "Holds the session label of its caller's test runner until its own input closes, printing the answer to its \
        hold", long_about = None)]
    Attach,
}

impl Maintenance {
    pub(crate) fn run(self, project: &Project) -> Result<(), CliError> {
        match self {
            Self::Session(Session::Serve { due, idle }) => {
                let home = project.home().inspect_err(report_start)?;
                detach().inspect_err(report_start)?;
                blocked(async {
                    let stopping = signals(SignalKind::terminate(), SignalKind::hangup()).map_err(|source| Operation::Signal.failure(source)).inspect_err(report_start)?;
                    Ok(session::serve(&home, due, idle, io::stdout(), stopping).await?)
                })
                .inspect_err(|error| {
                    if let CliError::Io { operation: Operation::Runtime, .. } = error {
                        report_start(error);
                    }
                })
            }
            Self::Session(Session::Attach) => blocked(async {
                let engine = env::current_exe().map_err(|source| Operation::Engine.failure(source))?;
                let stream = stdio_pipes().map_err(|source| Operation::SessionStreams.failure(source))?;
                Ok(session::attach(&project.home()?, &engine, stream).await?)
            }),
            Self::Tend { system } => {
                let home = (!system).then(|| project.home()).transpose()?;
                let sweep = home.as_deref().map_or(EngineHome::System, EngineHome::User);
                blocked(async { Ok(zirbana_deployment::housekeeping::sweep(sweep).await?) })
            }
            Self::Work { encoded } => blocked(async {
                let mut run = Run::new("work", Timestamp::now()).with_signals()?;
                run.bound(project.within());
                Ok(worker::run(&mut run, &encoded).await?)
            }),
            Self::Probe { name, ready } => blocked(async { Ok(wait(Endpoint::Here(SYSTEM), Scope::User, &name, &ready).await?) }),
        }
    }
}

fn delay(text: &str) -> Result<Duration, jiff::Error> { text.parse::<jiff::Span>()?.to_duration(jiff::SpanRelativeTo::days_are_24_hours())?.try_into() }

fn report_start(error: &impl core::error::Error) {
    match Readiness::new(io::stdout()).failed(error) {
        Ok(()) => (),
        Err(source) => tracing::warn!(error = %source, "could not report the session startup failure"),
    }
}
