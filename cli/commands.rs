use core::{convert::identity, iter};
use std::path::{Path, PathBuf};
use std::{env, io, process::ExitCode};
use std::{ffi::OsString, os::unix::process::CommandExt};

use jiff::Timestamp;
use rustix::fs::Access;
use secrecy::SecretString;
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::requests::{self, Request};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Command, ProjectOptions, RequestArguments};
use crate::errors::{CliError, CommandFailure};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod servers;
pub(crate) mod service;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectOptions {
    fn host(&self) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        let (home, engine) = (self.home()?, current_engine()?);
        Ok(Host {
            root: fs_err::canonicalize(self.directory.as_deref().unwrap_or(Path::new("."))).map_err(CliError::during("resolve the project directory"))?,
            home,
            path: program_search_path(&engine),
            engine,
            auth_config: credential(zirbana_registry::AuthConfig::VARIABLE),
            doppler_token: credential(zirbana_deployment::accounts::credentials::DOPPLER_TOKEN),
            started: self.started,
        })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    fn home(&self) -> Result<PathBuf, CliError> { Ok(self.home.clone().or_else(env::home_dir).ok_or(CliError::MissingHome)?.components().collect()) }

    fn run(&self, command: &'static str, operation: impl AsyncFnOnce(&Run, &Host) -> Result<ExitCode, DeploymentError>) -> Result<ExitCode, CliError> {
        let host = self.host()?;
        blocked(Runtime::Current, async {
            let run = Run::new(command, host.started).with_signals()?.within(self.within);
            Ok(Box::pin(operation(&run, &host)).await?)
        })
    }

    pub(crate) fn answer<R: Request>(&self, RequestArguments { request, mut output }: RequestArguments<R>) -> Result<ExitCode, CliError> {
        self.run(R::NAME, async |run, host| request.answer(run, host, &mut output).await.map(|()| ExitCode::SUCCESS))
    }

    pub(crate) fn attach<C: requests::Command>(&self, command: C) -> Result<ExitCode, CliError> {
        self.run(C::NAME, async |run, host| command.execute(run, host, None).await?.map(Into::into).map_err(|cancel| run.ended(cancel)))
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, CommandFailure> {
    let level = verbosity.tracing_level_filter();
    let own = format!("{}={level}", env!("CARGO_BIN_NAME"));
    log(level.min(LevelFilter::WARN), Some(directives.as_deref().unwrap_or(&own)))
        .map_err(CliError::from)
        .and_then(|()| {
            prefer_disk_for_tempfiles();
            match command {
                Command::Registered(command) => command.execute(&project),
                Command::Mcp => servers::mcp(&project),
                Command::Service(command) => command.execute(&project),
            }
        })
        .map_err(|error| match error {
            CliError::Deployment(failure) if failure.needs_group() => CliError::during("restart under the Docker group")(restart_with_docker_group(project.started)),
            error => error,
        })
        .map_err(|error| CommandFailure { error: Box::new(error), directory: project.directory })
}

fn prefer_disk_for_tempfiles() {
    const DISK: &str = "/var/tmp";
    let is_memory = cfg!(target_os = "linux") && env::var_os("TMPDIR").is_none();
    (is_memory && rustix::fs::access(DISK, Access::WRITE_OK | Access::EXEC_OK).is_ok()).then(|| drop(tempfile::env::override_temp_dir(DISK.as_ref())));
}

fn blocked<T>(runtime: Runtime, work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { runtime.block_on(work).map_err(CliError::during("start a runtime"))? }

fn program_search_path(engine: &Engine) -> OsString {
    let path = env::var_os("PATH").unwrap_or_default();
    let installed = fs_err::canonicalize(&engine.path).ok().and_then(|engine| engine.parent().map(PathBuf::from));
    let is_active = env::var_os("VIRTUAL_ENV").is_some_and(|environment| !environment.is_empty());
    let virtualenv_bin = installed.filter(|folder| !is_active && fs_err::exists(folder.with_file_name("pyvenv.cfg")).unwrap_or_default());
    env::join_paths(iter::chain(virtualenv_bin, env::split_paths(&path))).unwrap_or(path)
}

fn current_engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn restart_with_docker_group(started: Timestamp) -> io::Error {
    let grouped = env::current_exe().and_then(|engine| {
        let invocation = iter::chain([OsString::from(engine), format!("--started={started}").into()], env::args_os().skip(1));
        with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)
    });
    grouped.map_or_else(identity, |mut command| command.exec())
}
