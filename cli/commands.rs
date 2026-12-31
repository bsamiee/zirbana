use core::{convert::identity, iter};
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::{
    env, io,
    process::{ExitCode, Stdio},
};
use std::{ffi::OsString, os::unix::process::CommandExt};

use futures::FutureExt;
use itertools::Itertools;
use rustix::fs::Access;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;
use tokio::signal::unix::SignalKind;
use tracing_subscriber::filter::{EnvFilter, LevelFilter};
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{DefinitionSource, Host, Run};
use zirbana_deployment::requests::{Invocation, Operation, OperationResult, PROGRESS_PREFIX, Request};
use zirbana_deployment::{DeploymentError, Failure, FailureClass, during};
use zirbana_docker::installation::GROUP;
use zirbana_mcp::Server;
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::with_group;
use zirbana_terminal::program::{self, Runtime};
use zirbana_terminal::signals::Signals;
use zirbana_terminal::standard_streams::Reader;

use crate::arguments::{Arguments, Command, CompiledDefinition, ProgressFormat, ProjectOptions, RegisteredCommand};
use crate::errors::CommandFailure;
use crate::output::{Printer, write_event};
use crate::service::ServiceCommand;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectOptions {
    // --- [HOST]

    pub(crate) async fn host(&self) -> Result<Host, DeploymentError> {
        let root = fs_err::canonicalize(self.directory.as_deref().unwrap_or(Path::new("."))).map_err(during("resolve the project directory"))?;
        let definition = match &self.definition {
            None => DefinitionSource::Project,
            Some(CompiledDefinition::Input) => DefinitionSource::Document(self.input().await?.into()),
            Some(CompiledDefinition::File(file)) => DefinitionSource::Document(fs_err::tokio::read(file).await.map_err(during("read the compiled definition"))?.into()),
        };
        Ok(Host { definition, started: self.started, ..Host::new(root, self.home()?, current_engine()?) })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    pub(crate) fn home(&self) -> Result<PathBuf, DeploymentError> {
        let home = self.home.clone().or_else(env::home_dir).map(|home| home.components().collect());
        home.ok_or_else(|| DeploymentError::reported(FailureClass::Refused, "a home directory is required through `HOME` or `--home`"))
    }

    // --- [INPUT]

    async fn input(&self) -> Result<&[u8], DeploymentError> {
        let reading = async || {
            let mut bytes = Vec::new();
            Reader::stdin()?.read_to_end(&mut bytes).await.map_err(during("read standard input"))?;
            Ok::<_, DeploymentError>(bytes)
        };
        self.input.get_or_try_init(reading).await.map(Vec::as_slice)
    }

    // --- [LIFETIME]

    pub(crate) fn run(&self, command: &'static str) -> Result<Run, DeploymentError> { Ok(Run::new(command, self.started).with_signals()?.within(self.within)) }

    #[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
    fn regroup(&self, error: DeploymentError) -> DeploymentError {
        let restart = || {
            let invocation = iter::chain([OsString::from(env::current_exe()?), format!("--started={}", self.started).into()], env::args_os().skip(1));
            let mut command = with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)?;
            let replayed = self.input.get().map(|data| {
                let mut saved = tempfile::tempfile()?;
                saved.write_all(data)?;
                saved.rewind()?;
                Ok::<_, io::Error>(Stdio::from(saved))
            });
            Ok::<_, io::Error>(command.stdin(replayed.transpose()?.unwrap_or_else(Stdio::inherit)).exec())
        };
        if error.needs_group() { error.during(format!("restart under the Docker group ({})", restart().unwrap_or_else(identity))) } else { error }
    }

    // --- [TERMINAL]

    pub(crate) fn perform<O: Operation>(&self, operation: O, is_json: bool, filter: EnvFilter) -> Result<ExitCode, DeploymentError> {
        blocked(Runtime::Current, async {
            let (run, mut printer) = Printer::open(self.run(O::NAME)?.with_directory(self.directory.clone()), O::KIND, is_json, self.progress, filter)?;
            let host = run.bounded(async || self.host().await).await?;
            let ended = Request::from(operation).open(run.clone(), &host).await?.perform(&mut printer).await?;
            ended.map(Into::into).map_err(|cancel| run.ended(cancel))
        })
    }

    // --- [SDK]

    pub(crate) async fn invoke<O: Operation>(&self) -> Result<OperationResult<Value>, DeploymentError> {
        let run = match self.progress {
            Some(ProgressFormat::Json) => self.run(O::NAME)?.with_progress(|event| write_event(PROGRESS_PREFIX, &event)),
            Some(ProgressFormat::Text | ProgressFormat::None) | None => self.run(O::NAME)?.with_progress(drop),
        };
        let mut lines = run.bounded(async || self.input().await).await?.splitn(2, |byte| *byte == b'\n');
        let (arguments, document) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
        let arguments = zirbana::decoding::read::<Map<String, Value>>(arguments).map_err(during("decode the operation arguments"))?;
        let request = Request::<O>::read(arguments)?;
        let definitions = [self.definition.is_some(), !document.is_empty(), request.place.definition.is_some()];
        let stated = definitions.into_iter().filter(|is_stated| *is_stated).at_most_one();
        stated.map_err(|_| DeploymentError::refused("definition", "is stated twice. State it in `--definition`, under `in` or behind the arguments"))?;
        let host = match (run.bounded(async || self.host().await).await?, document) {
            (host, []) => host,
            (host, document) => Host { definition: DefinitionSource::Document(document.into()), ..host },
        };
        let directory = self.directory.as_ref().map(|_| host.root.clone());
        let Invocation { result, ended } = request.invoke(run.with_directory(directory), &host, Capture::default).await;
        Ok(match (ended, result) {
            (Err(error), OperationResult::Failed { failure }) if error.needs_group() => OperationResult::Failed { failure: Box::new(Failure { message: self.regroup(error).to_string(), ..*failure }) },
            (_, result) => result,
        })
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log }: Arguments) -> Result<ExitCode, CommandFailure> {
    prefer_disk_for_tempfiles();
    let level = verbosity.tracing_level_filter();
    let hidden = (level < LevelFilter::WARN).then_some(ProgressFormat::None);
    let project = ProjectOptions { progress: project.progress.or(hidden), ..project };
    let filter = || {
        let filter = EnvFilter::builder().with_default_directive(level.min(LevelFilter::WARN).into());
        let parsed = filter.parse(log.unwrap_or_else(|| format!("{}={level}", env!("CARGO_BIN_NAME"))));
        parsed.map_err(|error| CommandFailure::Usage(format!("invalid log filter in `--log` or `ZIRBANA_LOG`: {error}").into()))
    };
    let ended = match command {
        command if command.reads_requests() && matches!(project.definition, Some(CompiledDefinition::Input)) => {
            return Err(CommandFailure::Usage("the requests of this command arrive on standard input. State the file of the definition in place of `--definition -`".into()));
        }
        Command::Registered(RegisteredCommand(perform)) => perform(&project, filter()?),
        Command::Service(command @ ServiceCommand::Operation { .. }) => command.execute(&project),
        Command::Service(command) => {
            program::log(filter()?, io::stderr);
            command.execute(&project)
        }
        Command::Mcp => {
            program::log(filter()?, io::stderr);
            mcp(&project)
        }
    };
    ended.map_err(|error| CommandFailure::Deployment { error: Box::new(project.regroup(error)), directory: project.directory, definition: project.definition })
}

fn mcp(project: &ProjectOptions) -> Result<ExitCode, DeploymentError> {
    blocked(Runtime::Pool { shutdown: <Stop>::GRACE }, async {
        let stopped = Signals::listen([SignalKind::interrupt(), SignalKind::terminate()])?;
        Box::pin(Server::new(project.host().await?, project.within).serve_stdio(stopped.map(drop))).await?;
        Ok(ExitCode::SUCCESS)
    })
}

fn prefer_disk_for_tempfiles() {
    const DISK: &str = "/var/tmp";
    let is_memory = cfg!(target_os = "linux") && env::var_os("TMPDIR").is_none();
    (is_memory && rustix::fs::access(DISK, Access::WRITE_OK | Access::EXEC_OK).is_ok()).then(|| drop(tempfile::env::override_temp_dir(DISK.as_ref())));
}

pub(crate) fn blocked<T>(runtime: Runtime, work: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> { runtime.block_on(work).map_err(during("start a runtime"))? }

pub(crate) fn current_engine() -> Result<Engine, DeploymentError> { env::current_exe().and_then(Engine::read).map_err(during("locate the engine executable")) }
