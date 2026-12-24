use std::io;
use std::path::PathBuf;
use std::process::ExitCode;

use futures::FutureExt;
use jiff::Timestamp;
use tokio::signal::unix::SignalKind;
use zirbana_deployment::continuity::schedule;
use zirbana_deployment::development::{cleanup, sessions};
use zirbana_deployment::host::Run;
use zirbana_deployment::host::paths::EngineHome;
use zirbana_deployment::machines::daemons::wait_ready;
use zirbana_deployment::requests::Reply;
use zirbana_deployment::{DeploymentError, Exchange, worker};
use zirbana_leases::Process;
use zirbana_leases::server::Readiness;
use zirbana_terminal::process::{detach, raise_file_limit, wait_for_signal};
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::{blocked, engine};
use crate::arguments::{Internal, Project};
use crate::errors::CliError;
use crate::output::Output;

// --- [MODULES] -------------------------------------------------------------------------

mod jobs;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn execute(project: Project, command: Internal) -> Result<ExitCode, CliError> {
    match command {
        Internal::Leases { grace, idle } => {
            let prepared = || {
                let home = project.home.ok_or(CliError::MissingHome)?;
                detach()?;
                raise_file_limit()?;
                Ok::<_, CliError>((home, engine()?))
            };
            let (home, engine) = prepared().inspect_err(unready)?;
            blocked(async {
                let stopped = wait_for_signal([SignalKind::terminate(), SignalKind::hangup()]).map_err(CliError::from).inspect_err(unready)?;
                let served = sessions::serve(&home, &engine, grace.unsigned_abs(), idle.unsigned_abs(), io::stdout(), stopped.map(|_| ())).await;
                Ok(served?)
            })
        }
        Internal::Hold => {
            let (home, engine) = (project.home.ok_or(CliError::MissingHome)?, engine()?);
            blocked(async {
                let holder = Process::caller().map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source })?;
                let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                Ok(sessions::attach(&home, &engine, holder, streams).await?)
            })
        }
        Internal::Work => blocked(jobs::run()),
        Internal::Ready { name, ready } => blocked(async { Ok(wait_ready(&name, &ready).await?) }),
        Internal::OutboxRelay { encoded } => blocked(async {
            let run = Run::new("outbox-relay", Timestamp::now()).with_signals()?.within(project.within);
            Ok(worker::run(&run, &encoded).await?)
        }),
        Internal::Backup { encoded } => blocked(async {
            let run = Run::new("backup", Timestamp::now()).with_signals()?;
            let backups = schedule::run(&run, &encoded).await?;
            Output::Text.send(&backups)?;
            backups.failure().map_or(Ok(()), |failure| Err(failure.into()))
        }),
    }
    .map(|()| ExitCode::SUCCESS)
}

pub(super) fn prune(project: Project, system: bool) -> Result<ExitCode, CliError> {
    let home = (!system).then(|| project.home.ok_or(CliError::MissingHome)).transpose()?;
    let home = home.as_ref().map_or(EngineHome::System, |home: &PathBuf| EngineHome::User(home));
    blocked(async { Ok(cleanup::collect(home).await?) }).map(|()| ExitCode::SUCCESS)
}

fn unready(error: &CliError) { Readiness::new(io::stdout()).failed(error).unwrap_or_else(|source| tracing::warn!(error = %source, "could not report the session startup failure")); }
