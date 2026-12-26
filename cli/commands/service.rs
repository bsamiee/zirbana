use core::num::NonZero;
use std::{io, process::ExitCode};

use clap::{ArgAction, Subcommand};
use futures::FutureExt;
use jiff::SignedDuration;
use tokio::signal::unix::SignalKind;
use zirbana::{app::process::Ready, decoding::read};
use zirbana_deployment::{DeploymentError, Exchange, development::sessions, host::Run, machines::daemons::wait_ready, worker};
use zirbana_jobs::bindings::serve;
use zirbana_leases::{LeaseKey, server::report_ready};
use zirbana_terminal::process::{detach, raise_file_limit, wait_for_signal};
use zirbana_terminal::program::Runtime;
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::{blocked, current_engine};
use crate::arguments::{OutputFormat, ProjectOptions};
use crate::errors::CliError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub(crate) enum ServiceCommand {
    #[command(about = "Count the connections holding each session key and remove a key's objects once its last closes")]
    Leases {
        #[arg(long, default_value = "10s", help = "Delay before removing objects after the last connection closes")]
        grace: SignedDuration,
        #[arg(long, default_value = "1m", help = "Delay before exiting with no active keys or removals")]
        idle: SignedDuration,
        #[arg(long, env = "ZIRBANA_REAPER", default_value_t = true, action = ArgAction::Set, help = "Run a container holding the Docker socket that removes session objects once this process is gone")]
        reaper: bool,
    },
    #[command(about = "Hold a session for the caller's test runner until standard input closes and answer its fixture requests")]
    Hold,
    #[command(about = "Deliver leased work and accept handler outcomes over standard streams")]
    Work,
    #[command(about = "Wait until a started service answers its readiness check")]
    Ready {
        #[arg(help = "The service's name in its manager")]
        name: String,
        #[arg(value_parser = parse_readiness, help = "The daemon's `keep.ready` as JSON")]
        ready: Ready<NonZero<u16>>,
    },
    #[command(about = "Relay committed outbox rows or archive the PostgreSQL databases of this machine")]
    Maintain {
        #[arg(long, env = worker::VARIABLE, hide_env_values = true)]
        encoded: String,
    },
}

impl ServiceCommand {
    pub(super) fn execute(self, project: &ProjectOptions) -> Result<ExitCode, CliError> {
        blocked(Runtime::Current, async {
            match self {
                Self::Leases { grace, idle, reaper } => {
                    let prepare = || {
                        detach()?;
                        raise_file_limit()?;
                        Ok::<_, CliError>((project.home()?, current_engine()?, wait_for_signal([SignalKind::terminate(), SignalKind::hangup()])?))
                    };
                    let (home, engine, stopped) = prepare().inspect_err(report_startup_failure)?;
                    Box::pin(sessions::serve(&home, &engine, grace.unsigned_abs(), idle.unsigned_abs(), reaper, io::stdout(), stopped.map(drop))).await?;
                }
                Self::Hold => {
                    let _interrupts = wait_for_signal([SignalKind::interrupt()])?;
                    let holder = LeaseKey::of_caller().map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source })?;
                    let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                    Box::pin(sessions::attach(&project.home()?, &current_engine()?, &holder, streams)).await?;
                }
                Self::Work => {
                    let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
                    Box::pin(serve(Reader::stdin()?, Writer::stdout()?, stopped.map(drop))).await?;
                }
                Self::Ready { name, ready } => wait_ready(&name, &ready).await?,
                Self::Maintain { encoded } => {
                    let run = Run::new("maintain", project.started).with_signals()?.within(project.within);
                    Box::pin(worker::maintain(&run, &encoded, &mut OutputFormat::default())).await?;
                }
            }
            Ok(ExitCode::SUCCESS)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn parse_readiness(text: &str) -> Result<Ready<NonZero<u16>>, Box<dyn core::error::Error + Send + Sync>> {
    read::<Ready>(text.as_bytes())?.at(None).ok_or_else(|| "its request names no port to ask".into())
}

fn report_startup_failure(error: &CliError) { report_ready(io::stdout(), Err(error)).unwrap_or_else(|source| tracing::warn!(error = %source, "could not report the session startup failure")); }
