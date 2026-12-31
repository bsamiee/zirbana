use core::{convert::identity, iter};
use std::error::Report;
use std::io::{IsTerminal, Seek, Write};
use std::path::{Path, PathBuf};
use std::{
    env, io,
    process::{ExitCode, Stdio},
};
use std::{ffi::OsString, os::unix::process::CommandExt};

use futures::FutureExt;
use rustix::fs::Access;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt;
use tokio::signal::unix::SignalKind;
use tracing_subscriber::filter::LevelFilter;
use zirbana_deployment::host::engine::Engine;
use zirbana_deployment::host::{DefinitionSource, Host, Run};
use zirbana_deployment::requests::{Invocation, Kind, Operation, OperationResult, PROGRESS_PREFIX, Request};
use zirbana_deployment::{DeploymentError, Failure};
use zirbana_machine::docker::GROUP;
use zirbana_mcp::Server;
use zirbana_service_manager::supervision::Stop;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::with_group;
use zirbana_terminal::program::Runtime;
use zirbana_terminal::signals::Signals;
use zirbana_terminal::standard_streams::Reader;

use crate::arguments::{Arguments, Command, CompiledDefinition, OutputFormat, ProgressFormat, ProjectOptions};
use crate::errors::{CliError, CommandFailure};
use crate::output::{Channel, Output, Printer, write_event};
use crate::service::ServiceCommand;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectOptions {
    // --- [HOST]

    pub(crate) async fn host(&self) -> Result<Host, CliError> {
        let root = fs_err::canonicalize(self.directory.as_deref().unwrap_or(Path::new("."))).map_err(CliError::during("resolve the project directory"))?;
        let definition = match &self.definition {
            None => DefinitionSource::Project,
            Some(CompiledDefinition::Input) => DefinitionSource::Document(self.input().await?.into()),
            Some(CompiledDefinition::File(file)) => DefinitionSource::Document(fs_err::tokio::read(file).await.map_err(CliError::during("read the compiled definition"))?.into()),
        };
        let (home, engine) = (self.home()?, current_engine()?);
        Ok(Host { definition, path: program_search_path(&engine), started: self.started, ..Host::new(root, home, engine) })
    }

    #[expect(clippy::disallowed_methods, reason = "A system service and a container can start without `HOME`, and the user record still names the folder")]
    pub(crate) fn home(&self) -> Result<PathBuf, CliError> { Ok(self.home.clone().or_else(env::home_dir).ok_or(CliError::MissingHome)?.components().collect()) }

    // --- [INPUT]

    async fn input(&self) -> Result<&[u8], CliError> {
        let reading = async || {
            let mut bytes = Vec::new();
            Reader::stdin()?.read_to_end(&mut bytes).await.map_err(CliError::during("read standard input"))?;
            Ok::<_, CliError>(bytes)
        };
        self.input.get_or_try_init(reading).await.map(Vec::as_slice)
    }

    // --- [LIFETIME]

    pub(crate) fn run(&self, command: &'static str) -> Result<Run, CliError> { Ok(Run::new(command, self.started).with_signals()?.within(self.within)) }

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

    pub(crate) fn perform<O: Operation>(&self, operation: O, output: &Output, format: OutputFormat) -> Result<ExitCode, CliError> {
        let channel = Channel::of(O::KIND, format);
        let is_followed = O::KIND != Kind::Process || self.progress.is_some() || io::stderr().is_terminal();
        blocked(Runtime::Current, async {
            let run = self.run(O::NAME)?.with_directory(self.directory.clone());
            let run = if is_followed { output.follow(run, channel) } else { run };
            let host = run.bounded(async || self.host().await).await?;
            let call = Request::from(operation).open(run.clone(), &host).await?;
            let ended = call.perform(&mut Printer { output, channel, format }).await?;
            ended.map(Into::into).map_err(|cancel| run.ended(cancel).into())
        })
    }

    // --- [SDK]

    pub(crate) async fn invoke<O: Operation>(&self) -> Result<OperationResult<Value>, CliError> {
        let run = match self.progress {
            Some(ProgressFormat::Json) => self.run(O::NAME)?.with_progress(|event| write_event(PROGRESS_PREFIX, &event)),
            Some(ProgressFormat::Text | ProgressFormat::None) | None => self.run(O::NAME)?.with_progress(drop),
        };
        let mut lines = run.bounded(async || self.input().await).await?.splitn(2, |byte| *byte == b'\n');
        let (arguments, document) = (lines.next().unwrap_or_default(), lines.next().unwrap_or_default());
        let arguments = zirbana::decoding::read::<Map<String, Value>>(arguments).map_err(|source| DeploymentError::from(source).during("decode the operation arguments"))?;
        let request = Request::<O>::read(arguments)?;
        let definitions = [self.definition.is_some(), !document.is_empty(), request.place.definition.is_some()];
        (definitions.into_iter().filter(|is_stated| *is_stated).count() < 2).ok_or_else(|| {
            let reason = "is stated twice. State it in `--definition`, under `in` or behind the arguments".to_owned();
            DeploymentError::Destination { name: "definition".to_owned(), reason }
        })?;
        let host = match (run.bounded(async || self.host().await).await?, document) {
            (host, []) => host,
            (host, document) => Host { definition: DefinitionSource::Document(document.into()), ..host },
        };
        let directory = self.directory.as_ref().map(|_| host.root.clone());
        let Invocation { result, ended } = request.invoke(run.with_directory(directory), &host, Capture::default).await;
        Ok(match (ended, result) {
            (Err(error), OperationResult::Failed { failure }) if error.needs_group() =>
                OperationResult::Failed { failure: Box::new(Failure { message: Report::new(self.regroup(error)).to_string(), ..*failure }) },
            (_, result) => result,
        })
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
        Command::Mcp => Output::open(ProgressFormat::None, level, log).and_then(|_| mcp(&project)),
        Command::Service(command @ ServiceCommand::Operation { .. }) => command.execute(&project),
        Command::Service(command) => Output::open(ProgressFormat::None, level, log).and_then(|_| command.execute(&project)),
    };
    ended.map_err(|error| {
        let error = Box::new(if let CliError::Deployment(error) = error { project.regroup(error).into() } else { error });
        CommandFailure { error, directory: project.directory, definition: project.definition }
    })
}

fn mcp(project: &ProjectOptions) -> Result<ExitCode, CliError> {
    blocked(Runtime::Pool { shutdown: <Stop>::GRACE }, async {
        let stopped = Signals::listen([SignalKind::interrupt(), SignalKind::terminate()])?;
        Box::pin(Server::new(project.host().await?, project.within).serve_stdio(stopped.map(drop))).await.map_err(DeploymentError::from)?;
        Ok(ExitCode::SUCCESS)
    })
}

fn prefer_disk_for_tempfiles() {
    const DISK: &str = "/var/tmp";
    let is_memory = cfg!(target_os = "linux") && env::var_os("TMPDIR").is_none();
    (is_memory && rustix::fs::access(DISK, Access::WRITE_OK | Access::EXEC_OK).is_ok()).then(|| drop(tempfile::env::override_temp_dir(DISK.as_ref())));
}

pub(crate) fn blocked<T>(runtime: Runtime, work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { runtime.block_on(work).map_err(CliError::during("start a runtime"))? }

fn program_search_path(engine: &Engine) -> OsString {
    let path = env::var_os("PATH").unwrap_or_default();
    let is_active = env::var_os("VIRTUAL_ENV").is_some_and(|environment| !environment.is_empty());
    let installed = (!is_active).then(|| fs_err::canonicalize(&engine.path).ok()).flatten();
    let virtualenv_bin = installed.as_deref().and_then(Path::parent).filter(|bin| fs_err::exists(bin.with_file_name("pyvenv.cfg")).unwrap_or_default());
    virtualenv_bin.and_then(|bin| env::join_paths(iter::chain([bin.to_path_buf()], env::split_paths(&path))).ok()).unwrap_or(path)
}

pub(crate) fn current_engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(CliError::during("locate the engine executable")) }
