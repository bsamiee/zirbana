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
use crate::accounts::requirements::{application_names, unheld};
use crate::application::container::listening;
use crate::configuration::{discovery_secrets, write_using};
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
        defined(lifetime, host, async |run, definition| {
            let (program, configure, mut session) = Box::pin(self.prepare(run, definition.document(), host)).await?;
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
                None => Box::pin(process::run(program, configure, <Stop>::GRACE, interrupted)).await.map_err(DeploymentError::from),
                Some(Streams { stdout, stderr }) => {
                    let capture = Group::capture(program, configure, self.stdin.as_deref().map(str::as_bytes), (stdout, stderr), <Stop>::GRACE, interrupted);
                    Box::pin(capture).await.map_err(|source| DeploymentError::from(source).during("run the command"))
                }
            };
            DeploymentError::interrupted(session.finish(ended.flatten()).await)
        })
        .await
    }
}

impl Exec {
    async fn prepare<'command>(&'command self, run: &Run, document: &Document, host: &'command Host) -> Result<(&'command OsStr, impl FnOnce(&mut Command) + use<'command>, Session), DeploymentError> {
        let app = self.app.name();
        let (program, arguments) = self.command.split_first().ok_or_else(|| DeploymentError::Destination { name: app.to_string(), reason: "state the command to run in it".to_owned() })?;
        let app = document.app(app).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::App, name: app.clone(), held: document.apps.iter().map(|held| held.id.name().clone()).collect() })?;
        let headers = document.telemetry.as_ref().is_some_and(|telemetry| !telemetry.headers.is_empty());
        let owner = Address::from(&app.id);
        let inputs = app.env.values().flat_map(|value| values::secret_names(document, &owner, value)).collect::<BTreeSet<_>>();
        let needs = headers || !inputs.is_empty() || app.secrets().next().is_some() || discovery_secrets(app);
        let held = run.bounded(async || Secrets::application_if(document, None, host, needs).await.map_err(DeploymentError::from)).await?;
        let values = Values { document, environment: None, secrets: &held.names };
        let custom = app.env.iter().map(|(name, value)| (owner.clone(), name.as_ref(), value));
        let missing = unheld(inputs.into_iter().map(|name| (Secret::Named(name), Subject::from(&app.id))), |name| held.names.contains_key(name), false);
        let unpublished = app.resources.iter().filter_map(|(key, request)| match request {
            Request::Process(target) if !values.has_fixed_port(target) => Some(Site::from(&app.id).key("resources").key(key).refuse(format!("needs a fixed host port for `{target}`"))),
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

        // --- [DEPENDENCIES]

        let recorded = run.bounded(async || ClaimStore::local(document, host).read(&literal!(Name, LOCAL)).await.map_err(DeploymentError::from)).await?;
        let declared = local_resources(document, &recorded.native())?;
        let dependencies = declared.dependencies(document);
        let addresses = dependencies.command_resources(app, &document.apps);
        let resources = Resources {
            instances: declared.instances.iter().filter(|instance| addresses.contains(&instance.address())).cloned().collect(),
            volumes: declared.volumes.into_iter().filter(|volume| addresses.contains(&Address::from(&volume.id))).collect(),
            containers: Vec::new(),
            daemons: Vec::new(),
        };
        run.bounded(async || write_using(document, [app], host, run.parallel, &held).await).await?;
        let environment = LocalEnvironment::new(document, host, recorded, resources, Lifetime::Command, run.parallel, held);
        let mut session = Box::pin(environment.start(run)).await?;
        let connected = DeploymentError::all(core::mem::take(&mut session.outcome.failures)).and_then(|()| {
            let bound = Values { document, environment: None, secrets: &environment.held.names };
            let local = LocalValues::new(bound, None, &declared.instances, &session.record.0);
            Ok((local.app(app)?, local.environment(&owner, &app.env)?))
        });
        let (shares, overrides) = match connected {
            Ok(connected) => connected,
            Err(error) => return session.finish(Err(error)).await,
        };

        // --- [ENVIRONMENT]

        let identity = ServiceIdentity { instance: Some(format!("{}.{}", app.id.name(), std::process::id())), ..identity(document, None, app) };
        let folder = app.source.folder().map_or_else(|| host.root.clone(), |folder| host.root.join(&*folder).components().collect());
        let declared_inputs = application_names(document);
        let inherited = env::vars_os()
            .filter(move |(name, _)| !is_app_variable(name) && !name.as_encoded_bytes().starts_with(EXPORT_PREFIX.as_bytes()) && name.to_str().is_none_or(|key| !declared_inputs.contains(key)));
        let exporters = instrumentation(&identity, None, &telemetry, &app.source);
        let port = app.processes().filter_map(|(_, process)| app.serving_port(process)).exactly_one().ok().map(listening);
        let configure = move |command: &mut Command| {
            command
                .args(arguments)
                .current_dir(&folder)
                .env_clear()
                .envs(inherited)
                .env("PWD", &folder)
                .env("PATH", &host.path)
                .envs(exporters)
                .envs(port)
                .envs(shares.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())))
                .envs(settings.iter().map(|(name, value)| (name.as_ref(), value)))
                .envs(overrides.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())));
        };
        match run.interrupted().now_or_never() {
            Some(cancel) => session.finish(Err(run.ended(cancel))).await,
            None => Ok((program.as_os_str(), configure, session)),
        }
    }
}
