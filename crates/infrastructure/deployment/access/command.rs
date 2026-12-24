use core::pin::pin;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{self, ErrorKind};
use std::{env, process};

use async_trait::async_trait;
use futures::future::{Either, select};
use secrecy::ExposeSecret;
use tokio::process::Command;
use zirbana::app::process::Stop;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Kind, LOCAL};
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::resources::Resources;
use zirbana_terminal::process::{ExitStatus, Group, Output};
use zirbana_terminal::pty;

use crate::accounts::credentials::is_app_variable;
use crate::development::{Lifetime, LocalEnvironment, Session};
use crate::host::{Host, Run};
use crate::observation::telemetry::{EXPORT_PREFIX, Instrumentation};
use crate::ownership::checkout;
use crate::plan::local_resources;
use crate::requests::access::Exec;
use crate::requests::{self, Streams, defined};
use crate::{Cancel, DeploymentError};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl requests::Command for Exec {
    const NAME: &'static str = "exec";
    const ABOUT: &'static str = "Run a local command with the app's settings and service connections";

    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (command, mut session) = Box::pin(prepare(run, definition.document(), self.app.name(), &self.command, host)).await?;
            let interrupted = async {
                match select(pin!(session.wait()), pin!(lifetime.cancelled())).await {
                    Either::Left((failure, _)) => failure,
                    Either::Right((cancel, _)) => lifetime.ended(cancel),
                }
            };
            let ended = Box::pin(pty::run(command, interrupted)).await;
            session.finish(ended.map_err(DeploymentError::from).flatten()).await
        })
        .await
    }

    async fn capture(self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<Output<Cancel>, DeploymentError> {
        Box::pin(defined(lifetime, host, async |run, definition| {
            let (mut command, mut session) = Box::pin(prepare(run, definition.document(), self.app.name(), &self.command, host)).await?;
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
            let captured = Box::pin(Group::capture(&mut command, self.stdin.as_deref().map(str::as_bytes), (stdout, stderr), Stop::within().into(), interrupted)).await;
            session.finish(DeploymentError::cleaned(captured.map_err(not_run), lost.map_or(Ok(()), Err))).await
        }))
        .await
    }
}

fn not_run(source: io::Error) -> DeploymentError { DeploymentError::from(source).during("run the command") }

async fn prepare(run: &Run, document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<(Command, Session), DeploymentError> {
    let (program, arguments) = command.split_first().ok_or_else(|| not_run(ErrorKind::InvalidInput.into()))?;
    let app = document.apps.iter().find(|held| held.id.name() == app).ok_or_else(|| DeploymentError::Undeclared {
        kind: Kind::App,
        name: app.clone(),
        held: document.apps.iter().map(|held| held.id.name().clone()).collect(),
    })?;
    let settings = crate::application::configuration::inherited(app)?;
    let recorded = crate::state::local(host, &checkout(&document.backend, &host.root), document).await?;
    let declared = local_resources(document, &recorded.native())?;
    let dependencies = declared.dependencies(document);
    let addresses = dependencies.needed(&app.id);
    let instances = &declared.instances;
    let needed = instances.iter().filter(|instance| addresses.contains(&instance.address())).cloned().collect::<Vec<_>>();
    run.bounded(async || crate::configuration::write_bounded(&document.backend, [app], host, run.parallel).await).await?;
    let resources = Resources { instances: needed, containers: Vec::new(), daemons: Vec::new() };
    let mut session = Box::pin(LocalEnvironment::new(document, host, resources, Lifetime::Command, run.parallel).start(run)).await?;
    if let Err(unready) = DeploymentError::all(core::mem::take(&mut session.outcome.failures)) {
        return session.finish(Err(unready)).await;
    }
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
