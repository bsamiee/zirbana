use core::pin::pin;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, stream};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::source::{Image, Source};
use zirbana::errors::grouped;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::local::Local;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, ResourceOptions};
use zirbana::resource::Request;
use zirbana::resource::queue::{Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana::values::{SettingValue, View};
use zirbana_docker::containers::Container;
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_leases::LeaseError;
use zirbana_leases::pool::{Member, Pool};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{self, Binding, Bindings};
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_postgres::schema::read;
use zirbana_reachability::paths;

use self::servers::{Servers, answers, place, proxy};
use crate::DeploymentError;
use crate::continuity::refused;
use crate::definition::Language;
use crate::definition::target::local_resources;
use crate::definition::values::{Connection, Connections};
use crate::host::paths::{EngineHome, path_digest};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, finish, loopback};
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::services::{issued, local_servers};
use crate::state::Snapshot;
use crate::state::checkouts::{folders, recorded};
use crate::state::record::Record;

// --- [MODULES] -------------------------------------------------------------------------

pub mod holder;
pub(super) mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct LocalServices {
    pub self_hosted: BTreeSet<SelfHostedService>,
    pub postgres: BTreeMap<String, SettingValue>,
}

impl From<&Local> for LocalServices {
    fn from(local: &Local) -> Self { Self { self_hosted: local.self_hosted.clone(), postgres: local.postgres.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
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
        place(requested.into_iter().filter(|instance| instance.category != ServiceKind::ReverseProxy), tenant)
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
pub(super) enum Operation {
    Stop,
    Crash,
    Start,
}

impl Operation {
    async fn perform(self, docker: &ProjectClient, container: &str) -> Result<Option<Container>, DockerError> {
        match self {
            Self::Stop => docker.stop(container).await.map(|()| None),
            Self::Crash => docker.kill(container).await.map(|()| None),
            Self::Start => {
                let started = docker.relaunch(container).await?;
                docker.wait_ready_as_recorded(&started).await.map(|()| Some(started))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct ServerAction {
    pub(super) app: Name,
    pub(super) resource: Key,
    pub(super) operation: Operation,
}

// --- [LEASES]

pub(super) struct Fixture<'pool, 'process> {
    pool: &'pool Pool<Servers<'process>>,
    isolation: Isolation,
    servers: BTreeMap<Name, (Member<'pool, Servers<'process>>, Instance)>,
    homes: BTreeMap<(Name, Key), (Name, Connection)>,
    record: Record,
    relays: Vec<OutboxRelay>,
}

impl<'pool, 'process> Fixture<'pool, 'process> {
    pub(super) async fn lease(pool: &'pool Pool<Servers<'process>>, request: &ResourceRequest, departed: CancellationToken) -> Result<(Self, Connections), DeploymentError> {
        let (shared, isolation, document) = (pool.shared(), request.instance, request.document()?);
        let instances = request.servers(&document)?;
        let root = source_root(&request.directory, shared.home).await?;
        let (inputs, unread) = SchemaInputs::capture(async |folder: &Path| read(&root.join(folder)).await.map(Arc::new), DeclaredSchema::served(&instances), shared.docker.concurrency).await;
        DeploymentError::all(unread.into_iter().map(|(owner, failure)| failure.at(owner)))?;

        let joining = instances.iter().map(async |instance| {
            let member = pool.join(instance.name.clone(), async || shared.open(instance, isolation).await).await?;
            Ok::<_, DeploymentError>((instance.name.clone(), (member, instance.clone())))
        });
        let joined = departed.run_until_cancelled(join_all(joining)).await.ok_or_else(|| DeploymentError::from(LeaseError::Closed).during("wait for the servers of a fixture"))?;
        let servers = DeploymentError::collected(joined)?.into_iter().collect::<BTreeMap<_, _>>();
        if instances.is_empty() {
            drop(shared.docker.ensure_network(shared.docker.project.network()).await?);
        }

        let started = Record { instances: servers.values().flat_map(|(server, _)| server.record.instances.clone()).collect() };
        let (record, bindings) = (issued(started, &instances)?, Bindings::new(&instances));
        let homes = connected(&document, &instances, &bindings, &record)?;
        let connections = Connections(grouped(homes.iter().map(|((app, key), (_, connection))| (app.clone(), [(key.clone(), connection.clone())]))));
        let fixture = Self { pool, isolation, servers, homes, record, relays: Vec::new() };
        let filling = async {
            let exchange = MessageExchange::new(&instances, &Snapshot::default());
            let granting = instances.iter().map(async |instance| Box::pin(shared.target(fixture.record.member(instance.name(), None)?).grant(instance, &inputs, &exchange)).await);
            DeploymentError::all(join_all(granting).await.into_iter().filter_map(Result::err))?;
            let relay = Relay::new(&exchange.relayed(|_| true, &BTreeSet::new())?, &fixture.record, |server| loopback(&fixture.record, server, None))?;
            relay.map_or(Ok(Vec::new()), |relay| relay.start())
        };
        let filled = filling.await;
        match filled {
            Ok(relays) => Ok((Self { relays, ..fixture }, connections)),
            Err(failure) => DeploymentError::cleaned(Err(failure), fixture.release().await.1),
        }
    }

    pub(super) async fn operate(&self, ServerAction { app, resource, operation }: ServerAction) -> Result<(), DeploymentError> {
        let home = self.homes.get(&(app, resource.clone())).and_then(|(name, connection)| Some((name, self.servers.get(name)?, connection)));
        let (name, (server, _), connection) = home.ok_or_else(|| refused(&resource, "this fixture does not lease it"))?;
        match self.isolation {
            Isolation::Shared => Err(refused(name, "other fixtures use this server too. Lease one with `instance` set to `own`")),
            Isolation::Own => match operation.perform(&self.pool.shared().docker, &server.container).await? {
                Some(_) => answers(&connection.loopback).await.map_err(|failure| failure.during(format!("wait for `{resource}` after its start"))),
                None => Ok(()),
            },
        }
    }

    pub(super) async fn release(self) -> (Option<Self>, Result<(), DeploymentError>) {
        let Self { pool, isolation, servers, homes, record, relays } = self;
        let relayed = finish(relays, Ok(())).await;
        let leaving = servers.into_iter().map(async |(name, (server, instance))| match isolation {
            Isolation::Own => server.leave().await.map_err(|failure| (None, failure)),
            Isolation::Shared => pool.shared().withdraw(&server, &record, &instance).await.map_err(|failure| (Some((name, (server, instance))), failure)),
        });
        let (left, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().filter_map(Result::err).unzip();
        let servers = left.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let left = (!servers.is_empty()).then(|| Self { pool, isolation, servers, homes, record, relays: Vec::new() });
        (left, DeploymentError::cleaned(relayed, DeploymentError::all(failures)))
    }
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
