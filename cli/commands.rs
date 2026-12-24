use core::iter;
use std::os::unix::process::CommandExt;
use std::process::ExitCode;
use std::{env, io};

use futures::future::LocalBoxFuture;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::SecretString;
use zirbana::project::Document;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::development::Session;
use zirbana_deployment::host::{Engine, Host, Run, STARTED};
use zirbana_deployment::requests::{Connect, Exec, Logs, Request, answer, defined};
use zirbana_machine::docker::{GROUP, with_group};
use zirbana_terminal::program::{Runtime, log};

use crate::arguments::{Arguments, Command, Project, Report, Requested};
use crate::errors::{Action, CliError};
use crate::output::{Output, print};

// --- [MODULES] -------------------------------------------------------------------------

mod internal;
pub(crate) mod serve;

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

    fn run(self, command: &'static str, operation: Box<dyn for<'run> FnOnce(&'run Run, &'run Host) -> LocalBoxFuture<'run, Result<ExitCode, DeploymentError>>>) -> Result<ExitCode, CliError> {
        let within = self.within;
        let host = self.host()?;
        blocked(async {
            let run = Run::new(command, host.started).with_signals()?.within(within);
            Ok(operation(&run, &host).await?)
        })
    }

    pub(crate) fn answer<R: Request>(self, Report { request, format }: Report<R>) -> Result<ExitCode, CliError> {
        self.run(R::NAME, Box::new(|run, host| Box::pin(async move { answer(request, run, host, &mut Output::from(format)).await.map(|()| ExitCode::SUCCESS) })))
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
        Command::Request(Requested(request)) => request(project),
        Command::Connect(connect) => project.run(Connect::NAME, Box::new(|run, host| Box::pin(async move { connect.attach(run, host).await.map(Into::into) }))),
        Command::Exec(exec) => project.run(Exec::NAME, Box::new(|run, host| Box::pin(async move { exec.attach(run, host).await.map(Into::into) }))),
        Command::Logs(logs) =>
            project.run(Logs::NAME, Box::new(|run, host| Box::pin(async move { logs.read(run, host, (tokio::io::stdout(), tokio::io::stderr())).await.map(|()| ExitCode::SUCCESS) }))),
        Command::Up => up(project),
        Command::Config { schema: true } => Ok(print(format!("{}\n", serde_json::json!(Document::schema())).as_bytes())?).map(|()| ExitCode::SUCCESS),
        Command::Config { schema: false } => project.run("config", Box::new(|run, host| Box::pin(defined(run, host, async |_, definition| print(definition.bytes()).map(|()| ExitCode::SUCCESS))))),
        Command::Mcp => serve::mcp(project),
        Command::Prune { system } => internal::prune(project, system),
        Command::Internal(command) => internal::execute(project, command),
    }
}

fn up(project: Project) -> Result<ExitCode, CliError> {
    project.run(
        "up",
        Box::new(|lifetime, host| {
            Box::pin(defined(lifetime, host, async |run, definition| {
                let session = run.bounded(async || Session::start(definition.document(), host, run.parallel).await).await?;
                let files = session.files.iter().format_with("", |path, line| line(&format_args!("file {}\n", path.display())));
                let processes = session.processes.iter().format_with("", |process, line| line(&format_args!("{process}\n")));
                print(format!("{}{files}{processes}", session.services()).as_bytes())?;
                session.hold(run).await.map(|()| ExitCode::SUCCESS)
            }))
        }),
    )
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
