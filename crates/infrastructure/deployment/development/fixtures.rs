use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::join_all;
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::source::{Image, Source};
use zirbana::declaration::Lookup;
use zirbana::environment::Environment;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::local::Local;
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::ResourceOptions;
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
use zirbana_placement::services::{Instance, NativeNames};
use zirbana_postgres::schema::read;

use self::servers::{Servers, answers, place};
use crate::definition::Language;
use crate::definition::target::local_resources;
use crate::definition::values::{LocalValues, Reader, Values};
use crate::host::paths::EngineHome;
use crate::services::issued;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, finish, loopback};
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::Snapshot;
use crate::state::checkouts::Records;
use crate::state::record::Record;
use crate::{DeploymentError, during};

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
    fn from(Local { environment, .. }: &Local) -> Self { Self { self_hosted: environment.self_hosted.clone(), postgres: environment.postgres.clone() } }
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
        let request = Self { name, directory, session: None, apps, instance, local };
        request.document().map(|_| request)
    }

    fn document(&self) -> Result<Document, DeploymentError> {
        let requests = || self.apps.values().flat_map(BTreeMap::values);
        let sent = requests().filter_map(|request| request.try_as_queue_ref()?.name.clone()).collect::<BTreeSet<_>>();
        let paired = &sent & &requests().filter_map(|request| Some(request.try_as_receive_ref()?.queue.name.clone())).collect::<BTreeSet<_>>();
        let source = Source::Image(Image { reference: ServiceEngine::Postgres.image().clone() });
        let apps = self.apps.iter().map(|(name, resources)| App { id: name.clone().into(), source: source.clone(), resources: isolated(resources, &paired), .. });
        let LocalServices { self_hosted, postgres } = self.local.clone();
        let document = Document::new(self.name.clone());
        let environment = Environment { postgres, self_hosted, ..document.local.environment };
        let document = Document { local: Local { environment, ..document.local }, apps: apps.collect(), ..document };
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
pub struct ServerAction {
    pub(super) app: Name,
    pub(super) resource: Key,
    pub(super) operation: Operation,
}

// --- [LEASES]

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct LeasedServers {
    pub(super) document: Document,
    pub(super) instances: Vec<Instance>,
    pub(super) record: Record,
}

impl LeasedServers {
    pub(super) fn view(&self) -> View<'_> { View::local(&self.document) }

    pub(super) fn values<'held>(&'held self, view: &'held View<'held>) -> LocalValues<'held> {
        let Self { document, instances, record } = self;
        LocalValues::new(Values { view, secrets: const { &BTreeMap::new() } }, Reader::Program, &document.apps, instances, record, BTreeMap::new())
    }
}

pub(super) struct Fixture<'pool, 'process> {
    pool: &'pool Pool<Servers<'process>>,
    isolation: Isolation,
    servers: BTreeMap<Name, Member<'pool, Servers<'process>>>,
    pub(super) leased: LeasedServers,
    relays: Vec<OutboxRelay>,
}

impl<'pool, 'process> Fixture<'pool, 'process> {
    pub(super) async fn lease(pool: &'pool Pool<Servers<'process>>, request: &ResourceRequest, departed: CancellationToken) -> Result<Self, DeploymentError> {
        let (shared, isolation, document) = (pool.shared(), request.instance, request.document()?);
        let instances = request.servers(&document)?;
        let root = source_root(&request.directory, shared.home).await?;
        let (inputs, unread) = SchemaInputs::capture(async |folder: &Path| read(&root.join(folder)).await.map(Arc::new), DeclaredSchema::served(&instances), shared.docker.concurrency).await;
        DeploymentError::all(unread.into_iter().map(|(owner, failure)| failure.at(owner)))?;

        let joining = instances.iter().map(async |instance| {
            let member = pool.join(instance.name.clone(), async || shared.open(instance, isolation).await).await?;
            Ok::<_, DeploymentError>((instance.name.clone(), member))
        });
        let joined = departed.run_until_cancelled(join_all(joining)).await.ok_or_else(|| DeploymentError::from(LeaseError::Closed).during("wait for the servers of a fixture"))?;
        let servers = DeploymentError::collected::<_, BTreeMap<_, _>>(joined)?;
        if instances.is_empty() {
            drop(shared.docker.ensure_network(shared.docker.project.network()).await?);
        }

        let started = Record { instances: servers.values().flat_map(|server| server.record.instances.clone()).collect() };
        let record = issued(started, &instances)?;
        let fixture = Self { pool, isolation, servers, leased: LeasedServers { document, instances, record }, relays: Vec::new() };
        let filling = async {
            let LeasedServers { document, instances, record } = &fixture.leased;
            let exchange = MessageExchange::new(instances, &Snapshot::default());
            let granting = instances.iter().filter_map(|instance| Some((instance, fixture.servers.get(instance.name())?))).map(async |(instance, server)| {
                let stored = record.member(instance.name(), None)?;
                let limits = Box::pin(shared.target(stored).grant(instance, &inputs, &exchange)).await?;
                shared.admit(server, &document.backend, (stored.instance.clone(), limits)).await
            });
            DeploymentError::settled::<_, ()>(granting).await?;
            let relay = Relay::new(&exchange.relayed(|_| true, &BTreeSet::new())?, record, |server| loopback(record, server, None))?;
            relay.map_or(Ok(Vec::new()), |relay| relay.start())
        };
        let filled = filling.await;
        match filled {
            Ok(relays) => Ok(Self { relays, ..fixture }),
            Err(failure) => DeploymentError::cleaned(Err(failure), fixture.release().await.1),
        }
    }

    pub(super) async fn operate(&self, ServerAction { app, resource, operation }: ServerAction) -> Result<(), DeploymentError> {
        let view = self.leased.view();
        let connection = self.leased.document.apps.find(&app).map(|app| self.leased.values(&view).connection(app, &resource)).transpose()?.flatten();
        let leased = connection.and_then(|(name, connection)| Some((name, self.servers.get(name)?, connection)));
        let (name, server, connection) = leased.ok_or_else(|| DeploymentError::refused(&resource, "this fixture does not lease it"))?;
        match self.isolation {
            Isolation::Shared => Err(DeploymentError::refused(name, "other fixtures use this server too. Lease one with `instance` set to `own`")),
            Isolation::Own => match operation.perform(&self.pool.shared().docker, &server.container).await? {
                Some(_) => answers(&connection).await.map_err(during(format_args!("wait for `{resource}` after its start"))),
                None => Ok(()),
            },
        }
    }

    pub(super) async fn release(self) -> (Option<Self>, Result<(), DeploymentError>) {
        let Self { pool, isolation, mut servers, leased, relays } = self;
        let relayed = finish(relays, Ok(())).await;
        let joined = leased.instances.iter().filter_map(|instance| Some((instance, servers.remove(instance.name())?))).collect::<Vec<_>>();
        let leaving = joined.into_iter().map(async |(instance, server)| match isolation {
            Isolation::Own => server.leave().await.map_err(|failure| (None, failure)),
            Isolation::Shared => pool.shared().withdraw(&server, &leased, instance).await.map_err(|failure| (Some((instance.name().clone(), server)), failure)),
        });
        let (left, failures): (Vec<_>, Vec<_>) = join_all(leaving).await.into_iter().filter_map(Result::err).unzip();
        let servers = left.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let left = (!servers.is_empty()).then(|| Self { pool, isolation, servers, leased, relays: Vec::new() });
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

async fn source_root(directory: &Path, home: EngineHome<'_>) -> Result<PathBuf, DeploymentError> {
    let (working, definition) = Language::project_at(directory).await?;
    let None = definition else { return Ok(working) };
    let (Records { projects, .. }, _) = Records::read(home).await?;
    let folders = projects.iter().map(|(_, checkout)| Path::new(&checkout.folder)).collect::<BTreeSet<_>>();
    Ok(working.ancestors().find(|ancestor| folders.contains(ancestor)).unwrap_or(&working).to_owned())
}
