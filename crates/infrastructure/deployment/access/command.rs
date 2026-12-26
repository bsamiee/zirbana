use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};

use async_trait::async_trait;
use futures::FutureExt;
use itertools::Itertools;
use secrecy::ExposeSecret;
use tokio::process::Command;
use zirbana::errors::{Site, Subject};
use zirbana::literal;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, LOCAL};
use zirbana::resource::Request;
use zirbana_placement::resources::Resources;
use zirbana_service_manager::supervision::Stop;
use zirbana_telemetry::ServiceIdentity;
use zirbana_terminal::process::{self, ExitStatus, Group};

use crate::accounts::Secrets;
use crate::accounts::credentials::{Secret, is_app_variable};
use crate::accounts::requirements::unheld;
use crate::application::container::listening;
use crate::development::{Lifetime, LocalEnvironment, Session};
use crate::host::{Host, Run};
use crate::observation::{EXPORT_PREFIX, destinations, identity, instrumentation};
use crate::plan::local_resources;
use crate::requests::access::Exec;
use crate::requests::{self, Streams, defined};
use crate::state::ClaimStore;
use crate::values::{self, LocalValues, Values};
use crate::{Cancel, DeploymentError};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl requests::Command for Exec {
    async fn execute(self, lifetime: &Run, host: &Host, streams: Option<Streams<'_>>) -> Result<Result<ExitStatus, Cancel>, DeploymentError> {
        Box::pin(defined(lifetime, host, async |run, definition| {
            let (mut command, mut session) = Box::pin(self.prepare(run, definition.document(), host)).await?;
            let stop = match streams {
                None => run.cancelled().left_future(),
                Some(_) => run.interrupted().right_future(),
            };
            let interrupted = async {
                tokio::select! {
                    failure = session.wait(&host.home) => failure,
                    cancel = stop => run.ended(cancel),
                }
            };
            let ended = match streams {
                None => Box::pin(process::run(command, <Stop>::GRACE, interrupted)).await.map_err(DeploymentError::from),
                Some(Streams { stdout, stderr }) => {
                    let captured = Box::pin(Group::capture(&mut command, self.stdin.as_deref().map(str::as_bytes), (stdout, stderr), <Stop>::GRACE, interrupted)).await;
                    captured.map_err(|source| DeploymentError::from(source).during("run the command"))
                }
            };
            DeploymentError::interrupted(session.finish(ended.flatten()).await)
        }))
        .await
    }
}

impl Exec {
    async fn prepare(&self, run: &Run, document: &Document, host: &Host) -> Result<(Command, Session), DeploymentError> {
        let app = self.app.name();
        let (program, arguments) = self.command.split_first().ok_or_else(|| DeploymentError::Destination { name: app.to_string(), reason: "state the command to run in it".to_owned() })?;
        let app = document.app(app).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::App, name: app.clone(), held: document.apps.iter().map(|held| held.id.name().clone()).collect() })?;
        let headers = document.telemetry.as_ref().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let owner = Address::from(&app.id);
        let secrets = app.env.values().flat_map(|value| values::secret_names(document, &owner, value));
        let inputs = secrets.map(|name| (Secret::Named(name), Subject::from(&app.id))).collect::<BTreeSet<_>>();
        let needs = headers || !inputs.is_empty() || app.secrets().next().is_some() || crate::configuration::discovery_secrets(app);
        let held = run.bounded(async || Secrets::application_if(document, None, host, needs).await.map_err(DeploymentError::from)).await?;
        let values = Values { document, environment: None, secrets: &held.names };
        let custom = app.env.iter().map(|(name, value)| (owner.clone(), name.as_ref(), value));
        let missing = unheld(inputs, |name| held.names.contains_key(name), false);
        let unpublished = app.resources.iter().filter_map(|(key, request)| match request {
            Request::Process(target) if !values.published(target) => Some(Site::from(&app.id).key("resources").key(key).refuse(format!("needs a fixed host port for `{target}`"))),
            _ => None,
        });
        let refused = values.unavailable(custom).into_iter().chain(unpublished).chain(missing.err().into_iter().flatten());
        DeploymentError::all(refused.map(DeploymentError::from))?;
        let settings = values.settings(app, |name| {
            held.names
                .get(name.as_ref())
                .map(|value| OsString::from(value.expose_secret()))
                .or_else(|| held.is_ambient().then(|| env::var_os(name.as_ref())).flatten().filter(|value| value.to_str().is_none()))
        })?;
        let telemetry = destinations(document, None, |name| values.secrets.get(name.as_ref()).map(|value| value.expose_secret().to_owned()))?;
        let recorded = ClaimStore::local(document, host).read(&literal!(Name, LOCAL)).await?;
        let declared = local_resources(document, &recorded.native())?;
        let dependencies = declared.dependencies(document);
        let addresses = dependencies.command_resources(app, &document.apps);
        let instances = &declared.instances;
        let needed = instances.iter().filter(|instance| addresses.contains(&instance.address())).cloned().collect::<Vec<_>>();
        run.bounded(async || crate::configuration::write_using(document, [app], host, run.parallel, &held).await).await?;
        let volumes = declared.volumes.iter().filter(|volume| addresses.contains(&Address::from(&volume.id))).cloned().collect();
        let resources = Resources { instances: needed, containers: Vec::new(), daemons: Vec::new(), volumes };
        let environment = LocalEnvironment::new(document, host, recorded, resources, Lifetime::Command, run.parallel, held);
        let mut session = Box::pin(environment.start(run)).await?;
        let started = DeploymentError::all(core::mem::take(&mut session.outcome.failures));
        let connected = started.and_then(|()| {
            let bound = Values { document, environment: None, secrets: &environment.held.names };
            let local = LocalValues::new(bound, None, instances, &session.record.0);
            Ok((local.app(app)?, local.environment(&owner, &app.env)?))
        });
        let (shares, overrides) = match connected {
            Ok(connected) => connected,
            Err(error) => return session.finish(Err(error)).await,
        };
        let identity = ServiceIdentity { instance: Some(format!("{}.{}", app.id.name(), std::process::id())), ..identity(document, None, app) };
        let folder = app.source.folder().map_or_else(|| host.root.clone(), |folder| host.root.join(&*folder).components().collect());
        let mut spawned = Command::new(program);
        let exports = |name: &OsStr| name.as_encoded_bytes().starts_with(EXPORT_PREFIX.as_bytes());
        env::vars_os().map(|(name, _)| name).filter(|name| is_app_variable(name) || exports(name)).for_each(|name| {
            spawned.env_remove(name);
        });
        values::required(document, None).for_each(|(secret, _)| {
            secret.variables().for_each(|name| {
                spawned.env_remove(name.as_ref());
            })
        });
        let header_secrets = document.telemetry.iter().flat_map(|stated| stated.headers.values());
        let commands = document.apps.iter().flat_map(|stated| stated.env.values().flat_map(move |value| values::secret_names(document, &Address::from(&stated.id), value)));
        let builds = document.apps.iter().flat_map(|stated| stated.source.build_secrets());
        builds.chain(header_secrets).cloned().chain(commands).for_each(|name| {
            spawned.env_remove(name.as_ref());
        });
        spawned
            .args(arguments)
            .current_dir(&folder)
            .env("PWD", &folder)
            .env("PATH", &host.path)
            .envs(instrumentation(&identity, None, &telemetry, &app.source).into_iter().filter(|(name, _)| exports(name.as_ref()) || env::var_os(name).is_none()))
            .envs(app.processes().filter_map(|(_, process)| app.serving_port(process)).exactly_one().map(listening))
            .envs(shares.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())))
            .envs(settings.iter().map(|(name, value)| (name.as_ref(), value)))
            .envs(overrides.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())));
        match run.interrupted().now_or_never() {
            Some(cancel) => session.finish(Err(run.ended(cancel))).await,
            None => Ok((spawned, session)),
        }
    }
}
