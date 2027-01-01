use core::fmt::Display;
use core::time::Duration;
use std::{io, path::PathBuf, process::ExitCode};

use clap::{ArgAction, Subcommand};
use futures::FutureExt;
use jiff::SignedDuration;
use rustix::process::setsid;
use tokio::signal::unix::SignalKind;
use uuid::Uuid;
use zirbana::app::process::{Probed, Ready};
use zirbana_deployment::controller::{self, worker};
use zirbana_deployment::definition::Definition;
use zirbana_deployment::definition::target::Target;
use zirbana_deployment::development::fixtures::holder;
use zirbana_deployment::development::sessions::SessionProcess;
use zirbana_deployment::host::Run;
use zirbana_deployment::machines::daemons::wait_ready;
use zirbana_deployment::observation::monitoring;
use zirbana_deployment::requests::Operation;
use zirbana_deployment::requests::releases::Apply;
use zirbana_deployment::state::checkouts::CheckoutDocker;
use zirbana_deployment::{Classified, Context, DeploymentError, FailureClass, during};
use zirbana_jobs::bindings::{ServeError, Source, serve};
use zirbana_leases::{Refusal, server::report_failure};
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::program::Runtime;
use zirbana_terminal::signals::Signals;
use zirbana_terminal::standard_streams::{Reader, Writer};

use crate::arguments::{ProjectOptions, RegisteredCommand};
use crate::commands::{blocked, current_engine};
use crate::output::print_result;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub(crate) enum ServiceCommand {
    #[command(about = "Lease sessions and fixtures to connections and remove what the last one leaves")]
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
    #[command(about = "Lease fixtures over standard streams until standard input closes")]
    Hold,
    #[command(about = "Deliver leased work and accept handler outcomes over standard streams")]
    Work,
    #[command(about = "Wait until a started service answers its readiness check")]
    Ready {
        #[arg(help = "The service's name in its manager")]
        name: String,
        #[arg(help = "The daemon's `keep.ready` as JSON")]
        ready: Probed<Ready>,
    },
    #[command(about = "Do the work of one service the engine installed")]
    Maintain {
        #[arg(help = "The kind of work, such as `backup` or `monitor`")]
        duty: String,
        #[arg(help = "The file with its settings")]
        settings: PathBuf,
    },
    #[command(about = "Operate an environment from its installed controller configuration")]
    Controller {
        configuration: PathBuf,
        #[arg(long, help = "Read what its duties need, write a record beside that of the running controller, remove it and end")]
        prove: bool,
    },
    #[command(about = "Read or change the monitoring records on this machine")]
    AlertRequest {
        #[arg(help = "The settings file of the monitor on this machine")]
        settings: PathBuf,
    },
    #[command(about = "Drive a retained operation independently of its client")]
    Run { environment: Target, id: Uuid },
    #[command(about = "Read the arguments of one registered operation and write its result as JSON")]
    Operation { name: String },
}

impl ServiceCommand {
    pub(crate) fn execute(self, project: &ProjectOptions) -> Result<ExitCode, DeploymentError> {
        let runtime = match &self {
            Self::Controller { .. } | Self::Run { .. } => {
                raise_file_limit()?;
                Runtime::Pool { shutdown: <Stop>::GRACE }
            }
            Self::Leases { .. } => Runtime::Pool { shutdown: <Stop>::GRACE },
            Self::AlertRequest { .. } | Self::Hold | Self::Maintain { .. } | Self::Operation { .. } | Self::Ready { .. } | Self::Work => Runtime::Current,
        };
        blocked(runtime, async {
            match self {
                Self::Leases { docker_socket, daemon, grace, idle, reaper } => {
                    let prepare = || {
                        setsid().map_err(io::Error::from).map_err(during("detach the process from its terminal"))?;
                        raise_file_limit()?;
                        Ok::<_, DeploymentError>((project.home()?, current_engine()?, Signals::listen([SignalKind::terminate(), SignalKind::hangup()])?))
                    };
                    let (home, engine, stopped) = prepare().inspect_err(report_startup_failure)?;
                    let process = SessionProcess::new(&home, &engine, CheckoutDocker { daemon, socket: docker_socket })
                        .map_err(during("find the session process of this home"))
                        .inspect_err(report_startup_failure)?;
                    let reaper = reaper.then_some(Duration::from_secs(10));
                    Box::pin(process.serve(grace.unsigned_abs(), idle.unsigned_abs(), reaper, io::stdout(), stopped.map(drop))).await?;
                }
                Self::Hold => {
                    let _interrupts = Signals::listen([SignalKind::interrupt()])?;
                    let streams = tokio::io::join(Reader::stdin()?, Writer::stdout()?);
                    Box::pin(holder::serve(&Run::new("hold", project.started), &project.host().await?, streams)).await?;
                }
                Self::Work => {
                    let stopped = Signals::listen([SignalKind::interrupt(), SignalKind::terminate()])?;
                    let served = Box::pin(serve(Reader::stdin()?, Writer::stdout()?, stopped.map(drop), Source::open)).await;
                    served.map_err(|error| {
                        let class = match &error {
                            ServeError::Connection { source } => source.class(),
                            ServeError::Protocol { .. } => FailureClass::Refused,
                            ServeError::Worker(failure) => failure.class(),
                        };
                        DeploymentError::reported(class, error)
                    })?;
                }
                Self::Ready { name, ready } => wait_ready(&name, &ready).await?,
                Self::Maintain { duty, settings } => {
                    let mut print = |result: &dyn Display| print_result(format_args!("{result}"));
                    Box::pin(worker::maintain(&project.run("maintain")?, &duty, &settings, &mut print)).await?;
                }
                Self::Controller { configuration, prove: true } => Box::pin(controller::prove(&project.run("controller")?, &project.host().await?, &configuration)).await?,
                Self::Controller { configuration, prove: false } => {
                    let ended = Box::pin(controller::serve(&project.run("controller")?, &project.host().await?, &configuration)).await?;
                    return Ok(match ended {
                        controller::Exit::Stop => ExitCode::SUCCESS,
                        controller::Exit::Restart => sysexits::ExitCode::TempFail.into(),
                    });
                }
                Self::AlertRequest { settings } => monitoring::request(&settings, Reader::stdin()?, Writer::stdout()?).await?,
                Self::Run { environment, id } => {
                    let (run, host) = (project.run(Apply::NAME)?, project.host().await?);
                    let definition = Definition::load(&run, &host).await?;
                    let context = Context::new(&run, &host, definition.document()).at(&environment)?;
                    Box::pin(context.work(id)).await?;
                }
                Self::Operation { name } => {
                    let result = RegisteredCommand::invoke(project, &name).await;
                    print_result(format_args!("{}\n", serde_json::to_string(&result)?))?;
                }
            }
            Ok(ExitCode::SUCCESS)
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn raise_file_limit() -> Result<(), DeploymentError> { rlimit::increase_nofile_limit(u64::MAX).map(drop).map_err(during("raise the open-file limit")) }

fn report_startup_failure(error: &DeploymentError) {
    report_failure(io::stdout(), Refusal::internal(error)).unwrap_or_else(|source| tracing::warn!(error = %source, "could not report the session startup failure"));
}
