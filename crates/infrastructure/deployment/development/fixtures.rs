use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use sqlx::{ConnectOptions, postgres::PgConnectOptions};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::source::{Image, Source};
use zirbana::errors::grouped;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::literal;
use zirbana::local::Local;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, ResourceOptions};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana::resource::queue::{Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana::values::{SettingValue, View};
use zirbana_docker::containers::Container;
use zirbana_docker::{Docker, DockerError, Owner, Project};
use zirbana_filesystem::Cache;
use zirbana_jobs::postgres::RunningRelay;
use zirbana_leases::LeaseError;
use zirbana_leases::pool::{Member, Pool};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{self, Binding, Bindings};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_postgres::PostgresError;
use zirbana_postgres::schema::read;
use zirbana_postgres::statements::Descriptions;
use zirbana_reachability::paths;
use zirbana_state::records::Fingerprint;

use self::servers::{Servers, answers, place, proxy};
use crate::DeploymentError;
use crate::continuity::refused;
use crate::definition::Language;
use crate::definition::target::local_resources;
use crate::definition::values::{Connection, Connections};
use crate::development::sessions::SessionProcess;
use crate::host::Host;
use crate::host::docker::LocalEngine;
use crate::host::paths::{Directory, EngineHome, Location, path_digest};
use crate::services::postgres::queues::exchange::{MessageExchange, QueueTables};
use crate::services::postgres::queues::relays::{Relay, finish, loopback};
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::services::{issued, local_servers};
use crate::state::Snapshot;
use crate::state::checkouts::{folders, recorded};
use crate::state::record::Record;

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

    fn servers(&self, document: &Document) -> Result<Vec<Instance>, DeploymentError> {
        let requested = local_resources(document, &NativeNames { prefix: Some(self.name.clone()), ..NativeNames::default() })?.instances;
        let tenant = match self.instance {
            Isolation::Shared => None,
            Isolation::Own => Some(&self.name),
        };
        place(requested.into_iter().filter(|instance| instance.category != ServiceKind::ReverseProxy), &document.local, tenant)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Isolation {
    #[default]
    Shared,
    Own,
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
    pub(super) async fn perform(self, docker: &Docker, project: &Project, container: &str) -> Result<Option<Container>, DockerError> {
        match self {
            Self::Stop => docker.stop(container).await.map(|()| None),
            Self::Crash => docker.kill(container).await.map(|()| None),
            Self::Start => {
                let started = docker.relaunch(project, container).await?;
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
    isolation: Isolation,
    servers: BTreeMap<Name, (Member<'pool, Servers<'process>>, Instance)>,
    homes: BTreeMap<(Name, Key), (Name, Connection)>,
    record: Record,
    relays: Vec<RunningRelay>,
}

pub(super) struct Fixtures<'process> {
    pub(super) servers: Pool<Servers<'process>>,
}

impl<'process> Fixtures<'process> {
    pub(super) fn new(docker: &'process Docker, home: &'process Path, owner: Owner, grace: Duration) -> Self { Self { servers: Pool::new(Servers::new(docker, EngineHome::User(home), owner), grace) } }

    pub(super) async fn lease(&self, request: &ResourceRequest, departed: CancellationToken) -> Result<(Fixture<'_, 'process>, Connections), DeploymentError> {
        let (pool, isolation, document) = (self.servers.shared(), request.instance, request.document()?);
        let instances = request.servers(&document)?;
        let root = source_root(&request.directory, pool.home).await?;
        let (inputs, unread) = SchemaInputs::capture(async |folder: &Path| read(&root.join(folder)).await.map(Arc::new), DeclaredSchema::served(&instances), pool.bound).await;
        DeploymentError::all(unread.into_iter().map(|(owner, failure)| failure.at(owner)))?;

        let joining = instances.iter().map(async |instance| {
            let member = self.servers.join(instance.name.clone(), async || pool.open(instance, isolation).await).await?;
            Ok::<_, DeploymentError>((instance.name.clone(), (member, instance.clone())))
        });
        let joined = departed.run_until_cancelled(join_all(joining)).await.ok_or_else(|| DeploymentError::from(LeaseError::Closed).during("wait for the servers of a fixture"))?;
        let servers = DeploymentError::collected(joined)?.into_iter().collect::<BTreeMap<_, _>>();
        if instances.is_empty() {
            drop(pool.docker.ensure_network(&pool.project.namespace, pool.project.network()).await?);
        }

        let started = Record { instances: servers.values().flat_map(|(server, _)| server.record.instances.clone()).collect() };
        let (record, bindings) = (issued(started, &instances)?, Bindings::new(&instances));
        let homes = connected(&document, &instances, &bindings, &record)?;
        let connections = Connections(grouped(homes.iter().map(|((app, key), (_, connection))| (app.clone(), [(key.clone(), connection.clone())]))));
        let fixture = Fixture { isolation, servers, homes, record, relays: Vec::new() };
        let filling = async {
            let exchange = MessageExchange::new(&instances, &Snapshot::default(), QueueTables::default());
            let granting = instances.iter().map(async |instance| Box::pin(pool.target(fixture.record.member(instance.name(), None)?).grant(instance, &inputs, &exchange)).await);
            DeploymentError::all(join_all(granting).await.into_iter().filter_map(Result::err))?;
            let relay = Relay::new(&exchange.relayed(|_| true, &BTreeSet::new())?, &fixture.record, |server| loopback(&fixture.record, server, None))?;
            relay.map_or(Ok(Vec::new()), |relay| relay.start())
        };
        let filled = filling.await;
        match filled {
            Ok(relays) => Ok((Fixture { relays, ..fixture }, connections)),
            Err(failure) => DeploymentError::cleaned(Err(failure), self.release(fixture).await.1),
        }
    }

    pub(super) async fn operate(&self, fixture: &Fixture<'_, '_>, ServerAction { app, resource, operation }: ServerAction) -> Result<(), DeploymentError> {
        let Servers { docker, project, .. } = self.servers.shared();
        let home = fixture.homes.get(&(app, resource.clone())).and_then(|(name, connection)| Some((name, fixture.servers.get(name)?, connection)));
        let (name, (server, _), connection) = home.ok_or_else(|| refused(&resource, "this fixture does not lease it"))?;
        match fixture.isolation {
            Isolation::Shared => Err(refused(name, "other fixtures use this server too. Lease one with `instance` set to `own`")),
            Isolation::Own => match operation.perform(docker, project, &server.container).await? {
                Some(_) => answers(&connection.loopback).await.map_err(|failure| failure.during(format!("wait for `{resource}` after its start"))),
                None => Ok(()),
            },
        }
    }

    pub(super) async fn release<'pool>(&self, Fixture { isolation, servers, homes, record, relays }: Fixture<'pool, 'process>) -> (Option<Fixture<'pool, 'process>>, Result<(), DeploymentError>) {
        let relayed = finish(relays, Ok(())).await;
        let pool = self.servers.shared();
        let leaving = servers.into_iter().map(async |(name, (server, instance))| match isolation {
            Isolation::Own => server.leave().await.map_err(|failure| (None, failure)),
            Isolation::Shared => pool.withdraw(&server, &record, &instance).await.map_err(|failure| (Some((name, (server, instance))), failure)),
        });
        let (left, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().filter_map(Result::err).unzip();
        let servers = left.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let held = (!servers.is_empty()).then(|| Fixture { isolation, servers, homes, record, relays: Vec::new() });
        (held, DeploymentError::cleaned(relayed, DeploymentError::all(failures)))
    }
}

// --- [DESCRIPTIONS]

enum Undescribed {
    Rejected(Descriptions),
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
            Request::Receive(Receive { queue: Received { name, keep, message, .. }, database }) if !paired.contains(&name) => Queue { keep, message, database: leased(database), .. }.into(),
            Request::Receive(receive) => Receive { database: leased(receive.database.clone()), ..receive }.into(),
            Request::Stream(stream) => Stream { database: leased(stream.database.clone()), ..stream }.into(),
            other @ (Request::Bucket(_) | Request::Postgres(_) | Request::Cache(_) | Request::Kv(_) | Request::Identity(_) | Request::Process(_)) => other,
        };
        (key.clone(), own)
    });
    own.collect()
}

fn connected<'leased>(
    document: &'leased Document,
    instances: &'leased [Instance],
    bindings: &Bindings<'leased, ServiceEngine>,
    record: &Record,
) -> Result<BTreeMap<(Name, Key), (Name, Connection)>, DeploymentError> {
    let view = View { document, environment: None };
    let resolved = document.apps.iter().flat_map(|app| bindings.resolve(view, app).map(move |(key, connection, binding)| (app, key, connection, binding)));
    let connected = resolved.map(|(app, key, connection, binding)| {
        let binding = binding?;
        let server = match &binding {
            Binding::Process(process) => Err(refused(key, format_args!("it is the address of `{process}`, which runs only in a fixture of its app"))),
            Binding::Endpoint(endpoint) => Err(refused(key, format_args!("no test may change data of `{}`", endpoint.owner))),
            Binding::Granted(contract) => Err(refused(key, format_args!("no test may change data of `{}`", contract.producer))),
            Binding::Service(service) => Ok(service.instance.name()),
        }?;
        let front = proxy(server)?;
        let [loopback, network] = [paths::Binding::Loopback, paths::Binding::Bridge { projects: BTreeSet::new() }].map(|reach| {
            let servers = connection::Servers { services: local_servers(instances, record, &reach, Some(&front)), workloads: BTreeMap::new(), .. };
            let values = connection.fields.iter().filter_map(|field| {
                let value = servers.value(app, &binding, field.property).map_err(DeploymentError::from).transpose()?;
                Some(value.map(|value| (field.property, value.expose_secret().to_owned())))
            });
            values.collect::<Result<BTreeMap<_, _>, DeploymentError>>()
        });
        Ok(((app.id.name().clone(), key.clone()), (server.clone(), Connection { loopback: loopback?, network: network? })))
    });
    connected.collect()
}

async fn source_root(directory: &Path, home: EngineHome<'_>) -> Result<PathBuf, DeploymentError> {
    let (working, definition) = Language::project_at(directory).await?;
    let None = definition else { return Ok(working) };
    let listed = folders(home).await?;
    let projects = listed.iter().filter_map(|folder| folder.file_name()?.to_str()).filter(|project| !project.starts_with('.'));
    let candidates = working.ancestors().flat_map(|ancestor| {
        let digest = path_digest(ancestor);
        projects.clone().filter(move |project| project.ends_with(&digest)).map(move |project| (ancestor, project))
    });
    let folders = stream::iter(candidates).filter_map(async |(ancestor, project)| {
        let found = recorded(home, project).await;
        found.map(|state| state.checkout.map(|checkout| checkout.folder).filter(|folder| *folder == *ancestor)).transpose()
    });
    let folder = pin!(folders).next().await.transpose()?;
    Ok(folder.map_or(working, PathBuf::from))
}

pub(crate) async fn describe(host: &Host, bound: NonZero<usize>, requests: Vec<(Address, Postgres, BTreeMap<String, String>)>) -> Result<Vec<Result<Descriptions, DeploymentError>>, DeploymentError> {
    const LIMIT: &str = "15s";
    let home = EngineHome::User(&host.home);
    let (readings, process) = (Cache::new(home.path(Location::Directory(Directory::Readings)), host.root.clone()), OnceCell::new());
    let connect = async || {
        let connecting = async { Ok::<_, DeploymentError>(SessionProcess::connect(&host.home, &host.engine, &LocalEngine::find(home)?.connect().await?).await?) };
        connecting.await.map_err(Arc::new)
    };
    let described = stream::iter(requests).map(async |(subject, postgres, statements)| {
        let reading = postgres.structure.as_ref().map(|structure| host.read_sql(&structure.folder));
        let files = OptionFuture::from(reading).await.transpose()?;
        let stated = Fingerprint::of(&(&host.engine.version, &postgres, files.as_deref(), &statements))?;
        let produce = async || {
            let process = process.get_or_init(connect).await.as_ref().map_err(|unopened| DeploymentError::from(Arc::clone(unopened)))?;
            let (app, key) = (literal!(Name, "queries"), literal!(Key, "described"));
            let resources = BTreeMap::from([(key.clone(), Request::Postgres(postgres.clone()))]);
            let request = ResourceRequest::new(host.root.clone(), BTreeMap::from([(app.clone(), resources)]), Isolation::Shared, LocalServices::default())?;
            let described = process.with_resources(request, async |connections| {
                let url = connections.get(&app, &key).and_then(|connection| connection.loopback.get(&Property::Url));
                let url = url.ok_or(DeploymentError::Unresolved("the address of the database that describes the queries"))?;
                let options = url.parse::<PgConnectOptions>().map_err(PostgresError::from)?.options([("statement_timeout", LIMIT), ("lock_timeout", LIMIT)]);
                let mut connection = options.connect().await.map_err(PostgresError::from)?;
                let descriptions = zirbana_postgres::statements::describe(&mut connection, statements).await?;
                sqlx::Connection::close(connection).await.map_err(PostgresError::from)?;
                Ok(descriptions)
            });
            let descriptions = described.await?;
            match &*descriptions.rejections {
                [] => Ok(serde_json::to_vec(&descriptions.statements)?),
                [_, ..] => Err(Undescribed::Rejected(descriptions)),
            }
        };
        match readings.get_or_insert(&stated.to_string(), &Fingerprint::of(&subject)?.to_string(), produce).await {
            Ok(bytes) => Ok(Descriptions { statements: zirbana::decoding::read(&bytes)?, rejections: Vec::new() }),
            Err(Undescribed::Rejected(descriptions)) => Ok(descriptions),
            Err(Undescribed::Failed(error)) => Err(error),
        }
    });
    let described = described.buffered(bound.get()).collect().await;
    process.into_inner().transpose().map(|_| described).map_err(|unopened| DeploymentError::from(unopened).during("open a session for describing the queries"))
}
