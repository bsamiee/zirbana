use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::{env, process};

use async_trait::async_trait;
use itertools::Itertools;
use secrecy::ExposeSecret;
use tokio::process::Command;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Kind, LOCAL};
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::resources::Resources;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::ServiceIdentity;
use zirbana_terminal::process::{ExitStatus, Group};

use crate::accounts::credentials::is_app_variable;
use crate::application::container::listening;
use crate::development::{Lifetime, LocalEnvironment, Session};
use crate::host::{Host, Run};
use crate::observation::{EXPORT_PREFIX, destinations, identity, instrumentation};
use crate::plan::local_resources;
use crate::requests::access::Exec;
use crate::requests::{self, Streams, defined};
use crate::state::ClaimStore;
use crate::{Cancel, DeploymentError};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl requests::Command for Exec {
    async fn attach(self, lifetime: &Run, host: &Host) -> Result<ExitStatus, DeploymentError> {
        defined(lifetime, host, async |run, definition| {
            let (command, mut session) = Box::pin(prepare(run, definition.document(), self.app.name(), &self.command, host)).await?;
            let open = lifetime.unlimited();
            let interrupted = async {
                tokio::select! {
                    failure = session.wait(&host.home) => failure,
                    cancel = open.cancelled() => open.ended(cancel),
                }
            };
            let ended = Box::pin(zirbana_terminal::process::run(command, <Stop>::GRACE, interrupted)).await;
            session.finish(ended.map_err(DeploymentError::from).flatten()).await
        })
        .await
    }

    async fn capture(self, lifetime: &Run, host: &Host, Streams { stdout, stderr }: Streams<'_>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        Box::pin(defined(lifetime, host, async |run, definition| {
            let (mut command, mut session) = Box::pin(prepare(run, definition.document(), self.app.name(), &self.command, host)).await?;
            let mut lost = None;
            let interrupted = async {
                tokio::select! {
                    failure = session.wait(&host.home) => {
                        lost = Some(failure);
                        Cancel::Requested
                    }
                    cancel = run.interrupted() => cancel,
                }
            };
            let captured = Box::pin(Group::capture(&mut command, self.stdin.as_deref().map(str::as_bytes), (stdout, stderr), <Stop>::GRACE, interrupted)).await;
            let captured = captured.map_err(|source| DeploymentError::from(source).during("run the command"));
            session.finish(DeploymentError::cleaned(captured, lost.map_or(Ok(()), Err))).await
        }))
        .await
    }
}

async fn prepare(run: &Run, document: &Document, app: &Name, command: &[OsString], host: &Host) -> Result<(Command, Session), DeploymentError> {
    let (program, arguments) = command.split_first().ok_or_else(|| DeploymentError::Destination { name: app.to_string(), reason: "state the command to run in it".to_owned() })?;
    let app = document.app(app).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::App, name: app.clone(), held: document.apps.iter().map(|held| held.id.name().clone()).collect() })?;
    let settings = crate::application::configuration::inherited(app)?;
    let recorded = ClaimStore::local(document, host).read(&literal!(Name, LOCAL)).await?;
    let declared = local_resources(document, &recorded.native())?;
    let dependencies = declared.dependencies(document);
    let addresses = dependencies.needed(&app.id);
    let instances = &declared.instances;
    let needed = instances.iter().filter(|instance| addresses.contains(&instance.address())).cloned().collect::<Vec<_>>();
    run.bounded(async || crate::configuration::write(document, [app], host, run.parallel).await).await?;
    let resources = Resources { instances: needed, containers: Vec::new(), daemons: Vec::new() };
    let mut session = Box::pin(LocalEnvironment::new(document, host, recorded, resources, Lifetime::Command, run.parallel).start(run)).await?;
    let started = DeploymentError::all(core::mem::take(&mut session.outcome.failures));
    let connected = started.and_then(|()| {
        let shares = Bindings::new(instances).connect(document, app, &crate::services::serving(&session.record.0), Access::Loopback, &BTreeMap::new())?;
        Ok((shares, destinations(document, None, |secret| env::var(secret.as_ref()).ok())?))
    });
    let (shares, telemetry) = match connected {
        Ok(connected) => connected,
        Err(error) => return session.finish(Err(error)).await,
    };
    let identity = ServiceIdentity { instance: Some(format!("{}.{}", app.id.name(), process::id())), ..identity(document, None, app) };
    let folder = app.source.folder().map_or_else(|| host.root.clone(), |folder| host.root.join(&*folder).components().collect());
    let mut spawned = Command::new(program);
    let exports = |name: &OsStr| name.as_encoded_bytes().starts_with(EXPORT_PREFIX.as_bytes());
    env::vars_os().map(|(name, _)| name).filter(|name| is_app_variable(name) || exports(name)).for_each(|name| {
        spawned.env_remove(name);
    });
    spawned
        .args(arguments)
        .current_dir(&folder)
        .env("PWD", &folder)
        .env("PATH", &host.path)
        .envs(instrumentation(&identity, None, &telemetry, &app.source).into_iter().filter(|(name, _)| exports(name.as_ref()) || env::var_os(name).is_none()))
        .envs(app.processes().filter_map(|(_, process)| app.serving_port(process)).exactly_one().map(listening))
        .envs(settings.iter().map(|(name, value)| (name.as_ref(), value)))
        .envs(shares.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())));
    Ok((spawned, session))
}
