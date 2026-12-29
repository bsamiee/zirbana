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
use zirbana::container;
use zirbana::literal;
use zirbana::local::Local;
use zirbana::names::{Key, Name, VariableName};
use zirbana::overrides::Override;
use zirbana::project::Document;
use zirbana::reference::{Address, Kind, LOCAL, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana_docker::containers::ports;
use zirbana_docker::{Daemon, Docker, Project};
use zirbana_leases::server::answer;
use zirbana_leases::{Broker, Client, Handle, Lease, LeaseError, Refusal};
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_reverse_proxy::tcp::Upstream;

use super::servers::Servers;
use super::{Isolation, LocalServices, Operation, ResourceRequest, ServerAction};
use crate::accounts::Secrets;
use crate::application::container::process_name;
use crate::definition::Definition;
use crate::definition::values::Reader;
use crate::development::addresses::{Addresses, Endpoint};
use crate::development::checkouts::Stack;
use crate::development::docker::LocalEngine;
use crate::development::environment::{self, LocalEnvironment, Reached, Scope};
use crate::development::sessions::{FIXTURES, LeaseAction, LeaseRequest, ResourceValues, SessionProcess};
use crate::host::ownership::NAMESPACE;
use crate::host::paths::EngineHome;
use crate::host::progress::Progress;
use crate::host::{Host, Run};
use crate::{DeploymentError, Exchange};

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
        let divided = stated.iter().tuple_windows().find(|((_, one), (_, other))| one != other);
        match (entries.is_empty(), repeated, divided) {
            (true, ..) => Err("`resources` is empty. Name each resource to lease".to_owned()),
            (false, Some(key), _) => Err(format!("`resources` names `{key}` twice")),
            (false, None, Some(((one, _), (other, _)))) => Err(format!("`{one}` and `{other}` come from definitions with different servers in `local`. Lease each in a fixture of its own")),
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

struct RunningApp {
    docker: Docker,
    project: Project,
    addresses: Arc<Addresses>,
    processes: BTreeMap<Name, Option<NonZero<u16>>>,
}

impl RunningApp {
    async fn operate(&self, app: &Name, process: &Name, operation: Operation) -> Result<(), DeploymentError> {
        let port = self.processes.get(process).ok_or_else(|| DeploymentError::Reported(format!("`{app}` has no process `{process}` that runs on")))?;
        let started = operation.perform(&self.docker, &self.project, &process_name(&self.project, app, process, None)).await?;
        let serving = started.as_ref().zip(*port).and_then(|(started, port)| ports::endpoint(started, port, IpAddr::is_loopback));
        self.addresses.direct(&Address::from(Segment::App(app.clone())).child(Segment::Process(process.clone())), serving.map_or(Upstream::Gone, Upstream::At)).await
    }
}

// --- [HOLDER]

struct Held {
    client: Client<UnixStream>,
    handle: Handle,
    app: Name,
    running: Option<RunningApp>,
}

struct Runtime<'host> {
    process: SessionProcess<'host>,
    docker: Docker,
    daemon: Daemon,
    network: String,
}

impl Runtime<'_> {
    async fn acquire(&self, request: ResourceRequest) -> Result<(Client<UnixStream>, Lease<ResourceValues>), DeploymentError> {
        let mut client = self.process.client().await?;
        let lease = client.acquire(&LeaseRequest::Fixture(request)).await;
        lease.map(|lease| (client, lease)).map_err(|source| DeploymentError::Session { exchange: Exchange::Fixture, source })
    }
}

struct Holder<'host> {
    run: Run,
    host: &'host Host,
    runtime: OnceCell<Runtime<'host>>,
    holding: UnboundedSender<Client<UnixStream>>,
}

impl<'host> Holder<'host> {
    async fn runtime(&self, run: &Run) -> Result<&Runtime<'host>, DeploymentError> {
        let starting = async || {
            let (home, engine) = (&self.host.home, &self.host.engine);
            let (docker, daemon) = LocalEngine::find(EngineHome::User(home))?.start(run, None).await?;
            let process = SessionProcess::observed(home, engine, &docker, &daemon)?;
            drop(self.holding.send(process.hold(FIXTURES).await?));
            let network = Servers::new(&docker, EngineHome::User(home), process.owner(FIXTURES)).project.network().name;
            Ok(Runtime { process, docker, daemon, network })
        };
        self.runtime.get_or_try_init(starting).await
    }

    async fn resources(&self, run: &Run, resources: BTreeMap<Key, Request>, local: LocalServices, instance: Isolation) -> Result<(Held, FixtureValues), DeploymentError> {
        let app = literal!(Name, "fixture");
        let request = ResourceRequest::new(self.host.root.clone(), BTreeMap::from([(app.clone(), resources)]), instance, local)?;
        let (client, Lease { handle, values: ResourceValues { connections, .. } }) = self.runtime(run).await?.acquire(request.clone()).await?;
        let variables = request.document()?.apps.iter().flat_map(|leased| connections.variables(leased)).collect();
        let resources = connections.app(&app).map(|(key, connection)| (key.clone(), connection.loopback.clone())).collect();
        Ok((Held { client, handle, app, running: None }, FixtureValues { resources, processes: BTreeMap::new(), variables }))
    }

    async fn app(&self, run: &Run, app: Name, instance: Isolation) -> Result<(Held, FixtureValues), DeploymentError> {
        let definition = Definition::load(run, self.host).await?;
        let stated = definition.document();
        let overrides = stated.local.overrides.iter().map(|row| Override { resources: BTreeMap::new(), ..row.clone() }).collect();
        let document = Document { local: Local { overrides, ..stated.local.clone() }, ..stated.clone() };
        Box::pin(self.started(&run.within(document.timeout), &document, app, instance)).await.map_err(|failure| definition.with_source(failure))
    }

    async fn started(&self, run: &Run, document: &Document, app: Name, instance: Isolation) -> Result<(Held, FixtureValues), DeploymentError> {
        let declared =
            document.app(&app).ok_or_else(|| DeploymentError::Undeclared { kind: Kind::App, name: app.clone(), held: document.apps.iter().map(|known| known.id.name().clone()).collect() })?;
        let local = LocalServices { self_hosted: document.local.self_hosted.clone(), postgres: document.local.postgres.clone() };
        let request = ResourceRequest::new(self.host.root.clone(), BTreeMap::new(), instance, local)?;
        let runtime = run.bounded(async || self.runtime(run).await).await?;
        let Runtime { process, docker, daemon, network } = runtime;
        let name = format!("{}.{LOCAL}-{}", document.backend, request.name);
        let owner = process.owner(&name);
        let project = Project { external_network: Some(network.clone()), ..Project::new(NAMESPACE, name.clone()).owned_by(owner.clone()) };

        let scope = Scope::Session(Some(BTreeSet::from([Target::Component(Address::from(&declared.id))])));
        let environment = run.bounded(async || LocalEnvironment::of(document, self.host, Stack::temporary(document, project.clone()), scope, None, run.parallel).await).await?;
        let Resources { containers, daemons, volumes, .. } = &environment.selected.resources;
        let supervised = containers.iter().filter(|container| container.run == container::Run::Manual || matches!(container.lifetime, container::Lifetime::Expiring { .. }));
        let supervised = supervised.map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let lasting = supervised.chain(volumes.iter().map(|volume| Address::from(&volume.id)));
        let refused =
            lasting.map(|address| DeploymentError::Resource { address: Box::new(address), reason: "outlasts a lease, so no leased app can use it. Lease the resources of the app alone".to_owned() });
        DeploymentError::all(refused)?;
        let selected = environment.selected.processes.iter().map(|selected| selected.process.app.name()).collect::<BTreeSet<_>>();
        let programs = environment.values().programs().filter(|program| environment.selected.dependencies.declares(program.owner()));
        let read = programs.flat_map(|program| program.connections().map(|(app, key)| (app.id.name(), key)).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
        let apps = requests(document, |app, key| selected.contains(app) || read.contains(&(app, key)));
        let request = ResourceRequest { session: Some(name), apps, ..request };
        let (mut client, Lease { handle, values: ResourceValues { connections, session } }) = run.bounded(async || runtime.acquire(request).await).await?;

        let resources = connections.app(&app).map(|(key, connection)| (key.clone(), connection.loopback.clone())).collect();
        let starting = async {
            let addresses = Addresses::new(project.clone(), process.client().await?);
            let reached = Reached { docker: docker.clone(), daemon: daemon.clone(), owner: Some(owner) };
            let lease = environment::Lease::new(pending(), reached, addresses, session.ok_or(DeploymentError::Unresolved("the session of a leased app"))?);
            let environment = LocalEnvironment { connections: Some(connections), ..environment };
            let attempt = Box::pin(environment.start(run, Some(lease))).await?;
            DeploymentError::all(attempt.outcome.failures)?;
            let variables = environment.suppliers(Reader::Program, &attempt.state).app(declared)?;
            let variables = variables.into_iter().map(|(name, value)| (name, value.expose_secret().to_owned())).collect();
            let held = attempt.lease.ok_or(DeploymentError::Unresolved("the addresses of a leased app"))?;
            Ok::<_, DeploymentError>((attempt.endpoints, held.addresses, variables))
        };
        match starting.await {
            Ok((endpoints, addresses, variables)) => {
                let running = declared.processes().filter(|(_, process)| !process.run.is_task()).map(|(name, process)| (name.clone(), declared.serving_port(process))).collect::<BTreeMap<_, _>>();
                let address = |process: &Name| Address::from(&declared.id).child(Segment::Process(process.clone()));
                let processes = running.keys().map(|process| (process.clone(), endpoints.get(&address(process)).map_or_default(served))).collect();
                Ok((Held { client, handle, app, running: Some(RunningApp { docker: docker.clone(), project, addresses, processes: running }) }, FixtureValues { resources, processes, variables }))
            }
            Err(failure) => {
                let released = client.release(handle).await.map_err(|source| DeploymentError::Session { exchange: Exchange::Fixture, source });
                DeploymentError::cleaned(Err(failure), released)
            }
        }
    }
}

impl Broker for Holder<'_> {
    type Request = FixtureRequest;
    type Resource = Held;
    type Values = FixtureValues;
    type Action = FixtureAction;
    type Status = ();
    type Error = Refusal;

    async fn acquire(&self, FixtureRequest { subject, instance }: FixtureRequest, departed: impl Future<Output = ()>) -> Result<(Held, FixtureValues), Refusal> {
        let cancellation = CancellationToken::new();
        let run = self.run.renewed().with_cancellation(cancellation.clone());
        let leasing = async {
            match subject {
                Subject::App(app) => Secrets::fresh(Box::pin(self.app(&run, app, instance))).await,
                Subject::Resources(resources, local) => run.bounded(async || self.resources(&run, resources, local, instance).await).await,
            }
        };
        let withdrawing = async {
            departed.await;
            cancellation.cancel();
            pending().await
        };
        tokio::select! {
            leased = leasing => leased.map_err(refusal),
            never = withdrawing => never,
        }
    }

    async fn perform(&self, Held { client, handle, app, running }: &mut Held, FixtureAction { part, operation }: FixtureAction) -> Result<(), Refusal> {
        match (part, running) {
            (Part::Resource(resource), _) => Ok(client.perform(*handle, &LeaseAction::Server(ServerAction { app: app.clone(), resource, operation })).await?),
            (Part::Process(process), Some(running)) => running.operate(app, &process, operation).await.map_err(refusal),
            (Part::Process(process), None) => Err(refusal(DeploymentError::Reported(format!("this fixture runs no process `{process}`. Lease its app")))),
        }
    }

    async fn release(&self, Held { client, handle, .. }: &mut Held) -> Result<(), Refusal> { Ok(client.release(*handle).await?) }

    fn status(&self) {}
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn requests(document: &Document, is_needed: impl Fn(&Name, &Key) -> bool) -> BTreeMap<Name, BTreeMap<Key, Request>> {
    let leased = document.apps.iter().map(|app| {
        let resources = app.resources.iter().filter(|(key, request)| !matches!(request, Request::Process(_)) && is_needed(app.id.name(), key));
        let resources = resources.map(|(key, request)| (key.clone(), app.fixture(request)));
        (app.id.name().clone(), resources.collect())
    });
    leased.collect()
}

fn served(Endpoint { url, host, .. }: &Endpoint) -> BTreeMap<Property, String> {
    let (ip, port, own) = (host.ip().to_string(), host.port().to_string(), format!("http://{host}/"));
    BTreeMap::from([(Property::Host, ip), (Property::Port, port), (Property::Url, own), (Property::PublicUrl, url.to_string())])
}

fn refusal(error: DeploymentError) -> Refusal {
    match error {
        DeploymentError::Session { exchange: Exchange::Fixture, source } => source.into(),
        error => Refusal::internal(error),
    }
}

pub async fn serve(run: &Run, host: &Host, stream: impl AsyncRead + AsyncWrite) -> Result<(), DeploymentError> {
    let run = run.watched(|event| {
        if let Progress::Activity { activity: Some(activity), .. } = event {
            tracing::warn!("a fixture waits: {activity}");
        }
    });
    let ((holding, mut held), mut lost) = (unbounded_channel::<Client<UnixStream>>(), None);
    let closed = async {
        lost = Some(held.recv().await?.closed().await);
        Some(())
    };
    let (served, unreleased) = answer(stream, &Holder { run, host, runtime: OnceCell::new(), holding }, closed).await;
    let served = served.err().into_iter().chain(unreleased.into_iter().map(LeaseError::Refused)).map(|source| DeploymentError::Session { exchange: Exchange::Fixture, source });
    match lost {
        Some(source) => Err(DeploymentError::Session { exchange: Exchange::Hold, source }),
        None => DeploymentError::all(served),
    }
}
