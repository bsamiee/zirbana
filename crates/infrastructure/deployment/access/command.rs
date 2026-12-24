use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::{env, process};

use nonempty_collections::{NEBTreeSet, NEVec};
use secrecy::ExposeSecret;
use tokio::io::AsyncWrite;
use tokio::process::Command;
use zirbana::app::process::Stop;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::resources::Resources;
use zirbana_placement::selection;
use zirbana_terminal::process::{ExitStatus, Group, Output};
use zirbana_terminal::pty;

use crate::accounts::credentials::is_app_variable;
use crate::development::cleanup::collect_if_due;
use crate::development::{Session, started};
use crate::host::{Host, Run, processors};
use crate::observation::telemetry::{EXPORT_PREFIX, Instrumentation};
use crate::plan::local_resources;
use crate::requests::{Exec, defined};
use crate::{Cancel, DeploymentError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Exec {
    pub async fn attach(&self, lifetime: &mut Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (command, mut holding) = run.bounded(async || prepare(definition.document(), &self.app, &self.command, host).await).await?;
            let ended = pty::run(command, interrupted(run, holding.as_mut())).await;
            finish(holding, ended.map_err(DeploymentError::from).flatten()).await
        })
        .await
    }

    pub async fn capture(&self, lifetime: &mut Run, host: &Host, streams: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin)) -> Result<Output<Cancel>, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (command, holding) = run.bounded(async || prepare(definition.document(), &self.app, &self.command, host).await).await?;
            captured(run, command, holding, self.stdin.as_deref().map(str::as_bytes), streams).await
        })
        .await
    }
}

async fn interrupted(run: &Run, session: Option<&mut Session>) -> DeploymentError {
    tokio::select! {
        failure = session_failure(session) => failure,
        failure = run.cancelled() => failure,
    }
}

async fn captured(
    run: &mut Run,
    mut command: Command,
    mut holding: Option<Session>,
    input: Option<&[u8]>,
    streams: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin),
) -> Result<Output<Cancel>, DeploymentError> {
    let mut lost = None;
    let done = {
        let interrupted = async {
            tokio::select! {
                failure = session_failure(holding.as_mut()) => {
                    lost = Some(failure);
                    Cancel::Requested
                }
                cancel = run.interrupted() => cancel,
            }
        };
        Group::capture(&mut command, input, streams, Stop::within().into(), interrupted).await.map_err(|source| DeploymentError::Io { operation: Operation::Run, source })
    };
    finish(holding, DeploymentError::cleaned(done, lost.map_or(Ok(()), Err))).await
}

async fn prepare(document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<(Command, Option<Session>), DeploymentError> {
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let (program, arguments) = command.split_first().ok_or_else(|| failed(Operation::Run)(ErrorKind::InvalidInput.into()))?;
    let app = document
        .apps
        .iter()
        .find(|held| held.id.name() == app)
        .ok_or_else(|| DeploymentError::Stranger { app: app.clone(), held: NEVec::try_from_vec(document.apps.iter().map(|held| held.id.name().clone()).collect()) })?;
    let settings = crate::application::configuration::settings(app)?;
    let resources = local_resources(document)?;
    let selection = resources.dependencies(document).select(&NEBTreeSet::new(app.id.clone()), selection::Operation::Deploy)?;
    let Resources { containers, instances, .. } = resources;
    let bound = processors()?;
    crate::configuration::write_bounded(&document.backend, [app], host, bound).await?;
    let bindings = Bindings::new(&instances);
    let parts = instances.iter().filter(|instance| selection.needs(instance.name())).cloned().collect::<Vec<_>>();
    let holding = if parts.is_empty() {
        collect_if_due(&host.home, bound).await;
        Ok(None)
    } else {
        Box::pin(started(document, host, &containers, &parts, None, bound)).await.map(Some)
    }?;
    let serving = holding.as_ref().map_or_else(Default::default, |held| crate::services::serving(&held.record));
    let shares = match bindings.connect(document, app, &serving, Access::Loopback, &BTreeMap::new()) {
        Ok(shares) => shares,
        Err(errors) => return finish(holding, Err(errors.into())).await,
    };
    let service = app.id.name().as_ref();
    let observed = Instrumentation {
        namespace: document.backend.as_ref(),
        environment: LOCAL,
        service,
        instance: &format!("{service}.{}", process::id()),
        revision: None,
        process: None,
        settings: document.telemetry.as_ref(),
    };
    let mut spawned = Command::new(program);
    let exports = |name: &OsStr| name.as_encoded_bytes().starts_with(EXPORT_PREFIX.as_bytes());
    env::vars_os().map(|(name, _)| name).filter(|name| is_app_variable(name) || exports(name)).for_each(|name| {
        spawned.env_remove(name);
    });
    spawned
        .args(arguments)
        .current_dir(&host.root)
        .env("PATH", &host.path)
        .envs(observed.variables(&app.source).into_iter().filter(|(name, _)| exports(name.as_ref()) || env::var_os(name).is_none()))
        .envs(settings.iter().map(|(name, value)| (name.as_ref(), value)))
        .envs(shares.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())));
    Ok((spawned, holding))
}

async fn finish<T>(holding: Option<Session>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    match holding {
        Some(session) => session.finish(result).await,
        None => result,
    }
}

async fn session_failure(holding: Option<&mut Session>) -> DeploymentError {
    match holding {
        Some(session) => loop {
            match session.wait().await {
                Ok(()) => (),
                Err(failure) => break failure,
            }
        },
        None => core::future::pending().await,
    }
}
