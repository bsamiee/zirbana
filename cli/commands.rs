use core::{convert::identity, iter};
use std::io::{IsTerminal, Seek, Write};
use std::path::{Path, PathBuf};
use std::{
    env, io,
    process::{ExitCode, Stdio},
};
use std::{ffi::OsString, os::unix::process::CommandExt};

use jiff::Timestamp;
use rustix::fs::Access;
use serde_json::{Value, json};
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::requests::{self, Execution, Failure, Operation, OperationResult, PROGRESS_PREFIX, Project, Request, Streams};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::capture::Capture;
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Command, ProgressFormat, ProjectOptions, RequestArguments};
use crate::errors::{CliError, CommandFailure};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod servers;
pub(crate) mod service;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectOptions {
    fn host(&self) -> Result<Host, CliError> { self.host_at(fs_err::canonicalize(self.directory()).map_err(CliError::during("resolve the project directory"))?) }

    fn directory(&self) -> &Path { self.directory.as_deref().unwrap_or(Path::new(".")) }

    fn host_at(&self, root: PathBuf) -> Result<Host, CliError> {
        let (home, engine) = (self.home()?, current_engine()?);
        Ok(Host { root, secret_root: None, sql: None, home, path: program_search_path(&engine), engine, started: self.started })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    fn home(&self) -> Result<PathBuf, CliError> { Ok(self.home.clone().or_else(env::home_dir).ok_or(CliError::MissingHome)?.components().collect()) }

    fn run(&self, command: &'static str) -> Result<Run, CliError> { Ok(Run::new(command, self.started).with_signals()?.within(self.within)) }

    async fn scoped(&self, command: &'static str, project: Project, prefix: &'static str) -> Result<(Run, Host), CliError> {
        let run = self.run(command)?;
        let root = run.bounded(async || project.resolve(self.directory()).await).await?;
        let run = match self.progress {
            Some(ProgressFormat::Json) => run.with_progress(move |event| {
                serde_json::to_string(&event).ok().into_iter().for_each(|event| drop(writeln!(io::stderr().lock(), "{prefix}{event}")));
            }),
            Some(ProgressFormat::Text) => run.with_progress(|event| drop(writeln!(io::stderr().lock(), "{event}"))),
            Some(ProgressFormat::None) => run.with_progress(drop),
            None => run,
        };
        Ok((run, self.host_at(root)?))
    }

    fn terminal<O: Operation>(&self, input: O, operation: impl AsyncFnOnce(O, &Run, &Host) -> Result<ExitCode, DeploymentError>) -> Result<ExitCode, CliError> {
        blocked(Runtime::Current, async {
            let (run, host) = self.scoped(O::NAME, input.project(), "").await?;
            Ok(Box::pin(operation(input, &run, &host)).await?)
        })
    }

    pub(crate) fn answer<R: Request>(&self, RequestArguments { request, mut output }: RequestArguments<R>) -> Result<ExitCode, CliError> {
        self.terminal(request, async |input, run, host| input.answer(run, host, &mut output).await.map(|()| ExitCode::SUCCESS))
    }

    pub(crate) fn attach<C: requests::Command>(&self, command: C) -> Result<ExitCode, CliError> {
        self.terminal(command, async |input, run, host| input.execute(run, host, None).await?.map(Into::into).map_err(|cancel| run.ended(cancel)))
    }

    pub(crate) async fn invoke_command<C: requests::Command>(&self, data: &[u8]) -> OperationResult<Value> {
        self.invoke(data, async |command: C, run, host| {
            let (mut stdout, mut stderr) = (Capture::default(), Capture::default());
            let outcome = command.execute(run, host, Some(Streams { stdout: &mut stdout, stderr: &mut stderr })).await;
            let (execution, failure) = Execution::collect(outcome, stdout, stderr);
            match failure {
                Some(error) => Err((Box::new(error), execution.has_output().then(|| json!(execution)))),
                None => Ok(json!(execution)),
            }
        })
        .await
    }

    pub(crate) async fn invoke<O: Operation>(&self, data: &[u8], operation: impl AsyncFnOnce(O, &Run, &Host) -> Result<Value, (Box<DeploymentError>, Option<Value>)>) -> OperationResult<Value> {
        let outcome = async {
            let input = zirbana::decoding::read::<O>(data).map_err(|source| (CliError::from(DeploymentError::from(source).during("read the operation arguments")), None))?;
            let (run, host) = self.scoped(O::NAME, input.project(), PROGRESS_PREFIX).await.map_err(|error| (error, None))?;
            operation(input, &run, &host).await.map_err(|(error, partial)| (CliError::from(*error), partial))
        }
        .await;
        match outcome {
            Ok(result) => OperationResult::Completed { result },
            Err((error, partial)) => OperationResult::Failed { failure: Box::new(self.failure(regroup(error, self.started, Some(data)), partial)) },
        }
    }

    fn failure(&self, error: CliError, partial: Option<Value>) -> Failure<Value> {
        match error {
            CliError::Deployment(error) => Failure::from_error(&error, partial, self.directory.as_deref()),
            error => Failure::diagnostic(error.class().unwrap_or(FailureClass::Refused), error.to_string()),
        }
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, CommandFailure> {
    let level = verbosity.tracing_level_filter();
    let machine = matches!(&command, Command::Service(service::ServiceCommand::Operation { .. }));
    let progress = project.progress.or_else(|| (!machine && level >= LevelFilter::WARN && io::stderr().is_terminal()).then_some(ProgressFormat::Text));
    let project = ProjectOptions { progress, ..project };
    let own = format!("{}={level}", env!("CARGO_BIN_NAME"));
    (!machine && !matches!(project.progress, Some(ProgressFormat::Json)))
        .then(|| log(level.min(LevelFilter::WARN), Some(directives.as_deref().unwrap_or(&own))))
        .transpose()
        .map_err(CliError::from)
        .and_then(|_| {
            prefer_disk_for_tempfiles();
            match command {
                Command::Registered(command) => command.execute(&project),
                Command::Mcp => servers::mcp(&project),
                Command::Service(command) => command.execute(&project),
            }
        })
        .map_err(|error| regroup(error, project.started, None))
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
    let is_active = env::var_os("VIRTUAL_ENV").is_some_and(|environment| !environment.is_empty());
    let installed = (!is_active).then(|| fs_err::canonicalize(&engine.path).ok()).flatten();
    let virtualenv_bin = installed.as_deref().and_then(Path::parent).filter(|bin| fs_err::exists(bin.with_file_name("pyvenv.cfg")).unwrap_or_default()).map(Path::to_path_buf);
    env::join_paths(iter::chain(virtualenv_bin, env::split_paths(&path))).unwrap_or(path)
}

fn current_engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn regroup(error: CliError, started: Timestamp, input: Option<&[u8]>) -> CliError {
    let restart = || {
        let engine = env::current_exe()?;
        let invocation = iter::chain([OsString::from(engine), format!("--started={started}").into()], env::args_os().skip(1));
        let mut command = with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)?;
        let stdin = input
            .map(|data| {
                let mut saved = tempfile::tempfile()?;
                saved.write_all(data)?;
                saved.rewind()?;
                Ok::<_, io::Error>(Stdio::from(saved))
            })
            .transpose()?
            .unwrap_or_else(Stdio::inherit);
        Ok::<_, io::Error>(command.stdin(stdin).exec())
    };
    match error {
        CliError::Deployment(failure) if failure.needs_group() => failure.during(format!("restart under the Docker group ({})", restart().unwrap_or_else(identity))).into(),
        error => error,
    }
}
