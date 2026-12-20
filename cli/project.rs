use std::ffi::OsString;
use std::path::PathBuf;
use std::{env, io};

use clap::{Args, ValueHint};
use jiff::Timestamp;
use secrecy::SecretString;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zirbana_deployment::host::{Host, Run, STARTED};
use zirbana_document::definition::Document;
use zirbana_document::measure::Duration;
use zirbana_document::process::Stop;

use crate::definition::{Declaration, evaluate};
use crate::error::{CliError, Operation};

#[derive(Debug, Clone, Args)]
pub(crate) struct Project {
    #[arg(short = 'C', long, env = "ZIRBANA_DIR", global = true, value_hint = ValueHint::DirPath, help = "Project directory containing the backend definition")]
    directory: Option<PathBuf>,
    #[arg(long = "timeout", env = "ZIRBANA_TIMEOUT", global = true, help = "Maximum time for a project operation")]
    within: Option<Duration>,
    #[arg(long, env = "HOME", global = true, hide = true)]
    home: Option<PathBuf>,
    #[arg(long, env = "PATH", global = true, hide = true, default_value = "")]
    path: OsString,
    #[arg(long, env = STARTED, global = true, hide = true)]
    started: Option<Timestamp>,
}

impl Project {
    pub(crate) fn home(&self) -> Result<PathBuf, CliError> { self.home.as_ref().map(|path| path.components().collect()).ok_or(CliError::MissingHome) }

    pub(crate) fn directory(&self) -> Result<PathBuf, CliError> {
        self.directory.as_deref().map_or_else(|| fs_err::canonicalize("."), fs_err::canonicalize).map_err(|source| Operation::Directory.failure(source))
    }

    pub(crate) const fn within(&self) -> Option<Duration> { self.within }

    pub(crate) fn controller(&self, root: PathBuf) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        Ok(Host {
            engine: env::current_exe().map_err(|source| Operation::Engine.failure(source))?,
            root,
            home: self.home()?,
            path: self.path.clone(),
            auth_config: credential(zirbana_document::registry::DOCKER_AUTH_CONFIG),
            doppler_token: credential(zirbana_document::provider::doppler::TOKEN),
            started: self.started.unwrap_or_else(Timestamp::now),
        })
    }

    pub(crate) fn run<T>(&self, command: &'static str, operation: impl AsyncFnOnce(&mut Run, &Declaration, &Document, &Host) -> Result<T, CliError>) -> Result<T, CliError> {
        let controller = self.controller(self.directory()?)?;
        blocked(async {
            let mut run = Run::new(command, controller.started).with_signals()?;
            let written = load(&mut run, &controller, self.within).await?;
            operation(&mut run, &written, written.document(), &controller).await.map_err(|error| written.attach(error))
        })
    }
}

pub(crate) fn blocked<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> {
    let runtime = Builder::new_current_thread().enable_all().build().map_err(|source| CliError::Io { operation: Operation::Runtime, source })?;
    let ended = runtime.block_on(work);
    runtime.shutdown_background();
    ended
}

pub(crate) fn service<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> {
    let runtime = Builder::new_multi_thread().enable_all().build().map_err(|source| Operation::Runtime.failure(source))?;
    let ended = runtime.block_on(work);
    runtime.shutdown_timeout(Stop::within().into());
    ended
}

pub(crate) async fn load(run: &mut Run, host: &Host, within: Option<Duration>) -> Result<Declaration, CliError> {
    run.bound(within);
    let written = run.bounded(async || evaluate(&host.root, &host.path).await).await?;
    let timeout = written.document().timeout;
    run.bound(within.into_iter().chain(timeout).min());
    Ok(written)
}

pub(crate) fn shutdown() -> Result<impl Future<Output = ()> + Send + 'static, CliError> {
    signals(SignalKind::interrupt(), SignalKind::terminate()).map_err(|source| Operation::Signal.failure(source))
}

pub(crate) fn signals(first: SignalKind, second: SignalKind) -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let (mut first, mut second) = (signal(first)?, signal(second)?);
    Ok(async move {
        tokio::select! {
            _ = first.recv() => (),
            _ = second.recv() => (),
        }
    })
}
