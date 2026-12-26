use core::num::NonZero;
use std::os::fd::AsFd;
use std::{io, path::PathBuf, process::ExitCode};

use clap::{ArgAction, Subcommand};
use futures::FutureExt;
use jiff::SignedDuration;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::signal::unix::SignalKind;
use uuid::Uuid;
use zirbana::{app::process::Ready, decoding::read};
use zirbana_deployment::{DeploymentError, Exchange, controller, development::sessions, machines::daemons::wait_ready, monitoring, plan::Target, runs, worker};
use zirbana_jobs::bindings::serve;
use zirbana_leases::{LeaseKey, server::report_ready};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::process::{detach, raise_file_limit, wait_for_signal};
use zirbana_terminal::program::Runtime;
use zirbana_terminal::standard_streams::{Reader, Writer};

use super::{blocked, current_engine};
use crate::arguments::{OutputFormat, ProjectOptions, RegisteredCommand, print_result};
use crate::errors::CliError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub(crate) enum ServiceCommand {
    #[command(about = "Count the connections holding each session key and remove a key's objects once its last closes")]
    Leases {
        #[arg(long, help = "Use this Docker Engine socket")]
        docker_socket: PathBuf,
        #[arg(long, help = "Use the Docker daemon with this native ID")]
        daemon: String,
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
    #[command(about = "Operate an environment from its installed controller configuration")]
    Controller { configuration: PathBuf },
    #[command(about = "Read or change the monitoring records on this machine")]
    AlertRequest { path: PathBuf },
    #[command(about = "Drive a retained operation independently of its client")]
    Run { environment: Target, id: Uuid },
    #[command(about = "Read the arguments of one registered operation and write its result as JSON")]
    Operation { name: String },
}

impl ServiceCommand {
    pub(super) fn execute(self, project: &ProjectOptions) -> Result<ExitCode, CliError> {
        let runtime = match &self {
            Self::Controller { .. } | Self::Run { .. } => {
                raise_file_limit()?;
                Runtime::Pool { shutdown: <Stop>::GRACE }
            }
            _ => Runtime::Current,
        };
        blocked(runtime, async {
            match self {
                Self::Leases { docker_socket, daemon, grace, idle, reaper } => {
                    let prepare = || {
                        detach()?;
                        raise_file_limit()?;
                        Ok::<_, CliError>((project.home()?, current_engine()?, wait_for_signal([SignalKind::terminate(), SignalKind::hangup()])?))
                    };
                    let (home, engine, stopped) = prepare().inspect_err(report_startup_failure)?;
                    Box::pin(sessions::serve(&home, &engine, (docker_socket, daemon), (grace.unsigned_abs(), idle.unsigned_abs()), reaper, io::stdout(), stopped.map(drop))).await?;
                }
                Self::Hold => {
                    let _interrupts = wait_for_signal([SignalKind::interrupt()])?;
                    let holder = LeaseKey::of_caller().map_err(|source| DeploymentError::Session { exchange: Exchange::Start, source })?;
                    let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                    Box::pin(sessions::attach(&project.host()?, &holder, streams)).await?;
                }
                Self::Work => {
                    let stopped = wait_for_signal([SignalKind::interrupt(), SignalKind::terminate()])?;
                    Box::pin(serve(Reader::stdin()?, Writer::stdout()?, stopped.map(drop))).await?;
                }
                Self::Ready { name, ready } => wait_ready(&name, &ready).await?,
                Self::Maintain { encoded } => {
                    Box::pin(worker::maintain(&project.run("maintain")?, &encoded, &mut OutputFormat::default())).await?;
                }
                Self::Controller { configuration } => {
                    let ended = Box::pin(controller::serve(&project.run("controller")?, &project.host()?, &configuration)).await?;
                    return Ok(match ended {
                        controller::Exit::Stop => ExitCode::SUCCESS,
                        controller::Exit::Restart => sysexits::ExitCode::TempFail.into(),
                    });
                }
                Self::AlertRequest { path } => monitoring::request(&path, Reader::stdin()?, Writer::stdout()?).await?,
                Self::Run { environment, id } => {
                    let document = {
                        let mut input = tokio::fs::File::from(io::stdin().as_fd().try_clone_to_owned().map_err(CliError::during("open the retained operation input"))?);
                        let mut bytes = Vec::new();
                        input.read_to_end(&mut bytes).await.map_err(CliError::during("read retained operation input"))?;
                        input.rewind().await.map_err(CliError::during("rewind retained operation input"))?;
                        read(&bytes).map_err(DeploymentError::from)?
                    };
                    Box::pin(runs::work(&project.run("apply")?, &document, &environment, id, &project.host()?)).await?;
                }
                Self::Operation { name } => {
                    let mut data = Vec::new();
                    let mut input = Reader::stdin()?;
                    project.run("operation")?.bounded(async || input.read_to_end(&mut data).await.map_err(CliError::during("read the operation arguments"))).await?;
                    let result = RegisteredCommand::invoke(project, &name, &data).await;
                    print_result(format_args!("{}\n", serde_json::to_string(&result).map_err(DeploymentError::from)?))?;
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
