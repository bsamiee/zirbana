use core::iter;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::ExitCode;
use std::{env, io};

use jiff::Timestamp;
use secrecy::SecretString;
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run, STARTED};
use zirbana_deployment::requests::{self, Request};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Command, Project, Report, Requested};
use crate::errors::CliError;

// --- [MODULES] -------------------------------------------------------------------------

mod internal;
pub(crate) mod serve;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    fn host(self) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        Ok(Host {
            root: fs_err::canonicalize(self.directory.unwrap_or_else(|| ".".into())).map_err(CliError::during("resolve the project directory"))?,
            home: self.home.ok_or(CliError::MissingHome)?.components().collect(),
            path: self.path,
            engine: engine()?,
            auth_config: credential(zirbana_registry::AuthConfig::VARIABLE),
            doppler_token: credential(zirbana_deployment::accounts::credentials::DOPPLER_TOKEN),
            started: self.started.unwrap_or_else(Timestamp::now),
        })
    }

    fn run(self, command: &'static str, operation: impl AsyncFnOnce(&Run, &Host) -> Result<ExitCode, DeploymentError>) -> Result<ExitCode, CliError> {
        let within = self.within;
        let host = self.host()?;
        blocked(async {
            let run = Run::new(command, host.started).with_signals()?.within(within);
            Ok(Box::pin(operation(&run, &host)).await?)
        })
    }

    pub(crate) fn answer<R: Request>(self, Report { request, mut output }: Report<R>) -> Result<ExitCode, CliError> {
        self.run(R::NAME, async |run, host| request.answer(run, host, &mut output).await.map(|()| ExitCode::SUCCESS))
    }

    pub(crate) fn attach<C: requests::Command>(self, command: C) -> Result<ExitCode, CliError> { self.run(C::NAME, async |run, host| command.attach(run, host).await.map(Into::into)) }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, CliError> {
    let level = verbosity.tracing_level_filter();
    let own = format!("{}={level}", env!("CARGO_BIN_NAME"));
    log(level.min(LevelFilter::WARN), Some(directives.as_deref().unwrap_or(&own)))?;
    stage_on_disk();
    let started = project.started.unwrap_or_else(Timestamp::now);
    match dispatch(command, Project { started: Some(started), ..project }) {
        Err(CliError::Deployment(DeploymentError::Regroup)) => Err(CliError::during("restart under the Docker group")(regroup(started))),
        finished => finished,
    }
}

fn stage_on_disk() {
    const DISK: &str = "/var/tmp";
    let is_memory = cfg!(target_os = "linux") && env::var_os("TMPDIR").is_none();
    Some(Path::new(DISK)).filter(|disk| is_memory && fs_err::metadata(disk).is_ok_and(|held| held.is_dir())).into_iter().for_each(|disk| drop(tempfile::env::override_temp_dir(disk)));
}

fn dispatch(command: Command, project: Project) -> Result<ExitCode, CliError> {
    match command {
        Command::Request(Requested(request)) => request(project),
        Command::Mcp => serve::mcp(project),
        Command::Prune { system } => internal::prune(project, system),
        Command::Internal(command) => internal::execute(project, command),
    }
}

fn blocked<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { Runtime::Current.block_on(work).map_err(CliError::during("start a runtime"))? }

fn engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn regroup(started: Timestamp) -> io::Error {
    let grouped = env::current_exe().and_then(|engine| {
        let invocation = iter::chain([engine.into_os_string()], env::args_os().skip(1));
        with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)
    });
    grouped.map_or_else(core::convert::identity, |mut command| command.env(STARTED, started.to_string()).exec())
}
