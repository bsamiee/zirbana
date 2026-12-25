use core::future::pending;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use zirbana::app::process::{Attempts, Restart, Start, Supervision};
use zirbana::daemon::{CommandLine, Daemon, OUTBOX_RELAY, Scope};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_docker::{Docker, Project};
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::{Installed, QueueWork, RelayWork, RemoteQueue, Schema};
use zirbana_jobs::postgres::{OutboxRelay, RelayGroup};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, Instance, Share, ShareKind};
use zirbana_postgres::Endpoints;
use zirbana_postgres::server::PORT;
use zirbana_provisioning::execution::Exposed;

use crate::DeploymentError;
use crate::continuity::schedule::{self, Scheduled};
use crate::continuity::{Backups, Database};
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::record::{InstanceRecord, Record};
use crate::services::ServiceTarget;
use crate::services::postgres::queues::unblocked;
use crate::services::postgres::recorded_roles;

// --- [VALUES] --------------------------------------------------------------------------

pub const VARIABLE: &str = "ZIRBANA_MAINTENANCE";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Duty {
    Relay(Vec<Binding>),
    Archive(Box<Scheduled>),
}

impl Duty {
    pub(crate) fn command() -> Vec<String> { ["internal", "maintain"].map(str::to_owned).into() }
}

#[derive(Debug, Default)]
pub(crate) struct Exchange {
    pub(crate) draining: BTreeSet<String>,
    pub(crate) partners: HashMap<String, usize>,
}

#[derive(Debug)]
pub(crate) struct Routes {
    bindings: BTreeMap<Database, BTreeMap<String, Database>>,
    postgres: BTreeSet<Name>,
}

#[serde_as]
#[derive(Deserialize, Serialize)]
pub(crate) struct Binding {
    port: NonZero<u16>,
    database: String,
    #[serde_as(serialize_as = "Exposed")]
    password: SecretString,
    homes: Vec<Home>,
}

impl Binding {
    fn options(&self) -> Result<PgConnectOptions, DeploymentError> {
        let role = engine_role(&self.database, EngineRole::Mover);
        Ok(Endpoints { server: self.port, administrator: &role, superuser: false, password: &self.password, .. }.options(&self.database)?)
    }
}

#[derive(Deserialize, Serialize)]
struct Home {
    port: NonZero<u16>,
    database: String,
    queues: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

fn messages(kind: &ShareKind) -> impl Iterator<Item = (String, &DeliveryMode)> { kind.messages().map(|message| (message.native_name.clone(), &message.delivery)) }

fn databases<'definition>(instances: impl IntoIterator<Item = &'definition Instance>) -> impl Iterator<Item = (Database, &'definition Share)> {
    instances.into_iter().flat_map(|instance| {
        let messaging = instance.shares.iter().filter(|share| share.kind.messages().next().is_some());
        messaging.map(|share| (Database { instance: instance.name().clone(), name: share.native_name.clone() }, share))
    })
}

fn historical<'record>(instances: impl IntoIterator<Item = &'record Name>, record: &'record Record) -> impl Iterator<Item = (InstanceRecord<'record>, Vec<String>)> {
    instances.into_iter().filter_map(|name| {
        let stored = record.stored(name).ok()?;
        let databases = recorded_roles(&[], stored.instance)
            .into_iter()
            .filter_map(|(database, roles)| stored.instance.share_secret(roles.additional.first()?, Generated::Password).is_some().then_some(database))
            .collect::<Vec<_>>();
        (!databases.is_empty()).then_some((stored, databases))
    })
}

pub(crate) fn exchanges<P>(instance: &Instance<P>, record: &Record) -> bool {
    instance.shares.iter().any(|share| share.kind.messages().next().is_some()) || historical([instance.name()], record).next().is_some()
}

async fn observed<'record>(
    (docker, project): (&Docker, &Project),
    databases: impl Iterator<Item = (InstanceRecord<'record>, Vec<String>)>,
    bound: NonZero<usize>,
) -> Result<BTreeMap<Database, RelayWork>, DeploymentError> {
    let read = async |(stored, names)| relay_work(ServiceTarget { docker, project, stored, bound }.postgres()?.endpoints, stored.name, names).await;
    Ok(stream::iter(databases).map(read).buffered(bound.get()).try_collect::<Vec<_>>().await?.into_iter().flatten().collect())
}

async fn relay_work(endpoints: Endpoints<'_>, instance: &Name, databases: Vec<String>) -> Result<Vec<(Database, RelayWork)>, DeploymentError> {
    let mut observed = Vec::new();
    for name in databases {
        let read = async || {
            let asked = endpoints.with_session(&name, async |connection| Ok(held_work(connection, &engine_role(&name, EngineRole::Mover)).await)).await?;
            asked.map_err(|source| DeploymentError::Queues { database: name.clone(), source })
        };
        match Box::pin(unblocked(read)).await {
            Ok(work) => observed.extend(work.map(|work| (Database { instance: instance.clone(), name }, work))),
            Err(DeploymentError::Postgres(source)) if source.code() == Some("3D000") => {}
            Err(source) => return Err(source),
        }
    }
    Ok(observed)
}

async fn held_work(connection: &mut PgConnection, owner: &str) -> Result<Option<RelayWork>, JobsError> {
    let schema = Schema::default();
    match schema.installed(&mut *connection).await? {
        Installed::Absent | Installed::Foreign => Ok(None),
        Installed::Current(work) => Ok(Some(work)),
        Installed::Behind => match schema.relay_work(&mut *connection).await {
            Ok(work) => Ok(Some(work)),
            Err(_) => schema.upgraded_work(connection, owner).await.map(Some),
        },
    }
}

fn home(RemoteQueue { database, .. }: &RemoteQueue) -> Option<Database> {
    let database = database.as_ref()?;
    Some(Database { instance: database.instance.parse().ok()?, name: database.name.clone() })
}

fn receiver<'held>(observed: &'held BTreeMap<Database, RelayWork>, queue: &str, destination: &RemoteQueue) -> Option<&'held Database> {
    let (home, work) = observed.get_key_value(&home(destination)?)?;
    work.queues.get(queue)?.destination.is_none().then_some(home)
}

pub(crate) async fn exchange<'record>(
    server: &Name,
    runtime: (&Docker, &Project),
    instances: impl IntoIterator<Item = &'record Instance> + Clone,
    record: &'record Record,
    bound: NonZero<usize>,
) -> Result<Exchange, DeploymentError> {
    let declared = databases(instances.clone()).flat_map(|(database, share)| messages(&share.kind).map(move |(queue, delivery)| (database.clone(), queue, delivery))).collect::<Vec<_>>();
    let names = instances.into_iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(Instance::name);
    let observed = &observed(runtime, historical(names, record), bound).await?;
    let holders = declared.iter().flat_map(|(database, queue, delivery)| {
        let is_active = observed.get(database).and_then(|work| work.queues.get(queue)).is_some_and(|held| held.destination.is_none() && !held.retired);
        let holds = move |held: &QueueWork, holder: &Database| match (&held.destination, delivery) {
            (None, DeliveryMode::Forwarded(_)) => holder == database,
            (None, DeliveryMode::Stored { .. }) => holder != database && !is_active,
            (Some(destination), DeliveryMode::Forwarded(app)) => holder == database && destination.app != app.name().as_ref(),
            (Some(destination), DeliveryMode::Stored { .. }) => holder == database || home(destination).as_ref() != Some(database),
        };
        observed.iter().filter(move |(holder, work)| work.queues.get(queue).is_some_and(|held| held.retained && holds(held, holder))).map(move |(holder, _)| (queue, holder))
    });
    let holders = holders.collect::<BTreeSet<_>>();
    match holders.first() {
        None => {
            let sent = observed.iter().flat_map(|(source, work)| work.queues.iter().filter_map(move |(queue, held)| Some((source, receiver(observed, queue, held.destination.as_ref()?)?, held))));
            let (stored, forwarded): (Vec<_>, Vec<_>) = declared.iter().partition(|(.., delivery)| matches!(delivery, DeliveryMode::Stored { .. }));
            let homes = stored.into_iter().map(|(home, queue, _)| (queue, home)).collect::<BTreeMap<_, _>>();
            let stated = forwarded.into_iter().filter_map(|(source, queue, _)| Some([source, homes.get(queue)?]));
            let carried = sent.clone().filter(|(.., held)| held.retained || !held.retired).map(|(source, home, _)| [source, home]);
            let transfers = stated.chain(carried).filter(|[source, home]| source != home).collect::<BTreeSet<_>>();
            let here = |database: &&Database| database.instance == *server;
            Ok(Exchange {
                draining: sent.filter(|(.., held)| held.publishing).map(|(_, home, _)| home).filter(here).map(|home| home.name.clone()).collect(),
                partners: transfers.into_iter().flatten().filter(here).map(|database| database.name.clone()).counts(),
            })
        }
        Some((_, first)) => Err(DeploymentError::Unsupported {
            target: first.instance.clone(),
            reason: format!(
                "PostgreSQL work cannot move while messages, receipts or progress remain ({}). Keep each home, or remove the queue and declare it again once they finish",
                holders.iter().format_with(", ", |(queue, holder), out| out(&format_args!("{queue} in {holder}"))),
            ),
        }),
    }
}

// --- [ROUTES]

pub(crate) fn routes(instances: &[Instance], target: &Name) -> Result<Routes, DeploymentError> {
    let receivers = databases(instances)
        .flat_map(|(database, share)| messages(&share.kind).filter_map(move |(name, mode)| matches!(mode, DeliveryMode::Stored { .. }).then(|| (name, database.clone()))))
        .collect::<BTreeMap<_, _>>();
    let bindings = databases(instances)
        .map(|(source, share)| {
            let homes = messages(&share.kind)
                .filter(|(_, mode)| matches!(mode, DeliveryMode::Forwarded(_)))
                .map(|(queue, _)| {
                    let home = receivers.get(&queue).ok_or_else(|| DeploymentError::Unsupported {
                        target: target.clone(),
                        reason: format!("PostgreSQL work {queue} needs its home database on the same machine as {}", share.owner),
                    })?;
                    Ok::<_, DeploymentError>((queue, home.clone()))
                })
                .collect::<Result<_, _>>()?;
            Ok::<_, DeploymentError>((source, homes))
        })
        .collect::<Result<_, _>>()?;
    let postgres = instances.iter().filter(|instance| instance.placed == ServiceEngine::Postgres).map(|instance| instance.name().clone()).collect();
    Ok(Routes { bindings, postgres })
}

impl Routes {
    pub(crate) fn needs_engine(&self, record: &Record) -> bool { !self.bindings.is_empty() || historical(&self.postgres, record).next().is_some() }

    pub(crate) async fn retain(&mut self, runtime: (&Docker, &Project), record: &Record, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        let observed = observed(runtime, historical(&self.postgres, record), bound).await?;
        for (source, work) in &observed {
            let outbound = work.queues.iter().filter_map(|(queue, held)| Some((queue, held.destination.as_ref().filter(|_| held.retained)?))).collect::<Vec<_>>();
            if work.local || !outbound.is_empty() {
                let homes = self.bindings.entry(source.clone()).or_default();
                for (queue, destination) in outbound {
                    match (homes.entry(queue.clone()), receiver(&observed, queue, destination)) {
                        (Entry::Occupied(route), Some(home)) if route.get() == home => {}
                        (Entry::Occupied(_), _) =>
                            return Err(DeploymentError::Unsupported {
                                target: source.instance.clone(),
                                reason: format!("PostgreSQL work {queue} in {} cannot use the declared destination while its earlier delivery remains unresolved", source.name),
                            }),
                        (Entry::Vacant(route), Some(home)) => drop(route.insert(home.clone())),
                        (Entry::Vacant(_), None) =>
                            tracing::warn!(queue, application = %destination.app, database = %source.name, "Outbox records remain in the source because their destination is unavailable"),
                    }
                }
            }
        }
        let destinations = self.bindings.values().flat_map(|routes| routes.values().cloned()).collect::<BTreeSet<_>>();
        destinations.into_iter().for_each(|home| _ = self.bindings.entry(home).or_default());
        Ok(())
    }

    fn bound(&self, record: &Record) -> Result<Vec<Binding>, DeploymentError> {
        self.bindings
            .iter()
            .map(|(source, routes)| {
                let stored = record.stored(&source.instance)?;
                let password = stored.credential(&engine_role(&source.name, EngineRole::Mover), Generated::Password)?.clone();
                let destinations = grouped::<_, _, BTreeSet<_>>(routes.iter().map(|(queue, home)| (home, [queue.clone()])));
                let homes = destinations
                    .into_iter()
                    .map(|(home, queues)| Ok(Home { port: record.stored(&home.instance)?.port(PORT)?, database: home.name.clone(), queues }))
                    .collect::<Result<_, DeploymentError>>()?;
                Ok(Binding { port: stored.port(PORT)?, database: source.name.clone(), password, homes })
            })
            .collect()
    }

    pub(crate) async fn start(&self, record: &Record) -> Result<RelayGroup<String>, DeploymentError> { relays(&self.bound(record)?).await }

    pub(crate) fn daemon(
        &self,
        machine: &Id<{ Kind::Machine }>,
        record: &Record,
        version: &str,
    ) -> Result<Option<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, Id<{ Kind::Machine }>>>, DeploymentError> {
        let encoded = self.bound(record)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        let executable = EngineHome::System.path(Location::Engine { version });
        let program = executable.to_str().ok_or(io::ErrorKind::InvalidInput).map_err(io::Error::from)?.parse()?;
        let work = serde_json::to_string(&Duty::Relay(encoded))?;
        let values =
            [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(PlanError::from)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: Id::parse_name(OUTBOX_RELAY)?,
            command: CommandLine { program, arguments: Duty::command() },
            scope: Scope::System,
            env: values,
            keep: Supervision { start: Start::Boot, restart: Restart::OnFailure, attempts: Attempts::Unlimited, ready: None, .. },
            on: machine.clone(),
            ..
        };
        Ok(Some(daemon))
    }
}

// --- [RELAYS]

async fn relays(bindings: &[Binding]) -> Result<RelayGroup<String>, DeploymentError> {
    let opened = bindings.iter().map(|binding| Ok(((binding.port, binding.database.as_str()), binding.options()?))).collect::<Result<BTreeMap<_, _>, DeploymentError>>()?;
    let load =
        |port: NonZero<u16>, name: &str| opened.get(&(port, name)).cloned().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("PostgreSQL work has no database {name} on port {port}")));
    let mut group = RelayGroup::default();
    for Binding { port, database, homes, .. } in bindings {
        let relay = homes.iter().try_fold(OutboxRelay::new(load(*port, database)?, Schema::default()), |relay, home| {
            let refused = |source| DeploymentError::Queues { database: database.clone(), source };
            relay.with_destination(load(home.port, &home.database)?, Schema::default(), home.queues.iter().map(String::as_str)).map_err(refused)
        })?;
        group.start(format!("{database} on port {port}"), relay).await;
    }
    Ok(group)
}

pub(crate) async fn finish<T>(relays: RelayGroup<String>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let failures = relays.close().await.into_iter().map(|((_, database), source)| DeploymentError::Queues { database, source });
    DeploymentError::cleaned(result, DeploymentError::all(failures))
}

// --- [MAINTENANCE]

pub async fn maintain(run: &Run, encoded: &str) -> Result<Option<Backups>, DeploymentError> {
    match zirbana::decoding::read(encoded.as_bytes())? {
        Duty::Relay(bindings) => {
            let relays = relays(&bindings).await?;
            let result = run.held(async || pending().await).await;
            finish(relays, result).await.map(|()| None)
        }
        Duty::Archive(scheduled) => schedule::run(run, *scheduled).await.map(Some),
    }
}
