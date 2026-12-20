use std::env;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use clap::{Args, ValueHint};
use jiff::Timestamp;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use secrecy::SecretString;
use tokio::runtime::Builder;
use tokio::signal::unix::{SignalKind, signal};
use zirbana_deployment::error::DeploymentError;
use zirbana_deployment::host::{Host, Run, STARTED};
use zirbana_document::definition::Document;

use crate::definition::{Written, emitted};
use crate::error::{CliError, Operation};

#[derive(Debug, Args)]
pub(crate) struct Project {
    #[arg(short = 'C', long, env = "ZIRBANA_DIR", global = true, value_hint = ValueHint::DirPath, help = "Project directory containing the backend definition")]
    directory: Option<PathBuf>,
    #[arg(long, env = "HOME", global = true, hide = true)]
    home: Option<PathBuf>,
    #[arg(long, env = "PATH", global = true, hide = true, default_value = "")]
    path: OsString,
    #[arg(long, env = STARTED, global = true, hide = true)]
    started: Option<Timestamp>,
}

impl Project {
    pub(crate) fn home(&self) -> Result<PathBuf, CliError> {
        self.home.as_ref().map(|path| path.components().collect()).ok_or(CliError::MissingHome)
    }

    pub(crate) fn directory(&self) -> io::Result<PathBuf> {
        self.directory.as_deref().map_or_else(|| fs_err::canonicalize("."), |path| fs_err::canonicalize(path))
    }

    pub(crate) fn controller(&self, root: PathBuf) -> Result<Host, CliError> {
        let credential = |name| env::var(name).ok().filter(|value| !value.is_empty()).map(SecretString::from);
        Ok(Host {
            engine: env::current_exe()?,
            root,
            home: self.home()?,
            path: self.path.clone(),
            auth_config: credential(zirbana_document::registry::DOCKER_AUTH_CONFIG),
            doppler_token: credential(zirbana_document::provider::doppler::TOKEN),
            started: self.started.unwrap_or_else(Timestamp::now),
        })
    }

    pub(crate) fn run<T>(&self, command: &'static str, operation: impl AsyncFnOnce(&mut Run, &Written, &Document, &Host) -> Result<T, CliError>) -> Result<T, CliError> {
        let controller = self.controller(self.directory()?)?;
        blocked(async {
            let mut run = Run::new(command, controller.started).with_signals()?;
            let (written, document) = load(&mut run, &controller).await?;
            operation(&mut run, &written, &document, &controller).await.map_err(|error| written.attach(&document, error))
        })
    }
}

pub(crate) fn blocked<T>(work: impl Future<Output = Result<T, CliError>>) -> Result<T, CliError> {
    let runtime = Builder::new_current_thread().enable_all().build().map_err(|source| CliError::Io { operation: Operation::Runtime, source })?;
    let ended = runtime.block_on(work);
    runtime.shutdown_background();
    ended
}

pub(crate) async fn load(run: &mut Run, host: &Host) -> Result<(Written, Document), CliError> {
    let (written, document) = run.bounded(async || emitted(&host.root, &host.path).await).await?;
    run.bound(document.timeout);
    Ok((written, document))
}

pub(crate) fn shutdown() -> io::Result<impl Future<Output = ()> + Send + 'static> {
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    Ok(async move {
        tokio::select! {
            _ = interrupt.recv() => (),
            _ = terminate.recv() => (),
        }
    })
}

impl Written {
    pub(crate) fn attach(&self, document: &Document, error: CliError) -> CliError {
        match error {
            CliError::Deployment(DeploymentError::Refused { refusals, environment }) =>
                self.refused(document, environment.as_ref().and_then(|name| document.environment(name)), refusals),
            CliError::Multiple(errors) => CliError::Multiple(Box::new((*errors).into_nonempty_iter().map(|error| self.attach(document, error)).collect())),
            other => other,
        }
    }
}
