use core::convert::identity;
use core::iter;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, io};

use jiff::Timestamp;
use rustix::fs::Access;
use secrecy::SecretString;
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::requests::{self, Request};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Command, Project, Report, Requested};
use crate::errors::{CliError, Failed};

// --- [MODULES] -------------------------------------------------------------------------

mod internal;
pub(crate) mod serve;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    fn host(self) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        let (home, engine) = (self.home()?, engine()?);
        Ok(Host {
            root: fs_err::canonicalize(self.directory.unwrap_or_else(|| ".".into())).map_err(CliError::during("resolve the project directory"))?,
            home,
            path: programs(&engine),
            engine,
            auth_config: credential(zirbana_registry::AuthConfig::VARIABLE),
            doppler_token: credential(zirbana_deployment::accounts::credentials::DOPPLER_TOKEN),
            started: self.started,
        })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    fn home(&self) -> Result<PathBuf, CliError> { Ok(self.home.clone().or_else(env::home_dir).ok_or(CliError::MissingHome)?.components().collect()) }

    fn run(self, command: &'static str, operation: impl AsyncFnOnce(&Run, &Host) -> Result<ExitCode, DeploymentError>) -> Result<ExitCode, CliError> {
        let within = self.within;
        let host = self.host()?;
        blocked(Runtime::Current, async {
            let run = Run::new(command, host.started).with_signals()?.within(within);
            Ok(Box::pin(operation(&run, &host)).await?)
        })
    }

    pub(crate) fn answer<R: Request>(self, Report { request, mut output }: Report<R>) -> Result<ExitCode, CliError> {
        self.run(R::NAME, async |run, host| request.answer(run, host, &mut output).await.map(|()| ExitCode::SUCCESS))
    }

    pub(crate) fn attach<C: requests::Command>(self, command: C) -> Result<ExitCode, CliError> {
        self.run(C::NAME, async |run, host| command.execute(run, host, None).await?.map(Into::into).map_err(|cancel| run.ended(cancel)))
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, Failed> {
    let level = verbosity.tracing_level_filter();
    let own = format!("{}={level}", env!("CARGO_BIN_NAME"));
    let (directory, started) = (project.directory.clone(), project.started);
    log(level.min(LevelFilter::WARN), Some(directives.as_deref().unwrap_or(&own)))
        .map_err(CliError::from)
        .and_then(|()| {
            stage_on_disk();
            match command {
                Command::Request(Requested(request)) => request(project),
                Command::Mcp => serve::mcp(project),
                Command::Internal(command) => internal::execute(&project, command),
            }
        })
        .map_err(|error| match error {
            CliError::Deployment(failure) if failure.needs_group() => CliError::during("restart under the Docker group")(regroup(started)),
            error => error,
        })
        .map_err(|error| Failed { error: Box::new(error), directory })
}

fn stage_on_disk() {
    const DISK: &str = "/var/tmp";
    let is_memory = cfg!(target_os = "linux") && env::var_os("TMPDIR").is_none();
    (is_memory && rustix::fs::access(DISK, Access::WRITE_OK | Access::EXEC_OK).is_ok()).then(|| drop(tempfile::env::override_temp_dir(DISK.as_ref())));
}

fn blocked<T>(runtime: Runtime, work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { runtime.block_on(work).map_err(CliError::during("start a runtime"))? }

fn programs(engine: &Engine) -> OsString {
    let stated = env::var_os("PATH").unwrap_or_default();
    let installed = fs_err::canonicalize(&engine.path).ok().and_then(|engine| engine.parent().map(PathBuf::from));
    let is_active = env::var_os("VIRTUAL_ENV").is_some_and(|environment| !environment.is_empty());
    let own = installed.filter(|folder| !is_active && fs_err::exists(folder.with_file_name("pyvenv.cfg")).unwrap_or_default());
    env::join_paths(iter::chain(own, env::split_paths(&stated))).unwrap_or(stated)
}

fn engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn regroup(started: Timestamp) -> io::Error {
    let grouped = env::current_exe().and_then(|engine| {
        let invocation = iter::chain([OsString::from(engine), format!("--started={started}").into()], env::args_os().skip(1));
        with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)
    });
    grouped.map_or_else(identity, |mut command| command.exec())
}
