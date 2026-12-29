use core::{convert::identity, iter};
use std::io::{IsTerminal, Seek, Write};
use std::path::{Path, PathBuf};
use std::{
    env, io,
    process::{ExitCode, Stdio},
};
use std::{ffi::OsString, os::unix::process::CommandExt};

use rustix::fs::Access;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::definition::Source;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::requests::{self, Failure, Operation, OperationResult, PROGRESS_PREFIX, Request};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::Runtime;
use zirbana_terminal::standard_streams::Reader;

use self::service::ServiceCommand;
use crate::arguments::{Arguments, Command, CompiledDefinition, ProgressFormat, ProjectOptions, RequestArguments};
use crate::errors::{CliError, CommandFailure};
use crate::output::{Answer, Channel, Output, write_event};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod servers;
pub(crate) mod service;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectOptions {
    // --- [HOST]

    async fn host(&self) -> Result<Host, CliError> {
        let root = fs_err::canonicalize(self.directory()).map_err(CliError::during("resolve the project directory"))?;
        self.host_at(root, self.source().await?)
    }

    fn directory(&self) -> &Path { self.directory.as_deref().unwrap_or(Path::new(".")) }

    fn host_at(&self, root: PathBuf, definition: Source) -> Result<Host, CliError> {
        let (home, engine) = (self.home()?, current_engine()?);
        Ok(Host { root, definition, secret_root: None, sql: None, home, path: program_search_path(&engine), engine, started: self.started })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    fn home(&self) -> Result<PathBuf, CliError> { Ok(self.home.clone().or_else(env::home_dir).ok_or(CliError::MissingHome)?.components().collect()) }

    // --- [INPUT]

    async fn source(&self) -> Result<Source, CliError> {
        match &self.definition {
            None => Ok(Source::Project),
            Some(CompiledDefinition::Input) => Ok(Source::Document(self.input().await?.into())),
            Some(CompiledDefinition::File(file)) => Ok(Source::Document(fs_err::tokio::read(file).await.map_err(CliError::during("read the compiled definition"))?.into())),
        }
    }

    async fn input(&self) -> Result<&[u8], CliError> {
        let reading = async || {
            let mut bytes = Vec::new();
            Reader::stdin()?.read_to_end(&mut bytes).await.map_err(CliError::during("read standard input"))?;
            Ok::<_, CliError>(bytes)
        };
        self.input.get_or_try_init(reading).await.map(Vec::as_slice)
    }

    // --- [LIFETIME]

    fn run(&self, command: &'static str) -> Result<Run, CliError> { Ok(Run::new(command, self.started).with_signals()?.within(self.within)) }

    async fn host_of(&self, run: &Run, request: &impl Operation, definition: Source) -> Result<Host, CliError> {
        let root = run.bounded(async || request.project().resolve(self.directory(), &definition).await).await?;
        self.host_at(root, definition)
    }

    // --- [TERMINAL]

    fn perform<O: Operation>(&self, input: O, follow: impl FnOnce(Run) -> Run, operation: impl AsyncFnOnce(O, &Run, &Host) -> Result<ExitCode, DeploymentError>) -> Result<ExitCode, CliError> {
        blocked(Runtime::Current, async {
            let run = follow(self.run(O::NAME)?);
            let definition = run.bounded(async || self.source().await).await?;
            let host = self.host_of(&run, &input, definition).await?;
            Ok(Box::pin(operation(input, &run, &host)).await?)
        })
    }

    pub(crate) fn answer<R: Request>(&self, output: &Output, RequestArguments { request, format }: RequestArguments<R>) -> Result<ExitCode, CliError> {
        let mut answer = Answer { output, format };
        let follow = |run| output.follow(run, Channel::of::<R>(format));
        self.perform(request, follow, async |input, run, host| input.answer(run, host, &mut answer).await.map(|()| ExitCode::SUCCESS))
    }

    pub(crate) fn attach<C: requests::Command>(&self, output: &Output, command: C) -> Result<ExitCode, CliError> {
        let has_reader = self.progress.is_some() || io::stderr().is_terminal();
        let follow = |run| if has_reader { output.follow(run, Channel::Notices) } else { run };
        self.perform(command, follow, async |input, run, host| input.execute(run, host, None).await?.map(Into::into).map_err(|cancel| run.ended(cancel)))
    }

    // --- [SDK]

    pub(crate) async fn invoke<O: Operation>(&self, operation: impl AsyncFnOnce(O, &Run, &Host) -> Result<Value, (Box<DeploymentError>, Option<Value>)>) -> OperationResult<Value> {
        let prepared = async {
            let run = match self.progress {
                Some(ProgressFormat::Json) => self.run(O::NAME)?.with_progress(|event| write_event(PROGRESS_PREFIX, &event)),
                Some(ProgressFormat::Text | ProgressFormat::None) | None => self.run(O::NAME)?.with_progress(drop),
            };
            let mut lines = run.bounded(async || self.input().await).await?.splitn(2, |byte| *byte == b'\n');
            let (arguments, document) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
            let input = zirbana::decoding::read::<O>(arguments).map_err(|source| DeploymentError::from(source).during("decode the operation arguments"))?;
            let definition = match document {
                [] => run.bounded(async || self.source().await).await?,
                document => Source::Document(document.into()),
            };
            let host = self.host_of(&run, &input, definition).await?;
            Ok::<_, CliError>((input, run, host))
        };
        match prepared.await {
            Ok((input, run, host)) => match operation(input, &run, &host).await {
                Ok(result) => OperationResult::Completed { result },
                Err((error, partial)) => self.failure(regroup((*error).into(), self), partial),
            },
            Err(error) => self.failure(error, None),
        }
    }

    fn failure(&self, error: CliError, partial: Option<Value>) -> OperationResult<Value> {
        let failure = match error {
            CliError::Deployment(error) => Failure::from_error(&error, partial, self.directory.as_deref()),
            error => Failure::diagnostic(error.class().unwrap_or(FailureClass::Refused), error.to_string()),
        };
        OperationResult::Failed { failure: Box::new(failure) }
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log }: Arguments) -> Result<ExitCode, CommandFailure> {
    prefer_disk_for_tempfiles();
    let level = verbosity.tracing_level_filter();
    let ended = match command {
        command if command.reads_requests() && matches!(project.definition, Some(CompiledDefinition::Input)) => Err(CliError::Input),
        Command::Registered(command) => {
            let hidden = (level < LevelFilter::WARN).then_some(ProgressFormat::None);
            Output::open(project.progress.or(hidden).unwrap_or(ProgressFormat::Text), level, log).and_then(|output| command.execute(&project, &output))
        }
        Command::Mcp => Output::open(ProgressFormat::None, level, log).and_then(|_| servers::mcp(&project)),
        Command::Service(command @ ServiceCommand::Operation { .. }) => command.execute(&project),
        Command::Service(command) => Output::open(ProgressFormat::None, level, log).and_then(|_| command.execute(&project)),
    };
    ended.map_err(|error| CommandFailure { error: Box::new(regroup(error, &project)), directory: project.directory, definition: project.definition })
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
    let virtualenv_bin = installed.as_deref().and_then(Path::parent).filter(|bin| fs_err::exists(bin.with_file_name("pyvenv.cfg")).unwrap_or_default());
    virtualenv_bin.and_then(|bin| env::join_paths(iter::chain([bin.to_path_buf()], env::split_paths(&path))).ok()).unwrap_or(path)
}

fn current_engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn regroup(error: CliError, project: &ProjectOptions) -> CliError {
    let restart = || {
        let engine = env::current_exe()?;
        let invocation = iter::chain([OsString::from(engine), format!("--started={}", project.started).into()], env::args_os().skip(1));
        let mut command = with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)?;
        let stdin = project
            .input
            .get()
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
