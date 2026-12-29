use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bollard::models::ContainerInspectResponse;
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_with::{DisplayFromStr, serde_as};
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::app::source::{Image, Source};
use zirbana::errors::grouped;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::literal;
use zirbana::local::Local;
use zirbana::names::{Key, Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, ResourceOptions};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::{Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana::values::{SettingValue, View};
use zirbana_docker::projects::Owner;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::Cache;
use zirbana_jobs::postgres::RunningRelay;
use zirbana_leases::{LeaseError, Member, Pool};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Access, Binding, Bindings};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::read;
use zirbana_postgres::statements::{Descriptions, describe_named};
use zirbana_state::records::Fingerprint;

use self::servers::{Servers, answers, place, proxy};
use crate::definition::Language;
use crate::definition::target::local_resources;
use crate::development::checkouts::{records, registered};
use crate::development::docker::LocalEngine;
use crate::development::sessions::SessionProcess;
use crate::host::Host;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::services::postgres::queues::relays::{Relays, finish};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::{issued, serving};
use crate::state::record::Record;
use crate::{DeploymentError, Exchange};

// --- [MODULES] -------------------------------------------------------------------------

pub mod holder;
mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LocalServices {
    pub self_hosted: Vec<SelfHostedService>,
    pub postgres: BTreeMap<String, SettingValue>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceRequest {
    pub(super) name: Name,
    pub(super) directory: PathBuf,
    pub(super) session: Option<String>,
    pub(super) apps: BTreeMap<Name, BTreeMap<Key, Request>>,
    pub(super) instance: Isolation,
    pub(super) local: LocalServices,
}

impl ResourceRequest {
    pub(super) fn new(directory: PathBuf, apps: BTreeMap<Name, BTreeMap<Key, Request>>, instance: Isolation, local: LocalServices) -> Result<Self, DeploymentError> {
        let name = Name::try_new(format!("f{:08x}", UnwrapErr(SysRng).random::<u32>()))?;
        Ok(Self { name, directory, session: None, apps, instance, local })
    }

    fn document(&self) -> Result<Document, DeploymentError> {
        let requests = || self.apps.values().flat_map(BTreeMap::values);
        let sent = requests().filter_map(|request| request.try_as_queue_ref()?.name.clone()).collect::<BTreeSet<_>>();
        let paired = &sent & &requests().filter_map(|request| Some(request.try_as_receive_ref()?.queue.name.clone())).collect::<BTreeSet<_>>();
        let source = Source::Image(Image { reference: ServiceEngine::Postgres.image().clone() });
        let apps = self.apps.iter().map(|(name, resources)| Ok::<_, DeploymentError>(App { id: Id::try_from(name.clone())?, source: source.clone(), resources: isolated(resources, &paired), .. }));
        let LocalServices { self_hosted, postgres } = self.local.clone();
        let document = Document { local: Local { self_hosted, postgres, .. }, apps: apps.collect::<Result<_, _>>()?, ..Document::new(self.name.clone()) };
        Ok(document.compile()?.into_document())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    Own,
}

// --- [CONNECTIONS]

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct Connection {
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub(crate) loopback: BTreeMap<Property, String>,
    #[serde_as(as = "BTreeMap<DisplayFromStr, _>")]
    pub(crate) network: BTreeMap<Property, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct Connections(BTreeMap<Name, BTreeMap<Key, Connection>>);

impl Connections {
    pub(crate) fn app(&self, app: &Name) -> impl Iterator<Item = (&Key, &Connection)> { self.0.get(app).into_iter().flatten() }

    pub(crate) fn get(&self, app: &Name, key: &Key) -> Option<&Connection> { self.0.get(app)?.get(key) }

    fn variables(&self, app: &App) -> BTreeMap<VariableName, String> {
        let fields = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (key, field)));
        fields.filter_map(|(key, field)| Some((field.variable, self.get(app.id.name(), key)?.loopback.get(&field.property)?.clone()))).collect()
    }
}

// --- [SERVERS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Operation {
    Stop,
    Crash,
    Start,
}

impl Operation {
    pub(super) async fn perform(self, docker: &Docker, project: &Project, container: &str) -> Result<Option<ContainerInspectResponse>, DockerError> {
        match self {
            Self::Stop => docker.stop(container).await.map(|()| None),
            Self::Crash => docker.kill(container).await.map(|()| None),
            Self::Start => {
                docker.launch(container).await?;
                let started = docker.container(container).await?.ok_or_else(|| DockerError::Missing { subject: container.to_owned() })?;
                docker.wait_ready_as_recorded(project, &started).await.map(|()| Some(started))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ServerAction {
    pub app: Name,
    pub resource: Key,
    pub operation: Operation,
}

// --- [LEASES]

pub(super) struct Fixture<'pool, 'process> {
    servers: Vec<(Member<'pool, Servers<'process>>, Instance)>,
    homes: BTreeMap<(Name, Key), (Name, Connection)>,
    record: Record,
    relays: Vec<RunningRelay>,
}

pub(super) struct Fixtures<'process> {
    pub(super) servers: Pool<Servers<'process>>,
}

impl<'process> Fixtures<'process> {
    pub(super) fn new(docker: &'process Docker, home: &'process Path, owner: Owner, grace: Duration) -> Self { Self { servers: Pool::new(Servers::new(docker, EngineHome::User(home), owner), grace) } }

    pub(super) async fn lease(&self, request: &ResourceRequest, departed: impl Future<Output = ()>) -> Result<(Fixture<'_, 'process>, Connections), DeploymentError> {
        let ResourceRequest { name, directory, instance: isolation, .. } = request;
        let (document, isolation) = (request.document()?, *isolation);
        let requested =
            local_resources(&document, &NativeNames { prefix: Some(name.clone()), ..NativeNames::default() })?.instances.into_iter().filter(|instance| instance.category != ServiceKind::ReverseProxy);
        let instances = place(requested, &document.local, (isolation == Isolation::Own).then_some(name))?;
        let pool = self.servers.shared();
        let root = source_root(directory, pool.home).await?;
        let (inputs, unread) = SchemaInputs::capture(async |folder: &Path| read(&root.join(folder)).await.map(Arc::new), &instances, pool.bound, |_| true).await;
        DeploymentError::all(unread.into_iter().map(|(owner, failure)| failure.at(owner)))?;
        let joining = instances.iter().map(async |instance| self.servers.join(instance.name.clone(), async || pool.open(instance, isolation).await).await);
        let joined = tokio::select! {
            joined = join_all(joining) => joined,
            () = departed => return Err(DeploymentError::Session { exchange: Exchange::Fixture, source: LeaseError::Closed }),
        };
        let (servers, refused): (Vec<_>, Vec<_>) = joined.into_iter().partition_result();
        DeploymentError::all(refused)?;
        let network = pool.project.network();
        OptionFuture::from(servers.is_empty().then(|| pool.docker.ensure_network(&pool.project.namespace, network))).await.transpose()?;
        let started = Record { instances: servers.iter().flat_map(|server| server.record.instances.clone()).collect() };
        let record = issued(started, &instances)?;
        let mut fixture = Fixture { servers: iter::zip(servers, instances.iter().cloned()).collect(), homes: BTreeMap::new(), record, relays: Vec::new() };
        match self.fill(&mut fixture, &document, &instances, &inputs).await {
            Ok(connections) => Ok((fixture, connections)),
            Err(failure) => DeploymentError::cleaned(Err(failure), self.release(&mut fixture).await),
        }
    }

    async fn fill(&self, Fixture { homes, record, relays, .. }: &mut Fixture<'_, '_>, document: &Document, instances: &[Instance], inputs: &SchemaInputs) -> Result<Connections, DeploymentError> {
        let (view, bindings) = (View { document, environment: None }, Bindings::new(instances));
        let (pool, served) = (self.servers.shared(), serving(record));
        let granting = instances.iter().map(async |instance| Box::pin(pool.target(record.stored(instance.name())?).grant(instance, inputs, &bindings)).await);
        DeploymentError::all(join_all(granting).await.into_iter().filter_map(Result::err))?;
        *relays = Relays::new(instances).start(record)?;
        let connected = document.apps.iter().flat_map(|app| bindings.resolve(view, app).map(move |(key, connection, binding)| (app, key, connection, binding)));
        let connected = connected.map(|(app, key, connection, binding)| match binding? {
            Binding::Process(process) => Err(DeploymentError::Reported(format!("`{key}` is the address of `{process}`, which runs only in a fixture of its app"))),
            Binding::Endpoint(endpoint) => Err(DeploymentError::Reported(format!("`{key}` is bound to data of `{}`, which no test may change", endpoint.owner))),
            Binding::Granted(contract) => Err(DeploymentError::Reported(format!("`{key}` is bound to data of `{}`, which no test may change", contract.producer))),
            Binding::Service(bound) => {
                let (server, front) = (bound.instance.name(), proxy(bound.instance.name())?);
                let [loopback, network] = [Access::Loopback, Access::Bridge { proxy: Some(&front) }].map(|access| {
                    let fields = connection.fields.iter().filter_map(|field| {
                        let value = bindings.field(view, app, (key, field.property), &served, access, &BTreeMap::new()).map_err(DeploymentError::from).transpose()?;
                        Some(value.map(|value| (field.property, value.expose_secret().to_owned())))
                    });
                    fields.collect::<Result<BTreeMap<_, _>, DeploymentError>>()
                });
                Ok(((app.id.name().clone(), key.clone()), (server.clone(), Connection { loopback: loopback?, network: network? })))
            }
        });
        let connected = connected.collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
        homes.clone_from(&connected);
        Ok(Connections(grouped(connected.into_iter().map(|((app, key), (_, connection))| (app, [(key, connection)])))))
    }

    pub(super) async fn operate(&self, Fixture { servers, homes, .. }: &Fixture<'_, '_>, ServerAction { app, resource, operation }: ServerAction) -> Result<(), DeploymentError> {
        let Servers { docker, project, .. } = self.servers.shared();
        let unknown = || DeploymentError::Reported(format!("this fixture has no resource `{resource}`"));
        let (name, connection) = homes.get(&(app, resource.clone())).ok_or_else(unknown)?;
        let (server, _) = servers.iter().find(|(server, _)| server.key() == name).ok_or_else(unknown)?;
        match server.isolation {
            Isolation::Shared => Err(DeploymentError::Unsupported { target: name.clone(), reason: "other fixtures use this server too. Lease one with `instance` set to `own`".to_owned() }),
            Isolation::Own => {
                let started = operation.perform(docker, project, &server.container).await?;
                OptionFuture::from(started.map(|_| answers(&connection.loopback))).await.unwrap_or(Ok(()))
            }
        }
    }

    pub(super) async fn release(&self, Fixture { servers, record, relays, .. }: &mut Fixture<'_, 'process>) -> Result<(), DeploymentError> {
        let relayed = finish(mem::take(relays), Ok(())).await;
        let pool = self.servers.shared();
        let leaving = mem::take(servers).into_iter().map(async |(server, instance)| match server.isolation {
            Isolation::Own => server.leave().await.map_err(|failure| (None, failure)),
            Isolation::Shared => pool.withdraw(&server, record, &instance).await.map_err(|failure| (Some((server, instance)), failure)),
        });
        let (remaining, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().filter_map(Result::err).unzip();
        servers.extend(remaining.into_iter().flatten());
        DeploymentError::cleaned(relayed, DeploymentError::all(failures))
    }
}

// --- [DESCRIPTIONS]

enum Undescribed {
    Refused(Descriptions),
    Failed(DeploymentError),
}

impl<E> From<E> for Undescribed
where DeploymentError: From<E>
{
    fn from(error: E) -> Self { Self::Failed(error.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn isolated(resources: &BTreeMap<Key, Request>, paired: &BTreeSet<Name>) -> BTreeMap<Key, Request> {
    let leased = |database: Option<Key>| database.filter(|key| resources.contains_key(key));
    let own = resources.iter().map(|(key, request)| {
        let own = match request.clone().managed(ResourceOptions { .. }) {
            Request::Queue(queue) => Queue { name: queue.name.filter(|name| paired.contains(name)), database: leased(queue.database), ..queue }.into(),
            Request::Receive(Receive { queue: Received { name, retention, message, .. }, database }) if !paired.contains(&name) => Queue { retention, message, database: leased(database), .. }.into(),
            Request::Receive(receive) => Receive { database: leased(receive.database.clone()), ..receive }.into(),
            Request::Stream(stream) => Stream { database: leased(stream.database.clone()), ..stream }.into(),
            other @ (Request::Bucket(_) | Request::Postgres(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_)) => other,
        };
        (key.clone(), own)
    });
    own.collect()
}

async fn source_root(directory: &Path, home: EngineHome<'_>) -> Result<PathBuf, DeploymentError> {
    let (working, definition) = Language::project_at(directory).await?;
    let None = definition else { return Ok(working) };
    let listed = records(home).await?;
    let projects = listed.iter().filter_map(|records| records.file_name()?.to_str()).filter(|project| !project.starts_with('.'));
    let candidates = working.ancestors().flat_map(|ancestor| {
        let digest = path_digest(ancestor);
        projects.clone().filter(move |project| project.ends_with(&digest)).map(move |project| (ancestor, project))
    });
    let folders = stream::iter(candidates).filter_map(async |(ancestor, project)| {
        let found = registered(home, project).await;
        found.map(|held| held.map(|checkout| checkout.folder).filter(|folder| *folder == *ancestor)).transpose()
    });
    let folder = pin!(folders).next().await.transpose()?;
    Ok(folder.map_or(working, PathBuf::from))
}

pub(crate) async fn describe(host: &Host, bound: NonZero<usize>, requests: Vec<(Address, Postgres, BTreeMap<String, String>)>) -> Result<Vec<Result<Descriptions, DeploymentError>>, DeploymentError> {
    let home = EngineHome::User(&host.home);
    let (readings, process) = (Cache::new(home.path(Location::Directory(Directory::Readings)), host.root.clone()), OnceCell::new());
    let connect = async || Ok::<_, DeploymentError>(SessionProcess::connect(&host.home, &host.engine, &LocalEngine::find(home)?.connect().await?).await?);
    let described = stream::iter(requests).map(async |(subject, postgres, statements)| {
        let reading = postgres.structure.as_ref().map(|structure| host.read_sql(&structure.folder));
        let files = OptionFuture::from(reading).await.transpose()?;
        let stated = Fingerprint::of(&(&host.engine.version, &postgres, files.as_deref(), &statements))?;
        let produce = async || {
            let process = process.get_or_init(connect).await.as_ref().map_err(|unopened| DeploymentError::Reported(Report::new(unopened).to_string()))?;
            let (app, key) = (literal!(Name, "queries"), literal!(Key, "described"));
            let resources = BTreeMap::from([(key.clone(), Request::Postgres(postgres.clone()))]);
            let request = ResourceRequest::new(host.root.clone(), BTreeMap::from([(app.clone(), resources)]), Isolation::Shared, LocalServices::default())?;
            let described = process.with_resources(request, async |connections| {
                let url = connections.get(&app, &key).and_then(|connection| connection.loopback.get(&Property::Url));
                let url = url.ok_or(DeploymentError::Unresolved("the address of the database that describes the queries"))?;
                Ok(describe_named(&url.parse().map_err(PostgresError::from)?, statements).await?)
            });
            let description = described.await?;
            match &*description.refusals {
                [] => Ok(serde_json::to_vec(&description.statements)?),
                [_, ..] => Err(Undescribed::Refused(description)),
            }
        };
        match readings.get_or_insert(&stated.to_string(), &Fingerprint::of(&subject)?.to_string(), produce).await {
            Ok(bytes) => Ok(Descriptions { statements: zirbana::decoding::read(&bytes)?, refusals: Vec::new() }),
            Err(Undescribed::Refused(description)) => Ok(description),
            Err(Undescribed::Failed(error)) => Err(error),
        }
    });
    let described = described.buffered(bound.get()).collect().await;
    process.into_inner().transpose().map(|_| described).map_err(|unopened| unopened.during("open a session for describing the queries"))
}
