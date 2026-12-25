use std::io;
use std::process::ExitCode;

use futures::FutureExt;
use tokio::signal::unix::SignalKind;
use zirbana_deployment::development::sessions;
use zirbana_deployment::host::Run;
use zirbana_deployment::machines::daemons::wait_ready;
use zirbana_deployment::{DeploymentError, Exchange, worker};
use zirbana_jobs::bindings::serve;
use zirbana_leases::LeaseKey;
use zirbana_leases::server::report_ready;
use zirbana_terminal::process::{detach, raise_file_limit, wait_for_signal};
use zirbana_terminal::program::Runtime;
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::{blocked, engine};
use crate::arguments::{Internal, Output, Project};
use crate::errors::CliError;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn execute(project: &Project, command: Internal) -> Result<ExitCode, CliError> {
    blocked(Runtime::Current, async {
        match command {
            Internal::Leases { grace, idle, reaper } => {
                let prepared = || {
                    detach()?;
                    raise_file_limit()?;
                    Ok::<_, CliError>((project.home()?, engine()?, wait_for_signal([SignalKind::terminate(), SignalKind::hangup()])?))
                };
                let (home, engine, stopped) = prepared().inspect_err(unready)?;
                Box::pin(sessions::serve(&home, &engine, grace.unsigned_abs(), idle.unsigned_abs(), reaper, io::stdout(), stopped.map(drop))).await?;
            }
            Internal::Hold => {
                let _interrupts = wait_for_signal([SignalKind::interrupt()])?;
                let holder = LeaseKey::of_caller().map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source })?;
                let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                Box::pin(sessions::attach(&project.home()?, &engine()?, &holder, streams)).await?;
            }
            Internal::Work => {
                let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
                Box::pin(serve(Reader::stdin()?, Writer::stdout()?, stopped.map(drop))).await?;
            }
            Internal::Ready { name, ready } => wait_ready(&name, &ready).await?,
            Internal::Maintain { encoded } => {
                let run = Run::new("maintain", project.started).with_signals()?.within(project.within);
                Box::pin(worker::maintain(&run, &encoded, &mut Output::default())).await?;
            }
        }
        Ok(ExitCode::SUCCESS)
    })
}

fn unready(error: &CliError) { report_ready(io::stdout(), Err(error)).unwrap_or_else(|source| tracing::warn!(error = %source, "could not report the session startup failure")); }
