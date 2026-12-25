use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use futures::FutureExt;
use jiff::Timestamp;
use tokio::signal::unix::SignalKind;
use zirbana_deployment::development::{cleanup, sessions};
use zirbana_deployment::host::Run;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::machines::daemons::wait_ready;
use zirbana_deployment::requests::Reply;
use zirbana_deployment::{DeploymentError, Exchange, worker};
use zirbana_jobs::bindings::serve;
use zirbana_leases::LeaseKey;
use zirbana_leases::server::report_ready;
use zirbana_terminal::process::{detach, raise_file_limit, wait_for_signal};
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::{blocked, engine};
use crate::arguments::{Internal, Project};
use crate::errors::CliError;
use crate::output::Output;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn execute(project: Project, command: Internal) -> Result<ExitCode, CliError> {
    match command {
        Internal::Leases { grace, idle, reaper } => {
            let prepared = || {
                let home = project.home.ok_or(CliError::MissingHome)?;
                detach()?;
                raise_file_limit()?;
                Ok::<_, CliError>((home, engine()?))
            };
            let (home, engine) = prepared().inspect_err(unready)?;
            blocked(async {
                let stopped = wait_for_signal([SignalKind::terminate(), SignalKind::hangup()]).map_err(CliError::from).inspect_err(unready)?;
                let served = Box::pin(sessions::serve(&home, &engine, grace.unsigned_abs(), idle.unsigned_abs(), reaper, io::stdout(), stopped.map(|_| ()))).await;
                Ok(served?)
            })
        }
        Internal::Hold => {
            let (home, engine) = (project.home.ok_or(CliError::MissingHome)?, engine()?);
            blocked(async {
                let holder = LeaseKey::of_caller().map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source })?;
                let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                Ok(sessions::attach(&home, &engine, &holder, streams).await?)
            })
        }
        Internal::Work => blocked(async {
            let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
            Ok(serve(Reader::stdin()?, Writer::stdout()?, stopped.map(drop)).await?)
        }),
        Internal::Ready { name, ready } => blocked(async { Ok(wait_ready(&name, &ready).await?) }),
        Internal::Maintain { encoded } => blocked(async {
            let run = Run::new("maintain", Timestamp::now()).with_signals()?.within(project.within);
            let Some(backups) = worker::maintain(&run, &encoded).await? else { return Ok(()) };
            Output::default().send(&backups)?;
            backups.failure().map_or(Ok(()), |failure| Err(failure.into()))
        }),
    }
    .map(|()| ExitCode::SUCCESS)
}

pub(super) fn prune(project: Project, system: bool) -> Result<ExitCode, CliError> {
    let home = (!system).then(|| project.home.ok_or(CliError::MissingHome)).transpose()?;
    let home = home.as_ref().map_or(EngineHome::System, |home: &PathBuf| EngineHome::User(home));
    blocked(async {
        let run = Run::new("prune", project.started.unwrap_or_else(Timestamp::now)).with_signals()?.within(project.within);
        Ok(run.bounded(async || cleanup::collect(home).await).await?)
    })
    .map(|()| ExitCode::SUCCESS)
}

fn unready(error: &CliError) { report_ready(io::stdout(), Err(error)).unwrap_or_else(|source| tracing::warn!(error = %source, "could not report the session startup failure")); }
