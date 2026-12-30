use core::future::pending;
use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UnixStream;
use tokio::sync::OnceCell;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::container;
use zirbana::hosting::Instance;
use zirbana::literal;
use zirbana::local::Local;
use zirbana::names::{Key, Name, VariableName};
use zirbana::overrides::Override;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_leases::server::{Broker, Unreleased, answer};
use zirbana_leases::{Held, LeaseError, Refusal};
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_reverse_proxy::tcp::Upstream;

use super::{Isolation, LocalServices, Operation, ResourceRequest, ServerAction, servers};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::container::process_name;
use crate::continuity::refused;
use crate::definition::Definition;
use crate::definition::values::{Connections, Endpoint, Reader};
use crate::development::addresses::Addresses;
use crate::development::checkouts::Stack;
use crate::development::environment::{self, LocalEnvironment, Reached, Scope};
use crate::development::sessions::{self, FIXTURES, LeaseAction, LeaseRequest, ResourceValues, SessionProcess};
use crate::host::docker::LocalEngine;
use crate::host::ownership::NAMESPACE;
use crate::host::paths::EngineHome;
use crate::host::progress::Progress;
use crate::host::{Host, Run};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROTOCOL]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RequestFields")]
pub struct FixtureRequest {
    pub subject: Subject,
    pub instance: Isolation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Subject {
    App(Name),
    Resources(BTreeMap<Key, Request>, LocalServices),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestFields {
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

impl TryFrom<RequestFields> for FixtureRequest {
    type Error = String;

    fn try_from(RequestFields { app, resources, instance }: RequestFields) -> Result<Self, Self::Error> {
        let subject = match (app, resources) {
            (Some(app), None) => Subject::App(app),
            (None, Some(entries)) => Subject::try_from(entries)?,
            (Some(_), Some(_)) => return Err("a fixture leases an `app` or `resources`, not both".to_owned()),
            (None, None) => return Err("names neither an `app` nor `resources`".to_owned()),
        };
        Ok(Self { subject, instance })
    }
}

impl TryFrom<Vec<ResourceEntry>> for Subject {
    type Error = String;

    fn try_from(entries: Vec<ResourceEntry>) -> Result<Self, Self::Error> {
        let repeated = entries.iter().map(|entry| &entry.key).duplicates().next();
        let stated = entries.iter().filter_map(|entry| Some((&entry.key, entry.local.as_ref()?))).collect::<Vec<_>>();
        let divided = stated.array_windows().find(|[(_, one), (_, other)]| one != other);
        match (entries.is_empty(), repeated, divided) {
            (true, ..) => Err("`resources` is empty. Name each resource to lease".to_owned()),
            (false, Some(key), _) => Err(format!("`resources` names `{key}` twice")),
            (false, None, Some([(one, _), (other, _)])) => Err(format!("`{one}` and `{other}` come from definitions with different servers in `local`. Lease each in a fixture of its own")),
            (false, None, None) => {
                let local = stated.first().map_or_default(|(_, local)| (*local).clone());
                Ok(Self::Resources(entries.into_iter().map(|entry| (entry.key, entry.request)).collect(), local))
            }
        }
    }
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

// --- [APPS]

struct RunningProcess {
    workload: Address,
    container: String,
    port: Option<NonZero<u16>>,
}

struct RunningApp {
    docker: Docker,
    project: Project,
    addresses: Arc<Addresses>,
    processes: BTreeMap<Name, RunningProcess>,
}

impl RunningApp {
    async fn start(
        run: &Run,
        Runtime { process, docker, daemon }: &Runtime<'_>,
        environment: LocalEnvironment<'_>,
        app: &App,
        leased: ResourceValues,
    ) -> Result<(Self, FixtureValues), DeploymentError> {
        let ResourceValues { connections, session } = leased;
        let (project, resources) = (environment.stack.project.clone(), loopback(&connections, app.id.name()));
        let reached = Reached { docker: docker.clone(), daemon: daemon.clone(), owner: project.owner.clone() };
        let lease = environment::Lease::new(pending(), reached, Addresses::new(project.clone(), process.client().await?), session);
        let addresses = Arc::clone(&lease.addresses);
        let environment = LocalEnvironment { connections: Some(connections), ..environment };
        let attempt = Box::pin(environment.start(run, Some(lease))).await?;
        DeploymentError::all(attempt.outcome.into_errors())?;

        let variables = environment.suppliers(Reader::Program, &attempt.state).app(app)?;
        let running = app.processes().filter(|(_, declared)| !declared.run.is_task()).map(|(name, declared)| {
            let workload = Address::from(&app.id).child(Segment::Process(name.clone()));
            (name.clone(), RunningProcess { workload, container: process_name(&project, app.id.name(), name, None), port: app.serving_port(declared) })
        });
        let processes = running.collect::<BTreeMap<_, _>>();
        let values = FixtureValues {
            resources,
            processes: processes.iter().map(|(name, process)| (name.clone(), attempt.endpoints.get(&process.workload).map_or_default(served))).collect(),
            variables: variables.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect(),
        };
        Ok((Self { docker: docker.clone(), project, addresses, processes }, values))
    }

    async fn operate(&self, process: &Name, operation: Operation) -> Result<(), DeploymentError> {
        let RunningProcess { workload, container, port } = self.processes.get(process).ok_or_else(|| refused(process, "the leased app keeps no such process running"))?;
        let started = operation.perform(&self.docker, &self.project, container).await?;
        let serving = started.zip(*port).and_then(|(started, port)| started.endpoint(port, IpAddr::is_loopback));
        self.addresses.direct(workload, serving.map_or(Upstream::Gone, Upstream::At)).await
    }
}

// --- [HOLDER]

struct Leased {
    lease: Held<UnixStream>,
    app: Name,
    running: Option<RunningApp>,
}

struct Runtime<'host> {
    process: SessionProcess<'host>,
    docker: Docker,
    daemon: Daemon,
}

impl Runtime<'_> {
    async fn acquire(&self, request: ResourceRequest) -> Result<(Held<UnixStream>, ResourceValues), DeploymentError> {
        self.process.client().await?.lease(&LeaseRequest::Fixture(request)).await.map_err(failed)
    }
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
            let (home, engine) = (&self.host.home, &self.host.engine);
            let (docker, daemon) = LocalEngine::find(EngineHome::User(home))?.start(run, None).await?;
            let process = SessionProcess::observed(home, engine, &docker, &daemon)?;
            drop(self.holding.send(process.hold(FIXTURES).await?));
            Ok(Runtime { process, docker, daemon })
        };
        self.runtime.get_or_try_init(starting).await
    }

    async fn resources(&self, run: &Run, resources: BTreeMap<Key, Request>, local: LocalServices, instance: Isolation) -> Result<(Leased, FixtureValues), DeploymentError> {
        let app = literal!(Name, "fixture");
        let request = ResourceRequest::new(self.host.root.clone(), BTreeMap::from([(app.clone(), resources)]), instance, local)?;
        let declared = request.document()?;
        let (lease, ResourceValues { connections, .. }) = self.runtime(run).await?.acquire(request).await?;
        let variables = declared.apps.iter().flat_map(|leased| connections.variables(leased)).collect();
        let values = FixtureValues { resources: loopback(&connections, &app), processes: BTreeMap::new(), variables };
        Ok((Leased { lease, app, running: None }, values))
    }

    async fn app(&self, run: &Run, app: Name, instance: Isolation) -> Result<(Leased, FixtureValues), DeploymentError> {
        let definition = Definition::load(run, self.host).await?;
        let document = temporary(definition.document());
        Box::pin(self.started(&run.within(document.timeout), &document, app, instance)).await.map_err(|failure| definition.with_source(failure))
    }

    async fn started(&self, run: &Run, document: &Document, app: Name, instance: Isolation) -> Result<(Leased, FixtureValues), DeploymentError> {
        let declared =
            document.app(&app).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::App, name: app.clone(), held: document.apps.iter().map(|known| known.id.name().clone()).collect() })?;
        let local = LocalServices { self_hosted: document.local.self_hosted.clone(), postgres: document.local.postgres.clone() };
        let request = ResourceRequest::new(self.host.root.clone(), BTreeMap::new(), instance, local)?;
        let runtime = run.bounded(async || self.runtime(run).await).await?;

        let session = format!("{}.{LOCAL}-{}", document.backend, request.name);
        let network = servers::project(runtime.process.owner(FIXTURES)).network().name;
        let project = Project { external_network: Some(network), ..Project::new(NAMESPACE, session.clone()).owned_by(runtime.process.owner(&session)) };
        let scope = Scope::Session(Some(BTreeSet::from([Target::Component(Address::from(&declared.id))])));
        let environment = run.bounded(async || LocalEnvironment::of(document, self.host, Stack::temporary(document, project), scope, None, run.parallel).await).await?;
        DeploymentError::all(lasting(&environment).map(|address| refused(address, "it outlasts a lease, so no leased app can use it. Lease the resources of the app alone")))?;

        let request = ResourceRequest { session: Some(session), apps: needed(&environment), ..request };
        let (lease, leased) = run.bounded(async || runtime.acquire(request).await).await?;
        match RunningApp::start(run, runtime, environment, declared, leased).await {
            Ok((running, values)) => Ok((Leased { lease, app, running: Some(running) }, values)),
            Err(failure) => DeploymentError::cleaned(Err(failure), lease.release().await.map_err(failed)),
        }
    }
}

impl Broker for Holder<'_> {
    type Request = FixtureRequest;
    type Resource = Leased;
    type Values = FixtureValues;
    type Action = FixtureAction;
    type Status = ();
    type Error = Refusal;

    async fn acquire(&self, FixtureRequest { subject, instance }: FixtureRequest, departed: CancellationToken) -> Result<(Leased, FixtureValues), Refusal> {
        let run = self.run.renewed().with_cancellation(departed);
        let leased = match subject {
            Subject::App(app) => Secrets::fresh(Box::pin(self.app(&run, app, instance))).await,
            Subject::Resources(resources, local) => run.bounded(async || self.resources(&run, resources, local, instance).await).await,
        };
        leased.map_err(|error| refusal(&error))
    }

    async fn perform(&self, Leased { lease, app, running }: &mut Leased, FixtureAction { part, operation }: FixtureAction) -> Result<(), Refusal> {
        match (part, running) {
            (Part::Resource(resource), _) => Ok(lease.perform(&LeaseAction::Server(ServerAction { app: app.clone(), resource, operation })).await?),
            (Part::Process(process), Some(running)) => running.operate(&process, operation).await.map_err(|error| refusal(&error)),
            (Part::Process(process), None) => Err(refusal(&refused(process, "this fixture runs no process. Lease its app"))),
        }
    }

    async fn release(&self, Leased { lease, .. }: Leased) -> Result<(), Unreleased<Leased, Refusal>> { lease.release().await.map_err(|error| Unreleased { left: None, error: error.into() }) }

    fn status(&self) {}

    fn refusal(error: &Refusal) -> Refusal { error.clone() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn temporary(document: &Document) -> Document {
    let overrides = document.local.overrides.iter().map(|row| Override { resources: BTreeMap::new(), ..row.clone() }).collect();
    let instances = document.local.instances.iter().map(|instance| Instance { volume: None, ..instance.clone() }).collect();
    Document { local: Local { overrides, instances, ..document.local.clone() }, ..document.clone() }
}

fn lasting(environment: &LocalEnvironment<'_>) -> impl Iterator<Item = Address> {
    let Resources { containers, volumes, .. } = &environment.selected.resources;
    let supervised = containers.iter().filter(|container| container.run == container::Run::Manual || matches!(container.lifetime, container::Lifetime::Expiring { .. }));
    supervised.map(|container| Address::from(&container.id)).chain(volumes.iter().map(|volume| Address::from(&volume.id)))
}

fn needed(environment: &LocalEnvironment<'_>) -> BTreeMap<Name, BTreeMap<Key, Request>> {
    let selected = environment.selected.processes.iter().map(|selected| selected.process.app.name()).collect::<BTreeSet<_>>();
    let programs = environment.values().programs().filter(|program| environment.selected.dependencies.declares(program.owner()));
    let read = programs.flat_map(|program| program.connections().map(|(app, key)| (app.id.name(), key)).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    let needed = environment.document.apps.iter().map(|app| {
        let name = app.id.name();
        let resources = app.resources.iter().filter(|(key, request)| !matches!(request, Request::Process(_)) && (selected.contains(name) || read.contains(&(name, *key))));
        (name.clone(), resources.map(|(key, request)| (key.clone(), app.fixture(request))).collect())
    });
    needed.collect()
}

fn loopback(connections: &Connections, app: &Name) -> BTreeMap<Key, BTreeMap<Property, String>> { connections.app(app).map(|(key, connection)| (key.clone(), connection.loopback.clone())).collect() }

fn served(Endpoint { url, host, .. }: &Endpoint) -> BTreeMap<Property, String> {
    let (ip, port, own) = (host.ip().to_string(), host.port().to_string(), format!("http://{host}/"));
    BTreeMap::from([(Property::Host, ip), (Property::Port, port), (Property::Url, own), (Property::Tls, false.to_string()), (Property::PublicUrl, url.to_string())])
}

fn failed(source: LeaseError) -> DeploymentError { DeploymentError::from(source).during("exchange a fixture with the session process") }

fn refusal(error: &DeploymentError) -> Refusal {
    match error.find() {
        Some(LeaseError::Refused(refusal)) => refusal.clone(),
        _ => sessions::refusal(error),
    }
}

pub async fn serve(run: &Run, host: &Host, stream: impl AsyncRead + AsyncWrite) -> Result<(), DeploymentError> {
    let run = run.watched(|event| {
        if let Progress::Activity { activity: Some(activity), .. } = event {
            tracing::warn!("a fixture waits: {activity}");
        }
    });
    let ((holding, mut held), mut lost) = (unbounded_channel::<Held<UnixStream>>(), None);
    let closed = async {
        lost = Some(held.recv().await?.closed().await);
        Some(())
    };
    let (served, unreleased) = answer(stream, &Holder { run, host, runtime: OnceCell::new(), holding }, closed).await;
    let served = served.err().into_iter().chain(unreleased.into_iter().map(LeaseError::Refused)).map(failed);
    match lost {
        Some(source) => Err(DeploymentError::from(source).during("hold the session")),
        None => DeploymentError::all(served),
    }
}
