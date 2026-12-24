use core::iter;
use std::os::unix::process::CommandExt;
use std::process::ExitCode;
use std::{env, io};

use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use zirbana::project::Document;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::Session;
use zirbana_deployment::host::{Engine, Host, Run, STARTED, processors};
use zirbana_deployment::requests::{Connect, Exec, Logs, Request, defined};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Backup, Command, Project, Report, State, Telemetry};
use crate::errors::{Action, CliError};
use crate::output::{Output, print};

// --- [MODULES] -------------------------------------------------------------------------

mod internal;
mod serve;

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Project {
    fn host(self) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        Ok(Host {
            root: fs_err::canonicalize(self.directory.unwrap_or_else(|| ".".into())).map_err(|source| CliError::Io { action: Action::Directory, source })?,
            home: self.home.ok_or(CliError::MissingHome)?.components().collect(),
            path: self.path,
            engine: engine()?,
            auth_config: credential(zirbana_registry::AuthConfig::VARIABLE),
            doppler_token: credential(zirbana_deployment::accounts::credentials::DOPPLER_TOKEN),
            started: self.started.unwrap_or_else(Timestamp::now),
        })
    }

    fn run<T>(self, command: &'static str, operation: impl AsyncFnOnce(&mut Run, &Host) -> Result<T, DeploymentError>) -> Result<T, CliError> {
        let within = self.within;
        let host = self.host()?;
        blocked(async {
            let mut run = Run::new(command, host.started).with_signals()?;
            run.bound(within);
            Ok(Box::pin(operation(&mut run, &host)).await?)
        })
    }

    fn answer<R: Request + clap::Args>(self, Report { request, format }: Report<R>) -> Result<ExitCode, CliError> {
        self.run(R::NAME, async |run, host| request.answer(run, host, &mut Output::from(format)).await).map(|()| ExitCode::SUCCESS)
    }
}

pub(crate) fn execute(Arguments { command, project, verbosity, log: directives }: Arguments) -> Result<ExitCode, CliError> {
    log(verbosity.tracing_level_filter(), directives.as_deref())?;
    let started = project.started.unwrap_or_else(Timestamp::now);
    match dispatch(command, Project { started: Some(started), ..project }) {
        Err(CliError::Deployment(DeploymentError::Regroup)) => Err(CliError::Io { action: Action::Regroup, source: regroup(started) }),
        finished => finished,
    }
}

fn dispatch(command: Command, project: Project) -> Result<ExitCode, CliError> {
    match command {
        Command::Generate(report) => project.answer(report),
        Command::Plan(report) => project.answer(report),
        Command::Apply(report) => project.answer(report),
        Command::Rollback(report) => project.answer(report),
        Command::Destroy(report) => project.answer(report),
        Command::State(State::Inspect(report)) => project.answer(report),
        Command::State(State::History(report)) => project.answer(report),
        Command::State(State::Repair(report)) => project.answer(report),
        Command::State(State::Adopt(report)) => project.answer(report),
        Command::State(State::Unlock(report)) => project.answer(report),
        Command::Backup(Backup::Create(report)) => project.answer(report),
        Command::Backup(Backup::List(report)) => project.answer(report),
        Command::Backup(Backup::Test(report)) => project.answer(report),
        Command::Delivery(report) => project.answer(report),
        Command::Daemon(report) => project.answer(report),
        Command::Metrics(report) => project.answer(report),
        Command::Cost(report) => project.answer(report),
        Command::Telemetry(Telemetry::Query(report)) => project.answer(*report),
        Command::Telemetry(Telemetry::Probe(report)) => project.answer(*report),
        Command::Telemetry(Telemetry::Slo(report)) => project.answer(*report),
        Command::Telemetry(Telemetry::Releases(report)) => project.answer(report),
        Command::Telemetry(Telemetry::Retention(report)) => project.answer(report),
        Command::Connect(connect) => project.run(Connect::NAME, async |run, host| connect.attach(run, host).await).map(Into::into),
        Command::Exec(exec) => project.run(Exec::NAME, async |run, host| exec.attach(run, host).await).map(Into::into),
        Command::Logs(logs) => project.run(Logs::NAME, async |run, host| logs.read(run, host, (tokio::io::stdout(), tokio::io::stderr())).await).map(|()| ExitCode::SUCCESS),
        Command::Up => up(project),
        Command::Config { schema: true } => Ok(print(format!("{}\n", serde_json::json!(Document::schema())).as_bytes())?).map(|()| ExitCode::SUCCESS),
        Command::Config { schema: false } => project.run("config", async |lifetime, host| defined(lifetime, host, async |_, definition| print(definition.bytes())).await).map(|()| ExitCode::SUCCESS),
        Command::Telemetry(Telemetry::Serve(receiver)) => serve::telemetry(project, receiver),
        Command::Mcp => serve::mcp(project),
        Command::Prune { system } => internal::prune(project, system),
        Command::Internal(command) => internal::execute(project, command),
    }
}

fn up(project: Project) -> Result<ExitCode, CliError> {
    project
        .run("up", async |lifetime, host| {
            defined(lifetime, host, async |run, definition| {
                let session = run.bounded(async || Session::start(definition.document(), host, processors()?).await).await?;
                let files = session.files().iter().format_with("", |path, line| line(&format_args!("file {}\n", path.display())));
                let processes = session.processes().iter().format_with("", |process, line| line(&format_args!("{process}\n")));
                print(format!("{}{files}{processes}", session.services()).as_bytes())?;
                session.hold(run).await
            })
            .await
        })
        .map(|()| ExitCode::SUCCESS)
}

fn blocked<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> { Runtime::Current.block_on(work).map_err(|source| CliError::Io { action: Action::Runtime, source })? }

fn engine() -> Result<Engine, CliError> { env::current_exe().and_then(Engine::read).map_err(|source| CliError::Io { action: Action::Engine, source }) }

#[expect(clippy::disallowed_methods, reason = "The process restarts with the arguments it was given")]
fn regroup(started: Timestamp) -> io::Error {
    let grouped = env::current_exe().and_then(|engine| {
        let invocation = iter::chain([engine.into_os_string()], env::args_os().skip(1));
        with_group(GROUP, env::var_os("PATH").as_deref(), invocation).map_err(io::Error::other)
    });
    grouped.map_or_else(core::convert::identity, |mut command| command.env(STARTED, started.to_string()).exec())
}
