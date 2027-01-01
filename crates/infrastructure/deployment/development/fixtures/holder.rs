use core::future::pending;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison};

use futures::FutureExt;
use itertools::Itertools;
use object_store::memory::InMemory;
use secrecy::ExposeSecret;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio::sync::{Mutex, OnceCell};
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::hosting::Instance;
use zirbana::literal;
use zirbana::local::Local;
use zirbana::names::{Key, Name, VariableName};
use zirbana::overrides::Override;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, LOCAL, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana_docker::{Daemon, Docker, Project, ProjectClient};
use zirbana_leases::server::{Broker, Resource, answer};
use zirbana_leases::{Held, LeaseError, Refusal};
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_reverse_proxy::tcp::Upstream;

use super::{Isolation, LeasedServers, LocalServices, Operation, ResourceRequest, random_name};
use crate::definition::target;
use crate::definition::values::{Issuer, Suppliers};
use crate::development::environment::{Lease, LocalEnvironment, Scope, Selection};
use crate::development::sessions::{self, SessionAction, SessionKey, SessionProcess};
use crate::development::values::{LocalValues, Reader};
use crate::host::docker::LocalEngine;
use crate::host::ownership::process_name;
use crate::host::paths::EngineHome;
use crate::host::progress::{Phase, Progress};
use crate::host::{Host, Run, boxed};
use crate::operator::Context;
use crate::state::ClaimStore;
use crate::state::checkouts::CheckoutDocker;
use crate::{DeploymentError, during};

// --- [VALUES] --------------------------------------------------------------------------

const LEASE: &str = "exchange a fixture with the session process";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROTOCOL]

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureRequest {
    app: Option<Name>,
    resources: Option<Vec<ResourceEntry>>,
    #[serde(default)]
    instance: Isolation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResourceEntry {
    key: Key,
    request: Request,
    local: Option<LocalServices>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct FixtureAction {
    #[serde(flatten)]
    part: Part,
    operation: Operation,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Part {
    Resource(Key),
    Process(Name),
}

#[serde_as]
#[derive(Debug, Serialize)]
struct FixtureValues {
    #[serde_as(as = "BTreeMap<_, BTreeMap<DisplayFromStr, _>>")]
    resources: BTreeMap<Key, BTreeMap<Property, String>>,
    #[serde_as(as = "BTreeMap<_, BTreeMap<DisplayFromStr, _>>")]
    processes: BTreeMap<Name, BTreeMap<Property, String>>,
    variables: BTreeMap<VariableName, String>,
}

impl FixtureValues {
    fn new(suppliers: &LocalValues<'_>, app: &App, processes: BTreeMap<Name, BTreeMap<Property, String>>) -> Result<Self, DeploymentError> {
        let resources = app.resources.keys().filter_map(|key| Some(suppliers.connection(app, key).transpose()?.map(|(_, connection)| (key.clone(), connection))));
        let variables = suppliers.connections(app)?.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned()));
        Ok(Self { resources: resources.collect::<Result<_, _>>()?, processes, variables: variables.collect() })
    }
}

// --- [BROKER]

struct Leased {
    held: Arc<Mutex<Held<UnixStream>>>,
    docker: ProjectClient,
    app: Id<{ Kind::App }>,
    processes: BTreeMap<Name, Option<NonZero<u16>>>,
}

impl Resource for Leased {
    type Action = FixtureAction;
    type Error = DeploymentError;

    async fn perform(&mut self, FixtureAction { part, operation }: FixtureAction) -> Result<(), DeploymentError> {
        let action = match part {
            Part::Resource(resource) => SessionAction::Operate { app: self.app.name().clone(), resource, operation },
            Part::Process(process) => {
                let port = *self.processes.get(&process).ok_or_else(|| DeploymentError::refused(&process, "this fixture keeps no such process running"))?;
                let process = ProcessReference { app: self.app.clone(), process };
                let started = operation.perform(&self.docker, &process_name(&self.docker.project, &process, None)).await?;
                let serving = started.zip(port).and_then(|(started, port)| started.endpoint(port, IpAddr::is_loopback));
                SessionAction::Lead(Address::from(&process), serving.map_or(Upstream::Gone, Upstream::At))
            }
        };
        Ok(self.held.lock().await.perform::<IgnoredAny>(&action).await.map(drop)?)
    }

    async fn release(&mut self) -> Result<(), DeploymentError> { self.held.lock().await.release().await.map_err(during(LEASE)) }
}

struct Runtime<'host> {
    process: SessionProcess<'host>,
    docker: Docker,
    daemon: Daemon,
}

struct Holder<'host> {
    run: Run,
    host: &'host Host,
    runtime: OnceCell<Runtime<'host>>,
    holding: UnboundedSender<Held<UnixStream>>,
}

impl<'host> Holder<'host> {
    async fn runtime(&self, run: &Run) -> Result<&Runtime<'host>, DeploymentError> {
        let starting = async || {
            let (docker, daemon) = LocalEngine::find(EngineHome::User(&self.host.home))?.start(run, None).await?;
            let process = SessionProcess::new(&self.host.home, &self.host.engine, CheckoutDocker::reached(&docker, daemon.id.clone())?)?;
            drop(self.holding.send(process.session(SessionKey::Fixtures).await?.0));
            Ok(Runtime { process, docker, daemon })
        };
        self.runtime.get_or_try_init(starting).await
    }

    async fn resources(&self, run: &Run, entries: Vec<ResourceEntry>, instance: Isolation) -> Result<(Leased, FixtureValues), DeploymentError> {
        let stated = entries.iter().filter_map(|entry| Some((&entry.key, entry.local.as_ref()?))).collect::<Vec<_>>();
        let repeated = entries.iter().map(|entry| &entry.key).duplicates().map(|key| DeploymentError::refused(key, "is leased twice in one fixture"));
        let divided = stated
            .array_windows()
            .filter(|[(_, one), (_, other)]| one != other)
            .map(|[(one, _), (other, _)]| DeploymentError::refused(other, format!("comes from a definition with other servers in `local` than `{one}`. Lease each in a fixture of its own")));
        DeploymentError::all(repeated.chain(divided))?;
        let local = stated.first().map_or_default(|(_, local)| (*local).clone());
        let (name, resources) = (literal!(Name, "fixture"), entries.into_iter().map(|entry| (entry.key, entry.request)).collect());
        let request = ResourceRequest::new(random_name()?, self.host.root.clone(), &BTreeMap::from([(name.clone(), resources)]), instance, local)?;
        let Runtime { process, docker, .. } = self.runtime(run).await?;
        let (held, (_, servers)) = process.lease::<(IgnoredAny, LeasedServers)>(SessionKey::Fixtures, Some(request), LEASE).await?;
        let (view, app) = (servers.view(), servers.document.apps.require(&name)?);
        let values = FixtureValues::new(&servers.values(&view), app, BTreeMap::new())?;
        let docker = docker.project(&process.project(&SessionKey::Fixtures), run.parallel);
        Ok((Leased { held: Arc::new(Mutex::new(held)), docker, app: app.id.clone(), processes: BTreeMap::new() }, values))
    }

    async fn app(&self, context: &Context<'_>, name: &Name, instance: Isolation) -> Result<(Leased, FixtureValues), DeploymentError> {
        let (app, document, run, name) = (context.require::<App>(name)?, &temporary(context.document), context.run, random_name()?);
        let Runtime { process, docker, daemon } = run.bounded(async || self.runtime(run).await).await?;

        let session = SessionKey::App(format!("{}.{LOCAL}-{name}", document.backend));
        let network = process.project(&SessionKey::Fixtures).network().name;
        let project = Project { external_network: Some(network), ..process.project(&session) };
        let docker = docker.project(&project, run.parallel);
        let store = ClaimStore::new(InMemory::new(), &document.backend, None);
        let context = Context::new(run, context.host, document).with_positions(context.positions).with_project(project, store);
        let scope = Scope::Session(Some(BTreeSet::from([Target::Component(Address::from(&app.id))])));
        let environment = LocalEnvironment::open(&context, scope).await?;
        let Resources { containers, volumes, .. } = &environment.selection.selected.resources;
        let supervised = containers.iter().filter(|container| container.run.is_task() || container.lifetime.is_some());
        let lasting = supervised.map(|container| Address::from(&container.id)).chain(volumes.iter().map(|volume| Address::from(&volume.id)));
        DeploymentError::all(lasting.map(|address| DeploymentError::refused(address, "it outlasts a lease, so no leased app can use it. Lease the resources of the app alone")))?;

        let owner = process.owner(session.name());
        let Environment { self_hosted, postgres, .. } = &document.local.environment;
        let local = LocalServices { self_hosted: self_hosted.clone(), postgres: postgres.clone() };
        let servers = ResourceRequest::new(name, context.host.root.clone(), &needed(&environment), instance, local)?;
        let (held, (session, LeasedServers { document: leased, instances, record })) = run.bounded(async || process.lease(session, Some(servers), LEASE).await).await?;
        let held = Arc::new(Mutex::new(held));
        let lease = Lease { docker: docker.clone(), daemon: daemon.clone(), owner, session, held: Arc::clone(&held), led: nonpoison::Mutex::default(), lost: pending().boxed().shared() };
        let continuous = app.processes().filter(|process| !process.run.is_task());
        let processes = continuous.map(|process| (process.name.clone(), process.serving_port())).collect::<BTreeMap<_, _>>();
        let starting = async {
            let apps = leased.apps.into_iter().filter_map(|leased| {
                let app = environment.document.apps.find(&leased.id)?;
                let called = app.resources.iter().filter(|(_, request)| matches!(request, Request::Process(_))).map(|(key, request)| (key.clone(), request.clone()));
                Some(App { resources: leased.resources.into_iter().chain(called).collect(), ..app.clone() })
            });
            let servers = LeasedServers { document: Document { apps: apps.collect(), ..leased }, instances, record };
            let mut selection = Selection::clone(&environment.selection);
            [&mut selection.declared, &mut selection.selected].into_iter().for_each(|intent| intent.resources.instances.clear());
            let environment = LocalEnvironment { selection: Arc::new(selection), connections: Some(Arc::new(servers)), lease: Some(Arc::new(lease)), ..environment };
            let attempt = Box::pin(environment.start()).await;
            let state = Arc::clone(&attempt.state);
            attempt.finish(Ok(())).await?;

            let suppliers = environment.suppliers(Reader::Program, &state);
            let running = processes.keys().map(|process| {
                let workload = Address::from(&ProcessReference { app: app.id.clone(), process: process.clone() });
                let served = [Property::Host, Property::Port, Property::Url, Property::Tls, Property::PublicUrl].into_iter().filter_map(|property| {
                    let value = suppliers.value(&Issuer::Workload(&workload), property).ok()??;
                    Some((property, value.expose_secret().to_owned()))
                });
                (process.clone(), served.collect())
            });
            FixtureValues::new(&suppliers, app, running.collect())
        };
        match starting.await {
            Ok(values) => Ok((Leased { held, docker, app: app.id.clone(), processes }, values)),
            Err(failure) => DeploymentError::cleaned(Err(failure), held.lock().await.release().await.map_err(during(LEASE))),
        }
    }
}

impl Broker for Holder<'_> {
    type Request = FixtureRequest;
    type Status = ();
    type Error = DeploymentError;

    async fn lend(
        &self,
        FixtureRequest { app, resources, instance }: FixtureRequest,
        departed: CancellationToken,
    ) -> Result<(impl Resource<Error = DeploymentError>, impl Serialize), DeploymentError> {
        let run = self.run.renewed().with_cancellation(departed);
        let leasing = async {
            match (app, resources) {
                (Some(app), None) => run.open(self.host, &target::Target::Local, async |context| Box::pin(self.app(context, &app, instance)).await).await,
                (None, Some(entries)) if !entries.is_empty() => run.bounded(async || self.resources(&run, entries, instance).await).await,
                _ => Err(DeploymentError::refused("fixture", "leases either an `app` or `resources`, and at least one of those")),
            }
        };
        boxed(|| leasing).await
    }

    fn status(&self) {}

    fn refusal(error: &DeploymentError) -> Refusal {
        match error.find() {
            Some(LeaseError::Refused(refusal)) => refusal.clone(),
            _ => sessions::refusal(error),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn serve(run: &Run, host: &Host, stream: impl AsyncRead + AsyncWrite) -> Result<(), DeploymentError> {
    let run = run.watched(|event| {
        if let Progress::Change { phase: Phase::Advanced { activity: Some(activity) }, .. } = event {
            tracing::warn!("a fixture waits: {activity}");
        }
    });
    let ((holding, mut held), mut lost) = (unbounded_channel::<Held<UnixStream>>(), None);
    let closed = async {
        lost = Some(held.recv().await?.closed().await);
        Some(())
    };
    let (served, unreleased) = answer(stream, &Holder { run, host, runtime: OnceCell::new(), holding }, closed).await;
    let served = served.err().map(during(LEASE)).into_iter().chain(unreleased.into_iter().map(|error| error.during(LEASE)));
    match lost {
        Some(source) => Err(DeploymentError::from(source).during("hold the session")),
        None => DeploymentError::all(served),
    }
}

fn temporary(document: &Document) -> Document {
    let local = &document.local.environment;
    let overrides = local.overrides.iter().map(|row| Override { resources: BTreeMap::new(), ..row.clone() }).collect();
    let instances = local.instances.iter().map(|instance| Instance { volume: None, ..instance.clone() }).collect();
    let apps = document.apps.iter().map(|app| {
        let processes = app.processes.iter().map(|(name, process)| (name.clone(), Process { develop: None, ..process.clone() })).collect();
        App { processes, ..app.clone() }
    });
    Document { local: Local { environment: Environment { instances, overrides, ..local.clone() }, ..document.local }, apps: apps.collect(), ..document.clone() }
}

fn needed(environment: &LocalEnvironment<'_>) -> BTreeMap<Name, BTreeMap<Key, Request>> {
    let Intent { processes, dependencies, .. } = &environment.selection.selected;
    let selected = processes.iter().map(|selected| selected.process.app.name()).collect::<BTreeSet<_>>();
    let programs = environment.values().programs().filter(|program| dependencies.declares(program.owner()));
    let read = programs.flat_map(|program| program.connections().map(|connection| (connection.app.id.name(), connection.key)).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    let needed = environment.document.apps.iter().map(|app| {
        let name = app.id.name();
        let resources = app.connections().filter(|connection| !matches!(connection.request, Request::Process(_)) && (selected.contains(name) || read.contains(&(name, connection.key))));
        (name.clone(), resources.map(|connection| (connection.key.clone(), connection.fixture())).collect())
    });
    needed.collect()
}
