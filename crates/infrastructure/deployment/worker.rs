use core::convert::identity;
use core::future::pending;
use core::num::NonZero;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::ContainerSummaryStateEnum;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use serde_with::serde_as;
use sqlx::PgConnection;
use sqlx::postgres::PgConnectOptions;
use zirbana::app::process::Supervision;
use zirbana::daemon::{CommandLine, Daemon, OUTBOX_RELAY};
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::Id;
use zirbana_docker::{Docker, Project};
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::schema::{Installed, QueueWork, RelayWork, RemoteQueue, Schema};
use zirbana_jobs::postgres::{OutboxRelay, RelayGroup};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, Instance, Share};
use zirbana_postgres::Endpoints;
use zirbana_postgres::installation::PORT;
use zirbana_provisioning::execution::Exposed;
use zirbana_service_manager::supervision::{Restart, Scope, Start, Stop};

use crate::DeploymentError;
use crate::continuity::schedule::{self, Scheduled};
use crate::continuity::{Backups, Database};
use crate::host::Run;
use crate::host::paths::{EngineHome, Location};
use crate::record::{InstanceRecord, Record};
use crate::requests::Reply;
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
pub(crate) struct Transfers {
    pub(crate) draining: BTreeSet<String>,
    pub(crate) partners: HashMap<String, usize>,
}

#[derive(Debug)]
pub(crate) struct Routes {
    bindings: BTreeMap<Database, BTreeMap<String, Database>>,
    instances: BTreeSet<Name>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Binding {
    source: Login,
    homes: Vec<Home>,
}

#[derive(Deserialize, Serialize)]
struct Home {
    login: Login,
    queues: BTreeSet<String>,
}

#[serde_as]
#[derive(Deserialize, Serialize)]
struct Login {
    port: NonZero<u16>,
    database: String,
    #[serde_as(serialize_as = "Exposed")]
    password: SecretString,
}

impl Login {
    fn options(&self) -> Result<PgConnectOptions, DeploymentError> {
        let role = engine_role(&self.database, EngineRole::Mover);
        Ok(Endpoints { server: self.port, administrator: &role, superuser: false, password: &self.password, .. }.options(&self.database)?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBSERVATION]

fn databases<'definition>(instances: impl IntoIterator<Item = &'definition Instance>) -> impl Iterator<Item = (Database, &'definition Share)> {
    instances.into_iter().flat_map(|instance| {
        let messaging = instance.shares.iter().filter(|share| share.kind.messages().next().is_some());
        messaging.map(|share| (Database { instance: instance.name().clone(), name: share.native_name.clone() }, share))
    })
}

fn homes(instances: &[Instance]) -> BTreeMap<&str, Database> {
    let stored = databases(instances).flat_map(|(database, share)| {
        let received = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Stored { .. }));
        received.map(move |message| (message.native_name.as_str(), database.clone()))
    });
    stored.collect()
}

fn historical<'record>(instances: impl IntoIterator<Item = &'record Name>, record: &'record Record) -> impl Iterator<Item = (InstanceRecord<'record>, String)> {
    let stored = instances.into_iter().filter_map(|name| record.stored(name).ok());
    stored.filter(|stored| stored.instance.ownership.as_ref().is_none_or(|held| held.engine == ServiceEngine::Postgres)).flat_map(|stored| {
        let has_mover = move |role: &String| stored.instance.share_secret(role, Generated::Password).is_some();
        recorded_roles(&[], stored.instance).into_iter().filter(move |(_, roles)| roles.additional.first().is_some_and(has_mover)).map(move |(database, _)| (stored, database))
    })
}

pub(crate) fn exchanges<P>(instance: &Instance<P>, record: &Record) -> bool {
    instance.shares.iter().any(|share| share.kind.messages().next().is_some()) || historical([instance.name()], record).next().is_some()
}

fn is_gone(failure: &DeploymentError) -> bool { matches!(failure, DeploymentError::Postgres(source) if source.code() == Some("3D000")) }

async fn observed<'record>(
    (docker, project): (&Docker, &Project),
    databases: impl Iterator<Item = (InstanceRecord<'record>, String)>,
    bound: NonZero<usize>,
) -> (BTreeMap<Database, RelayWork>, BTreeMap<Database, DeploymentError>) {
    let reading = stream::iter(databases).map(async |(stored, name)| {
        let work = async {
            let endpoints = ServiceTarget { docker, project, stored, bound }.postgres()?.endpoints;
            let read = async || {
                let asked = endpoints.with_session(&name, async |connection| Ok(held_work(connection, &engine_role(&name, EngineRole::Mover)).await)).await?;
                asked.map_err(|source| DeploymentError::Queues { database: name.clone(), source })
            };
            Box::pin(unblocked(read)).await
        };
        let work = work.await;
        (Database { instance: stored.name.clone(), name }, work)
    });
    let read = reading.buffer_unordered(bound.get()).collect::<Vec<_>>().await.into_iter().filter_map(|(database, work)| match work {
        Ok(work) => work.map(|work| Either::Left((database, work))),
        Err(source) => Some(Either::Right((database, source))),
    });
    read.partition_map(identity)
}

async fn running<'record>((docker, project): (&Docker, &Project), left: Vec<(InstanceRecord<'record>, String)>) -> Result<Vec<(InstanceRecord<'record>, String)>, DeploymentError> {
    let listed = OptionFuture::from((!left.is_empty()).then(|| docker.project_containers(project))).await.transpose()?.unwrap_or_default();
    let running = listed.iter().filter(|held| held.state == Some(ContainerSummaryStateEnum::RUNNING)).flat_map(|held| held.names.iter().flatten());
    let running = running.map(|name| name.trim_start_matches('/')).collect::<BTreeSet<_>>();
    Ok(left.into_iter().filter(|(stored, _)| running.contains(project.container_name(stored.name).as_str())).collect())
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

pub(crate) async fn awaited<'run>(
    runtime: (&Docker, &Project),
    declared: impl Iterator<Item = &'run Name>,
    record: &'run Record,
    bound: NonZero<usize>,
) -> Result<BTreeSet<Name>, DeploymentError> {
    let declared = declared.collect::<BTreeSet<_>>();
    let left = running(runtime, historical(record.instances.keys().filter(|name| !declared.contains(name)), record).collect()).await?;
    let (sending, silent) = observed(runtime, historical(declared, record).filter(|_| !left.is_empty()), bound).await;
    let is_unread = silent.values().any(|failure| !is_gone(failure));
    let sent = sending.values().flat_map(|work| work.queues.values()).filter(|held| held.undelivered);
    let homes = sent.filter_map(|held| Some(home(held.destination.as_ref()?)?.instance)).collect::<BTreeSet<_>>();
    Ok(left.into_iter().map(|(stored, _)| stored.name.clone()).filter(|name| is_unread || homes.contains(name)).collect())
}

fn home(RemoteQueue { database, .. }: &RemoteQueue) -> Option<Database> {
    let database = database.as_ref()?;
    Some(Database { instance: database.instance.parse().ok()?, name: database.name.clone() })
}

fn receiver<'held>(observed: &'held BTreeMap<Database, RelayWork>, queue: &str, destination: &RemoteQueue) -> Option<&'held Database> {
    let (home, work) = observed.get_key_value(&home(destination)?)?;
    work.queues.get(queue)?.destination.is_none().then_some(home)
}

pub(crate) async fn transfers<'run>(
    runtime: (&Docker, &Project),
    own: impl Iterator<Item = &'run Name>,
    instances: &'run [Instance],
    record: &'run Record,
    bound: NonZero<usize>,
) -> Result<Transfers, DeploymentError> {
    let (own, homes) = (own.collect::<BTreeSet<_>>(), &homes(instances));
    let wanted = &grouped::<_, _, BTreeSet<_>>(databases(instances).map(|(database, share)| (database, share.kind.messages().map(|message| message.native_name.as_str()))));
    let is_declared = |holder: &Database, queue: &str| wanted.get(holder).is_some_and(|queues| queues.contains(queue));
    let (known, silent) = observed(runtime, historical(own.iter().copied(), record), bound).await;
    let moving = {
        let is_settled = |holder: &Database, queue: &str, held: &QueueWork| match (homes.get(queue).filter(|_| is_declared(holder, queue)), &held.destination) {
            (Some(declared), None) => !held.retired && declared == holder,
            (Some(declared), Some(destination)) => !held.retired && home(destination).as_ref() == Some(declared),
            (None, destination) => held.retired && destination.is_some(),
        };
        let held = known.iter().flat_map(|(holder, work)| work.queues.iter().map(move |(queue, held)| (holder, queue.as_str(), held)));
        let changed = held.filter(|&(holder, queue, held)| !is_settled(holder, queue, held)).map(|(_, queue, _)| queue);
        let declared = wanted.iter().filter(|(database, _)| own.contains(&database.instance)).flat_map(|(database, queues)| queues.iter().map(move |&queue| (database, queue)));
        let absent = declared.filter(|&(database, queue)| known.get(database).is_none_or(|work| !work.queues.contains_key(queue))).map(|(_, queue)| queue);
        changed.chain(absent).map(str::to_owned).collect::<BTreeSet<_>>()
    };
    let receiving = known.iter().filter(|(_, work)| work.queues.values().any(|held| held.destination.is_none())).map(|(home, _)| home.clone()).collect::<Vec<_>>();
    let partners = |observed: &BTreeMap<Database, RelayWork>, unread: &BTreeMap<Database, DeploymentError>| {
        let stated = wanted.iter().flat_map(|(source, queues)| queues.iter().filter_map(move |queue| Some([source.clone(), homes.get(queue)?.clone()])));
        let carried = observed.iter().flat_map(|(source, work)| {
            let sent = work.queues.values().filter(|held| held.retained || !held.retired);
            sent.filter_map(move |held| Some([source.clone(), home(held.destination.as_ref()?)?]))
        });
        let uncertain = unread.keys().flat_map(|source| receiving.iter().map(move |home| [source.clone(), home.clone()]));
        let pairs = stated.chain(carried).chain(uncertain).filter(|[source, home]| source != home).collect::<BTreeSet<_>>();
        pairs.into_iter().flatten().filter(|database| own.contains(&database.instance)).map(|database| database.name).counts()
    };
    if moving.is_empty() && receiving.is_empty() {
        return Ok(Transfers { partners: partners(&known, &silent), ..Transfers::default() });
    }

    let named = instances.iter().map(Instance::name).collect::<BTreeSet<_>>();
    let (beside, left): (Vec<_>, Vec<_>) = historical(record.instances.keys().filter(|name| !own.contains(name)), record).partition(|(stored, _)| named.contains(stored.name));
    let left = running(runtime, left).await?;
    let (others, unread) = observed(runtime, beside.into_iter().chain(left), bound).await;
    let observed = &known.into_iter().chain(others).collect::<BTreeMap<_, _>>();
    let unread = silent.into_iter().chain(unread).filter(|(_, failure)| !is_gone(failure)).collect::<BTreeMap<_, _>>();
    let partners = partners(observed, &unread);
    if moving.is_empty() {
        return Ok(Transfers { partners, ..Transfers::default() });
    }

    let moved = homes.iter().filter(|(queue, _)| moving.contains(**queue)).map(|(&queue, declared)| {
        let held = observed.get(declared).and_then(|work| work.queues.get(queue));
        (queue, declared, held.is_some_and(|held| held.destination.is_none() && !held.retired))
    });
    let moved = moved.collect::<Vec<_>>();
    if moved.iter().any(|&(_, declared, is_active)| !is_active && unread.keys().any(|database| database != declared)) {
        return DeploymentError::all(unread.into_values()).map(|()| Transfers::default());
    }
    let is_forgotten = |home: Database| record.instances.get(&home.instance).is_none_or(|held| !held.shares.contains_key(&home.name));
    let remains = |held: &QueueWork| held.retained && (held.is_publishing() || !held.destination.as_ref().and_then(home).is_some_and(is_forgotten));
    let holders = moved.iter().flat_map(|&(queue, declared, is_active)| {
        let holds = move |holder: &Database, held: &QueueWork| match &held.destination {
            None => holder != declared && (!is_active || is_declared(holder, queue)),
            Some(destination) => holder == declared || home(destination).as_ref() != Some(declared),
        };
        observed.iter().filter(move |(holder, work)| work.queues.get(queue).is_some_and(|held| remains(held) && holds(holder, held))).map(move |(holder, _)| (queue, holder))
    });
    let holders = holders.collect::<BTreeSet<_>>();
    match holders.first() {
        None => {
            let publishing = observed.values().flat_map(|work| &work.queues).filter(|(_, held)| held.is_publishing());
            let draining = publishing.filter_map(|(queue, held)| receiver(observed, queue, held.destination.as_ref()?));
            let uncertain = observed.iter().filter(|(_, work)| !unread.is_empty() && work.queues.values().any(|held| held.destination.is_none())).map(|(home, _)| home);
            let draining = draining.chain(uncertain).filter(|home| own.contains(&home.instance)).map(|home| home.name.clone()).collect();
            Ok(Transfers { draining, partners })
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
    let homes = homes(instances);
    let bindings = databases(instances).map(|(source, share)| {
        let forwarded = share.kind.messages().filter(|message| matches!(message.delivery, DeliveryMode::Forwarded(_))).map(|message| {
            let queue = &message.native_name;
            let home = homes
                .get(queue.as_str())
                .ok_or_else(|| DeploymentError::Unsupported { target: target.clone(), reason: format!("PostgreSQL work {queue} needs its home database on the same machine as {}", share.owner) })?;
            Ok::<_, DeploymentError>((queue.clone(), home.clone()))
        });
        Ok::<_, DeploymentError>((source, forwarded.collect::<Result<_, _>>()?))
    });
    Ok(Routes { bindings: bindings.collect::<Result<_, _>>()?, instances: instances.iter().map(|instance| instance.name().clone()).collect() })
}

impl Routes {
    pub(crate) async fn retain(&mut self, runtime: (&Docker, &Project), record: &Record, awaited: BTreeSet<Name>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
        self.instances.extend(awaited);
        let (observed, unread) = observed(runtime, historical(&self.instances, record), bound).await;
        let (gone, unread): (Vec<_>, Vec<_>) = unread.into_iter().partition(|(_, failure)| is_gone(failure));
        DeploymentError::all(unread.into_iter().map(|(_, failure)| failure))?;
        for (database, _) in gone.iter().filter(|(database, _)| !self.bindings.contains_key(database)) {
            tracing::warn!(%database, "A recorded database that exchanged messages is gone from its server, and what it still had to send went with it");
        }
        for (source, work) in &observed {
            let outbound = work.queues.iter().filter(|(_, held)| held.retained).filter_map(|(queue, held)| Some((queue, held.is_publishing(), held.destination.as_ref()?))).collect::<Vec<_>>();
            if work.local || !outbound.is_empty() {
                let homes = self.bindings.entry(source.clone()).or_default();
                for (queue, is_publishing, destination) in outbound {
                    match (homes.entry(queue.clone()), receiver(&observed, queue, destination)) {
                        (Entry::Occupied(route), _) if home(destination).as_ref() == Some(route.get()) => {}
                        (Entry::Occupied(_), _) =>
                            return Err(DeploymentError::Unsupported {
                                target: source.instance.clone(),
                                reason: format!("PostgreSQL work {queue} in {} cannot use the declared destination while its earlier delivery remains unresolved", source.name),
                            }),
                        (Entry::Vacant(route), Some(home)) => drop(route.insert(home.clone())),
                        (Entry::Vacant(_), None) if is_publishing =>
                            tracing::warn!(queue, application = %destination.app, database = %source, "Messages stay in the outbox because no database here receives their queue"),
                        (Entry::Vacant(_), None) => {}
                    }
                }
            }
        }
        let destinations = self.bindings.values().flat_map(|routes| routes.values().cloned()).collect::<BTreeSet<_>>();
        destinations.into_iter().for_each(|home| _ = self.bindings.entry(home).or_default());
        Ok(())
    }

    fn bound(&self, record: &Record) -> Result<Vec<Binding>, DeploymentError> {
        let login = |Database { instance, name }: &Database| {
            let stored = record.stored(instance)?;
            let password = stored.credential(&engine_role(name, EngineRole::Mover), Generated::Password)?.clone();
            Ok::<_, DeploymentError>(Login { port: stored.port(PORT)?, database: name.clone(), password })
        };
        let bindings = self.bindings.iter().map(|(source, routes)| {
            let homes = grouped::<_, _, BTreeSet<_>>(routes.iter().map(|(queue, home)| (home, [queue.clone()])));
            let homes = homes.into_iter().map(|(home, queues)| Ok(Home { login: login(home)?, queues })).collect::<Result<_, DeploymentError>>()?;
            Ok::<_, DeploymentError>(Binding { source: login(source)?, homes })
        });
        bindings.collect()
    }

    pub(crate) async fn start(&self, record: &Record) -> Result<RelayGroup<String>, DeploymentError> { relays(&self.bound(record)?).await }

    pub(crate) fn daemon(&self, record: &Record, version: &str) -> Result<Option<Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope>>, DeploymentError> {
        let encoded = self.bound(record)?;
        if encoded.is_empty() {
            return Ok(None);
        }
        let executable = EngineHome::System.path(Location::Engine { version });
        let program = executable.display().to_string().parse()?;
        let work = serde_json::to_string(&Duty::Relay(encoded))?;
        let values =
            [(VARIABLE, work), ("ZIRBANA_LOG", "warn".to_owned())].into_iter().map(|(name, value)| name.parse().map(|name| (name, value)).map_err(PlanError::from)).collect::<Result<_, _>>()?;
        let daemon = Daemon {
            id: Id::parse_name(OUTBOX_RELAY)?,
            command: CommandLine { program, arguments: Duty::command() },
            scope: Scope::System,
            env: values,
            keep: Supervision { start: Start::Boot, restart: Restart::Always, stop: Stop::default(), .. },
            on: (),
            ..
        };
        Ok(Some(daemon))
    }
}

// --- [RELAYS]

async fn relays(bindings: &[Binding]) -> Result<RelayGroup<String>, DeploymentError> {
    let mut group = RelayGroup::default();
    for Binding { source, homes } in bindings {
        let relay = homes.iter().try_fold(OutboxRelay::new(source.options()?, Schema::default()), |relay, Home { login, queues }| {
            let refused = |failure| DeploymentError::Queues { database: source.database.clone(), source: failure };
            relay.with_destination(login.options()?, Schema::default(), queues.iter().map(String::as_str)).map_err(refused)
        })?;
        group.start(format!("{} on port {}", source.database, source.port), relay).await;
    }
    Ok(group)
}

pub(crate) async fn finish<T>(relays: RelayGroup<String>, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let failures = relays.close().await.into_iter().map(|((_, database), source)| DeploymentError::Queues { database, source });
    DeploymentError::cleaned(result, DeploymentError::all(failures))
}

// --- [MAINTENANCE]

pub async fn maintain(run: &Run, encoded: &str, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
    match zirbana::decoding::read(encoded.as_bytes())? {
        Duty::Relay(bindings) => {
            let relays = relays(&bindings).await?;
            let result = run.held(async || pending().await).await;
            finish(relays, result).await
        }
        Duty::Archive(scheduled) => {
            let environment = scheduled.environment.clone();
            let answered = schedule::run(run, *scheduled).await.and_then(|backups| reply.send_partial(backups, Backups::failures));
            answered.map_err(|error| error.within(Some(environment)))
        }
    }
}
