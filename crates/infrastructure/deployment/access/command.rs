use core::pin::pin;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::{env, process};

use futures::future::{Either, select};
use nonempty_collections::NEVec;
use secrecy::ExposeSecret;
use tokio::io::AsyncWrite;
use tokio::process::Command;
use zirbana::app::process::Stop;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::resources::Resources;
use zirbana_terminal::process::{ExitStatus, Group, Output};
use zirbana_terminal::pty;

use crate::accounts::credentials::is_app_variable;
use crate::development::cleanup::collect_if_due;
use crate::development::{Lifetime, LocalEnvironment, Session};
use crate::host::{Host, Run, processors};
use crate::observation::telemetry::{EXPORT_PREFIX, Instrumentation};
use crate::plan::local_resources;
use crate::requests::{Exec, defined};
use crate::{Cancel, DeploymentError, Operation};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Exec {
    pub async fn attach(&self, lifetime: &mut Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (command, mut session) = run.bounded(async || prepare(definition.document(), &self.app, &self.command, host).await).await?;
            let ended = pty::run(command, async { select(pin!(session.wait()), pin!(run.cancelled())).await.factor_first().0 }).await;
            session.finish(ended.map_err(DeploymentError::from).flatten()).await
        })
        .await
    }

    pub async fn capture(&self, lifetime: &mut Run, host: &Host, streams: (impl AsyncWrite + Unpin, impl AsyncWrite + Unpin)) -> Result<Output<Cancel>, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (mut command, mut session) = run.bounded(async || prepare(definition.document(), &self.app, &self.command, host).await).await?;
            let mut lost = None;
            let interrupted = async {
                match select(pin!(session.wait()), pin!(run.interrupted())).await {
                    Either::Left((failure, _)) => {
                        lost = Some(failure);
                        Cancel::Requested
                    }
                    Either::Right((cancel, _)) => cancel,
                }
            };
            let captured = Group::capture(&mut command, self.stdin.as_deref().map(str::as_bytes), streams, Stop::within().into(), interrupted).await;
            let captured = captured.map_err(|source| DeploymentError::Io { operation: Operation::Run, source });
            session.finish(DeploymentError::cleaned(captured, lost.map_or(Ok(()), Err))).await
        })
        .await
    }
}

async fn prepare(document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<(Command, Session), DeploymentError> {
    let failed = |operation: Operation| move |source| DeploymentError::Io { operation, source };
    let (program, arguments) = command.split_first().ok_or_else(|| failed(Operation::Run)(ErrorKind::InvalidInput.into()))?;
    let app = document
        .apps
        .iter()
        .find(|held| held.id.name() == app)
        .ok_or_else(|| DeploymentError::Stranger { app: app.clone(), held: NEVec::try_from_vec(document.apps.iter().map(|held| held.id.name().clone()).collect()) })?;
    let settings = crate::application::configuration::inherited(app)?;
    let declared = local_resources(document)?;
    let dependencies = declared.dependencies(document);
    let addresses = dependencies.needed(&app.id);
    let Resources { containers, instances, .. } = &declared;
    let needed = instances.iter().filter(|instance| addresses.contains(&instance.address())).cloned().collect::<Vec<_>>();
    let bound = processors()?;
    crate::configuration::write_bounded(&document.backend, [app], host, bound).await?;
    let session = if needed.is_empty() {
        collect_if_due(&host.home).await;
        Session::default()
    } else {
        let resources = Resources { containers: containers.clone(), instances: needed, daemons: Vec::new() };
        Box::pin(LocalEnvironment::new(document, host, resources, Lifetime::Command, bound).start()).await?.1.map_err(DeploymentError::observations)?
    };
    let shares = match Bindings::new(instances).connect(document, app, &crate::services::serving(&session.record), Access::Loopback, &BTreeMap::new()) {
        Ok(shares) => shares,
        Err(errors) => return session.finish(Err(errors.into())).await,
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
    Ok((spawned, session))
}
