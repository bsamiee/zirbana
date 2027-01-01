use core::{future::ready, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::nebts;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, Transaction};
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, Kind};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::homes::{Databases, Transfer};
use zirbana_jobs::postgres::moves::{End, Move, MoveError, Obstacle};
use zirbana_jobs::postgres::schema::{Installation, Installed, QueueDefinition, QueueLocation, QueueStorage, Schema, StoredQueue, StreamStorage};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Delivery, DirectSender, Instance, ServicePlacement, Share};
use zirbana_postgres::databases::{Claim, LiveState, SchemaState};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::{PostgresError, Server, ServerSpec};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Interruption;
use zirbana_provisioning::procedure::{Next, Until};

use super::{ServerRequest, departing, discard, poolers, recorded_databases};
use crate::changes::observation::{Field, Reading, ResourceObservation, fields};
use crate::errors::refused;
use crate::operator::{Claimed, Context};
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::work::continuity::Database;
use crate::state::work::databases::{self, MoveStage};
use crate::state::work::observed::{Observed, QueueContents, QueueMove};
use crate::state::work::{Infrastructure, Receipt};
use crate::{DeploymentError, FailureClass, during};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod operator;
pub(crate) mod relays;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SCHEMA: &str = "jobs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct MessageExchange {
    declared: BTreeMap<Database, BTreeMap<Address, QueueDefinition>> = BTreeMap::new(),
    instances: BTreeSet<Name> = BTreeSet::new(),
    stores: BTreeMap<Database, BTreeSet<String>> = BTreeMap::new(),
    relays: BTreeMap<Database, usize> = BTreeMap::new(),
    installed: BTreeMap<Database, Result<Installed, DeploymentError>> = BTreeMap::new(),
    contents: BTreeMap<String, QueueContents> = BTreeMap::new(),
    unfollowed: BTreeSet<Name> = BTreeSet::new(),
}

impl MessageExchange {
    pub(crate) fn new<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>, IntoIter: Clone>, state: &Snapshot) -> Self {
        let instances = instances.into_iter();
        let hosted = exchanging(instances.clone()).filter(|(database, _)| state.is_hosted(&database.instance));
        let relays = hosted.map(|(database, share)| {
            let copies = state.copies().filter(|(process, ..)| process.parent() == share.owner.parent());
            (database, copies.filter_map(|(.., member)| member.on.try_as_machine_ref()).unique().count())
        });
        let declared = exchanging(instances.clone()).map(|(database, share)| {
            let queues = share.kind.messages().map(|message| (message.name.clone(), definition(&database.name, &message.name, &message.native_name, &message.delivery))).collect();
            (database, queues)
        });
        Self { declared: declared.collect(), instances: instances.map(|instance| instance.name().clone()).collect(), stores: recorded(state), relays: relays.collect(), .. }
    }

    pub(crate) fn placed(self, placement: &Placement) -> Self {
        let hosted = placement.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some());
        let relays = hosted.flat_map(|instance| {
            let relaying = instance.shares.iter().filter_map(|share| Some((share, placement.relays.get(&share.owner)?.len())));
            relaying.map(|(share, machines)| (Database { instance: instance.name().clone().into(), name: share.native_name.clone() }, machines))
        });
        Self { relays: relays.collect(), ..self }
    }

    pub(crate) async fn read<'definition, P: 'definition>(
        context: &Context<'_>,
        instances: impl IntoIterator<Item = &'definition Instance<P>, IntoIter: Clone>,
        records: RecordSource<'_>,
        is_reached: impl Fn(&Name) -> bool,
    ) -> Self {
        let state = records.state();
        let recorded = grouped::<_, _, Vec<_>>(messaging(&state.services).map(|database| (database.instance, [database.name])));
        let reading = stream::iter(recorded).map(async |(instance, names)| {
            let asking = async |server: Administration<'_>| {
                let answers = stream::iter(&names).map(async |name| {
                    let installed = Box::pin(session(&server, name, async |connection, schema| schema.installed(connection).await)).await;
                    if installed.as_ref().is_err_and(is_gone) { Ok(Installed::Absent) } else { installed }
                });
                Ok(answers.buffered(server.concurrency.get()).collect::<Vec<_>>().await)
            };
            let asked = async {
                is_reached(&instance).ok_or_else(|| DeploymentError::refused(&instance, "its server does not run"))?;
                Box::pin(context.administer(records, &instance, asking)).await
            };
            let answers = asked.await.unwrap_or_else(|failure| vec![Err(failure); names.len()]);
            names.into_iter().zip(answers).map(|(name, answer)| (Database { instance: instance.clone(), name }, answer)).collect::<Vec<_>>()
        });
        let installed = reading.buffer_unordered(context.run.parallel.get()).flat_map(stream::iter).collect::<BTreeMap<_, _>>().await;
        let exchange = Self { installed, ..Self::new(instances, &state) };
        let gone = exchange.installed.iter().filter(|(database, answer)| matches!(answer, Ok(Installed::Absent)) && !exchange.declared.contains_key(*database));
        gone.for_each(|(database, _)| tracing::warn!(%database, "A recorded database that exchanged messages is gone from its server, and what it still had to send went with it"));
        exchange
    }

    async fn recorded(context: &Context<'_>, records: RecordSource<'_>) -> Self { Self::read(context, iter::empty::<&Instance<()>>(), records, |_| true).await }

    pub(crate) async fn reviewed(self, context: &Context<'_>, records: RecordSource<'_>) -> Self {
        let (databases, parallel) = (self.databases(), context.run.parallel.get());
        let moving = databases.transfers().filter_map(|(queue, home, transfer)| if let Transfer::Move { from, holder, .. } = transfer { Some((queue, [home, from], holder)) } else { None });
        let moving = moving.collect::<Vec<_>>();
        let servers = moving.iter().flat_map(|(_, ends, _)| ends).map(|database| &database.instance.0).collect::<BTreeSet<_>>();
        let following = stream::iter(servers).map(async |instance| {
            let asking = async |server: Administration<'_>| session(&server, server.administrator.database, async |connection, schema| schema.follows_standbys(connection).await).await;
            Box::pin(context.administer(records, instance, asking)).await.is_ok_and(|follows| !follows).then(|| instance.clone())
        });
        let reviewing = stream::iter(moving.iter().filter_map(|(queue, _, holder)| Some((stored(queue)?, *holder)))).map(async |(queue, holder)| {
            let preview = context.with_queues(records, holder, async |connection, schema| schema.preview_move(connection, &queue).await).await;
            (queue.name, preview.map_or_else(|failure| QueueContents::Unread(failure.to_string()), QueueContents::Counted))
        });
        let (contents, unfollowed) = tokio::join!(reviewing.buffered(parallel).collect::<BTreeMap<_, _>>(), following.buffer_unordered(parallel).filter_map(ready).collect::<BTreeSet<_>>());
        Self { contents, unfollowed, ..self }
    }

    // --- [DATABASES]

    pub(crate) fn is_unread(&self, instance: &Name) -> bool { self.installed.iter().any(|(database, answer)| *database.instance == *instance && answer.is_err()) }

    pub(crate) fn moves(&self, queue: &Address) -> bool { self.transfers(&self.databases()).any(|(address, .., transfer)| address == queue && !matches!(transfer, Transfer::New | Transfer::Settled)) }

    fn transfers<'held>(&'held self, databases: &Databases<'held, Database>) -> impl Iterator<Item = (&'held Address, &'held QueueDefinition, &'held Database, Transfer<'held, Database>)> {
        let addresses = self.declared.iter().flat_map(|(database, queues)| queues.iter().map(move |(address, queue)| ((database, queue.name.as_str()), address))).collect::<BTreeMap<_, _>>();
        databases.transfers().filter_map(move |(queue, home, transfer)| Some((*addresses.get(&(home, queue.name.as_str()))?, queue, home, transfer)))
    }

    fn databases(&self) -> Databases<'_, Database> {
        let readings = self.installed.iter().map(|(database, answer)| {
            let installed = answer.as_ref().map(Installed::contents).map_err(|_| self.stores.get(database).unwrap_or(const { &BTreeSet::new() }));
            (database, zirbana_jobs::postgres::homes::Reading { installed, is_leaving: !self.is_declared(database) })
        });
        Databases::new(readings, self.declared.iter().map(|(database, queues)| (database, queues.values())))
    }

    fn is_behind(&self, database: &Database) -> bool { matches!(self.installed.get(database), Some(Ok(Installed::Behind(_)))) }

    fn abandoned(mut self, queue: &Address, home: Option<Database>, gone: Option<&Database>) -> Result<(String, Vec<(Database, Uuid)>), DeploymentError> {
        let serving = gone.filter(|gone| self.installation(gone).is_some());
        serving.map_or(Ok(()), |serving| Err(refused(queue, format!("can still go to {serving}, which answers"))))?;
        self.installed.retain(|database, _| Some(database) != gone);
        let text = queue.to_string();
        let mut holders = self.installed.keys().filter_map(|database| {
            let held = self.installation(database)?.queues.values().find(|stored| stored.definition.address.as_ref() == Some(&text))?;
            Some((database, &held.definition))
        });
        let (holder, definition) = holders.next().ok_or_else(|| refused(queue, "is in no database that answers"))?;
        let home = home.or_else(|| gone.cloned()).unwrap_or_else(|| holder.clone());
        let observed = |database: &Database| Some((database.clone(), self.installation(database)?.queues.get(&definition.name)?.route));
        let abandoned = match self.databases().transfer(&definition.name, definition.is_stream(), &home) {
            Transfer::Lost { senders } => senders.into_iter().filter_map(observed).collect(),
            Transfer::Orphaned { database } => observed(database).into_iter().collect(),
            Transfer::Withheld { unread } => {
                let unread = unread.iter().format(" and ");
                return Err(refused(queue, format!("may be stored in {unread}, which did not answer. Start its server, or name it with `--database` if it is gone for good")));
            }
            Transfer::New | Transfer::Settled | Transfer::Move { .. } | Transfer::Divided { .. } => return Err(refused(queue, "waits for no database that is gone")),
        };
        Ok((definition.name.clone(), abandoned))
    }

    fn installation(&self, database: &Database) -> Option<&Installation> { self.installed.get(database)?.as_ref().ok()?.contents() }
    fn is_declared(&self, database: &Database) -> bool { self.instances.contains::<Name>(&database.instance) }

    // --- [INSTALLATION]

    pub(super) fn work<'request>(&'request self, database: &Database, roles: &'request RoleNames) -> Result<Option<QueueWork<'request>>, DeploymentError> {
        let declared = self.declared.get(database);
        let is_drained = match self.installed.get(database) {
            Some(Err(failure)) => return Err(failure.clone()),
            Some(Ok(Installed::Foreign)) if declared.is_some() => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
            Some(Ok(Installed::Absent | Installed::Foreign)) | None if declared.is_none() => return Ok(None),
            Some(Ok(Installed::Absent | Installed::Foreign | Installed::Behind(_))) | None => false,
            Some(Ok(Installed::Current(installation))) => installation.queues.values().all(StoredQueue::is_drained),
        };
        let databases = self.databases();
        let receives = databases.receives(database);
        let hindered = self.transfers(&databases).filter(|(_, _, home, _)| *home == database).filter_map(|(address, .., transfer)| Some((address, hindrance(address, &transfer)?)));
        Ok(Some(QueueWork {
            roles,
            definitions: databases.definitions(database),
            hindered: hindered.collect(),
            senders: declared.into_iter().flat_map(BTreeMap::values).flat_map(|queue| &queue.senders).map(String::as_str).collect(),
            receives,
            is_leaving: declared.is_none() && is_drained && !receives,
        }))
    }

    // --- [RELAYS]

    pub(crate) fn sends(&self, source: &Database, destination: &Database) -> bool { self.databases().sends(source, destination) }

    pub(crate) fn relayed(&self, is_here: impl Fn(&Database) -> bool, restoring: &BTreeSet<Database>) -> Result<BTreeMap<&Database, BTreeSet<&Database>>, DeploymentError> {
        let (databases, awaited) = (self.databases(), self.awaited());
        let is_served = |database: &Database| is_here(database) && !restoring.contains(database) && (self.is_declared(database) || awaited.contains::<Name>(&database.instance));
        let here = self.declared.keys().chain(self.installed.keys()).filter(|database| is_served(database)).collect::<BTreeSet<_>>();
        let unread = here.iter().filter(|database| self.is_declared(database)).filter_map(|database| Some((database, self.installed.get(*database)?.as_ref().err()?)));
        DeploymentError::all(unread.map(|(database, failure)| failure.clone().during(format!("read what {database} still has to send"))))?;
        let reached = |source: &Database| databases.destinations(source).into_iter().filter(|destination| !restoring.contains(*destination)).collect::<BTreeSet<_>>();
        Ok(here.into_iter().filter(|database| databases.needs_relay(database)).map(|database| (database, reached(database))).collect())
    }

    pub(crate) fn awaited(&self) -> BTreeSet<Name> {
        let answers = |instance: &Name| self.installed.keys().any(|database| *database.instance == *instance && self.installation(database).is_some());
        self.databases().awaited().into_iter().map(|database| &database.instance.0).filter(|instance| answers(instance)).cloned().collect()
    }

    fn connections(&self, database: &Database) -> u64 {
        let databases = self.databases();
        let (relays, collectors) = self.relays.get(database).map_or((1, 0), |&machines| (machines.max(1) as u64, 1));
        let own = OutboxRelay::connections(databases.destinations(database).len()).saturating_mul(relays);
        own.saturating_add(databases.senders(database).len() as u64).saturating_add(collectors)
    }

    // --- [OBSERVATIONS]

    pub(crate) fn observations(&self, state: &Snapshot) -> BTreeMap<Address, Result<ResourceObservation, DeploymentError>> {
        let databases = self.databases();
        let observed = self.transfers(&databases).map(|(address, queue, home, transfer)| {
            let observed = match (hindrance(address, &transfer), transfer) {
                (Some(reason), Transfer::Withheld { unread }) if unread.contains(&home) => Ok(ResourceObservation::unread(reason)),
                (Some(reason), _) => Err(refused(address, reason)),
                (None, Transfer::New) => Ok(ObservedState::Absent.into()),
                (None, Transfer::Move { from, to, obstacle, .. })
                    if to == home
                        && let Some(reason) = self.refusal(from, to, obstacle) =>
                    Err(refused(address, reason)),
                (None, Transfer::Move { from, senders, .. }) => {
                    let moving = QueueMove { from: from.clone(), to: home.clone(), senders: senders.into_iter().cloned().collect(), contents: self.contents.get(&queue.name).cloned() };
                    let effects = Some((Interruption::Queries, moving.data_effect()));
                    Ok(ResourceObservation { effects, observed: Some(Observed::Queue(moving)), ..ObservedState::Differs(nebts! { "store".to_owned() }).into() })
                }
                (None, _) => Ok(ResourceObservation::from(ObservedState::Current).with_fields(self.compared(address, queue, home, state))),
            };
            (address.clone(), observed)
        });
        observed.collect()
    }

    fn refusal(&self, from: &Database, to: &Database, obstacle: Option<Obstacle>) -> Option<String> {
        if let Some(server) = [from, to].into_iter().map(|database| &database.instance.0).find(|server| self.unfollowed.contains(*server)) {
            let hidden = format!("cannot move from {from} to {to} while `{server}` has standbys, as its administrator may not see how far they are");
            return Some(format!("{hidden}. Grant that login `pg_read_all_stats` there, or remove the standbys until the queue has moved"));
        }
        let obstacle = obstacle?;
        let remedy = match obstacle {
            Obstacle::NotStored | Obstacle::Unfinished | Obstacle::Arrived => return None,
            Obstacle::OtherKind => "Declare it under another name".to_owned(),
            Obstacle::Taken => format!("Handle or discard those of {to} first"),
            Obstacle::SchedulesOff => format!("Turn the schedules of {to} on first"),
            Obstacle::Rewound => format!("Restore {from} to a later time, or declare the queue under another name"),
        };
        Some(format!("cannot move from {from} to {to}, as {obstacle}. {remedy}"))
    }

    fn compared(&self, address: &Address, queue: &QueueDefinition, home: &Database, state: &Snapshot) -> Vec<Field> {
        let observed = self.installation(home).and_then(|installation| installation.queues.get(&queue.name)).filter(|stored| !stored.is_retired).map(|stored| &stored.definition);
        let recorded = state.work_of::<databases::Message>(address).filter(|message| message.delivery.is_stored());
        let recorded = recorded.map(|databases::Message { name, delivery, .. }| definition(&home.name, address, name, delivery));
        fields("definition", [Reading::known(Some(queue)), Reading::known(recorded), Reading::known(observed)])
    }
}

#[derive(Debug)]
pub(super) struct QueueWork<'request> {
    roles: &'request RoleNames,
    definitions: Vec<QueueDefinition>,
    hindered: BTreeMap<&'request Address, String>,
    senders: BTreeSet<&'request str>,
    receives: bool,
    is_leaving: bool,
}

struct Relocation<'run> {
    claimed: Claimed<'run, Context<'run>>,
    address: &'run Address,
    definition: QueueDefinition<QueueStorage>,
    home: Database,
}

impl Relocation<'_> {
    const TURN: Duration = Duration::from_secs(5);

    async fn advance(&self, stage: MoveStage) -> Result<Next<MoveStage, ()>, DeploymentError> {
        let exchange = MessageExchange::recorded(&self.claimed, self.claimed.claim.into()).await;
        let databases = exchange.databases();
        let transfer = databases.transfer(&self.definition.name, self.definition.location.stream.is_some(), &self.home);
        let reason = hindrance(self.address, &transfer);
        let (from, to, senders) = match (transfer, stage) {
            (Transfer::Settled, _) | (Transfer::New, MoveStage::Moving) => {
                let defining = self.claimed.with_queues(self.claimed.claim.into(), &self.home, async |connection, schema| schema.define(connection, &self.definition).await);
                return defining.await.map(Next::Complete);
            }
            (Transfer::Move { from, to, .. }, MoveStage::GivingUp { reason }) if *to == self.home =>
                return Ok(self.give_up(&exchange, [from, to]).await?.map_or(Next::Stage(MoveStage::Moving), |_| Next::Undone { reason })),
            (Transfer::New | Transfer::Move { .. } | Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. }, MoveStage::GivingUp { reason }) =>
                return Ok(Next::Undone { reason }),
            (Transfer::Move { from, to, senders, .. }, MoveStage::Moving) if *to == self.home => (from, to, senders),
            (Transfer::Move { from, to, senders, .. }, MoveStage::Moving) => match self.give_up(&exchange, [from, to]).await? {
                Some(true) => return Ok(Next::Stage(MoveStage::Moving)),
                Some(false) => return Err(refused(self.address, format!("is on its way from {from} to {to}, and neither of them can end that move"))),
                None => (from, to, senders),
            },
            (Transfer::Withheld { unread }, _) => {
                let unread = unread.iter().format(" and ");
                return Err(DeploymentError::reported(FailureClass::Unavailable, format!("{} waits for {unread}, which did not answer and may store it", self.address)));
            }
            (Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. }, MoveStage::Moving) => return Err(refused(self.address, reason.unwrap_or_default())),
        };
        self.upgrade(&exchange, senders.iter().copied().chain([from, to])).await?;
        let relocated = self.between([from, to], async |moving| {
            let mut arrival = moving.run(Self::TURN).await?;
            for sender in &senders {
                let redirected = self.connected(sender, async |connection| Ok(arrival.redirect(&Schema::default(), connection).await?)).await;
                if let Err(failure) = redirected {
                    tracing::warn!(queue = %self.address, %sender, error = %failure, "a sender did not follow its queue yet, and does so by its relay");
                }
            }
            Ok(arrival.open().await?)
        });
        let relocated = relocated.await;
        match &relocated {
            Err(failure) if let Some(MoveError::Blocked { blocker, .. }) = failure.find() =>
                Ok(Next::Wait { stage: MoveStage::Moving, until: Until::After(Duration::ZERO), reason: blocker.to_string() }),
            _ => relocated.map(|()| Next::Stage(MoveStage::Moving)),
        }
    }

    async fn give_up(&self, exchange: &MessageExchange, ends: [&Database; 2]) -> Result<Option<bool>, DeploymentError> {
        self.upgrade(exchange, ends).await?;
        match self.between(ends, async |moving| Ok(moving.give_up().await?)).await {
            Err(failure) if matches!(failure.find(), Some(MoveError::Refused { obstacle: Obstacle::Arrived, .. })) => Ok(None),
            undone => undone.map(Some),
        }
    }

    async fn between<T>(&self, [from, to]: [&Database; 2], work: impl AsyncFnOnce(&mut Move<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (former, destination, schema) = (from.to_string(), to.to_string(), Schema::default());
        let moving = self.connected(from, async |leaving| {
            self.connected(to, async |arriving| {
                let (source, target) = (End { name: &former, connection: leaving, schema: &schema }, End { name: &destination, connection: arriving, schema: &schema });
                work(&mut Move { source, target, definition: &self.definition }).await
            })
            .await
        });
        Box::pin(moving).await.map_err(during(format_args!("move {} from {from} to {to}", self.address)))
    }

    async fn upgrade<'exchange>(&self, exchange: &MessageExchange, databases: impl IntoIterator<Item = &'exchange Database>) -> Result<(), DeploymentError> {
        for database in databases.into_iter().filter(|database| exchange.is_behind(database)) {
            let mover = engine_role(&database.name, EngineRole::Mover);
            self.claimed.with_queues(self.claimed.claim.into(), database, async |connection, schema| schema.reconcile(connection, Some(&mover)).await).await?;
        }
        Ok(())
    }

    async fn connected<T>(&self, database: &Database, work: impl AsyncFnOnce(&mut PgConnection) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let asking = async |server: Administration<'_>| server.with_cluster(&database.name, async |connection| Ok(work(connection).await)).await?;
        Box::pin(self.claimed.administer(self.claimed.claim.into(), &database.instance, asking)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DATABASES]

pub(crate) fn messaging(record: &Record) -> impl Iterator<Item = Database> {
    let servers = record.instances.iter().filter(|(_, instance)| instance.engine().is_none_or(|engine| engine == ServiceEngine::Postgres));
    servers.flat_map(|(name, instance)| {
        let relayed = recorded_databases(instance).filter(move |database| instance.logins.contains_key(&engine_role(database, EngineRole::Mover)));
        relayed.map(move |database| Database { instance: name.clone(), name: database.to_owned() })
    })
}

pub(crate) fn uses_messaging<P>(instance: &Instance<P>, record: &Record) -> bool { exchanging([instance]).next().is_some() || messaging(record).any(|database| *database.instance == *instance.name()) }
pub(crate) fn is_gone(failure: &DeploymentError) -> bool { failure.only::<PostgresError>().is_some_and(|source| source.code() == Some("3D000")) }

pub(crate) fn homes<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> BTreeMap<&'definition str, Database> {
    let stored = exchanging(instances).flat_map(|(database, share)| {
        let stored = share.kind.messages().filter(|message| message.delivery.is_stored());
        stored.map(move |message| (message.native_name.as_str(), database.clone()))
    });
    stored.collect()
}

fn hindrance(queue: &Address, transfer: &Transfer<'_, Database>) -> Option<String> {
    Some(match transfer {
        Transfer::New | Transfer::Settled | Transfer::Move { .. } => return None,
        Transfer::Withheld { unread } => format!("stays as it is, as {} did not answer and may store it", unread.iter().format(" and ")),
        Transfer::Divided { stores } => format!("is stored in {} at once. Handle or discard what one of them holds, and apply again", stores.iter().format(" and ")),
        Transfer::Lost { senders } => {
            let senders = senders.iter().format(" and ");
            format!("has messages in {senders} for a database that is no longer there. Restore that database, or give it up with `queue forget {queue}`, and they go to the present one")
        }
        Transfer::Orphaned { database } => format!("is on its way between {database} and a database that is no longer there. Restore that database, or end the move with `queue forget {queue}`"),
    })
}

fn definition(sender: &str, address: &Address, name: &str, delivery: &Delivery) -> QueueDefinition {
    let kept = |retention: &quantities::Duration| PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
    let (senders, location) = match delivery {
        Delivery::Queue { retention, senders } =>
            (senders.values().map(|sender| sender.role.clone()).sorted().collect(), QueueLocation::Local(QueueStorage { retention: kept(retention), stream: None })),
        Delivery::Stream { retention, partition, size } => {
            let own = StreamStorage::default();
            let stream = StreamStorage { max_bytes: size.map(|size| size.0), partition_size: partition.unwrap_or(own.partition_size) };
            (Vec::new(), QueueLocation::Local(QueueStorage { retention: kept(retention), stream: Some(stream) }))
        }
        Delivery::Forwarded(_) => (vec![sender.to_owned()], QueueLocation::Remote { destination: None, receiver: None, is_stream: address.kind() == Kind::Stream }),
    };
    QueueDefinition { name: name.to_owned(), address: Some(address.to_string()), senders, location }
}

fn stored(QueueDefinition { name, address, senders, location }: &QueueDefinition) -> Option<QueueDefinition<QueueStorage>> {
    let QueueLocation::Local(location) = *location else { return None };
    Some(QueueDefinition { name: name.clone(), address: address.clone(), senders: senders.clone(), location })
}

fn exchanging<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> impl Iterator<Item = (Database, &'definition Share)> {
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
    let exchanging = shares.filter(|(_, share)| share.kind.messages().next().is_some());
    exchanging.map(|(instance, share)| (Database { instance: instance.clone().into(), name: share.native_name.clone() }, share))
}

fn recorded(state: &Snapshot) -> BTreeMap<Database, BTreeSet<String>> {
    let requests = || state.records.values().flat_map(zirbana_provisioning::record::Record::live);
    let named = grouped::<_, _, Vec<_>>(messaging(&state.services).map(|database| (database.name.clone(), [database])));
    let declared = requests().filter_map(|request| request.work_of::<databases::Share>()).flat_map(|work| {
        let stored = work.kind.messages().filter(|message| message.delivery.is_stored()).collect_vec();
        named.get(&work.native_name).into_iter().flatten().cartesian_product(stored).map(|(database, message)| (database.clone(), [message.native_name.clone()]))
    });
    let withdrawn = requests().filter_map(|request| request.work_of::<databases::Message>()).filter_map(|message| Some((state.services.database(&message.store)?, [message.name.clone()])));
    grouped(declared.chain(withdrawn))
}

// --- [LOGINS]

pub(crate) fn producers(share: &Share) -> impl Iterator<Item = &DirectSender> { share.kind.senders().map(|(_, sender)| sender) }

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    relay.into_iter().chain(producers(share).map(|sender| sender.role.clone()))
}

impl ServerRequest<'_> {
    pub(super) fn queue_logins<'run>(&'run self, work: &BTreeMap<&str, QueueWork<'run>>) -> Vec<LoginSpec<'run>> {
        let poolers = poolers(self.stored.instance).max(1);
        let declared = self.databases.iter().filter(|request| request.share.kind.messages().next().is_some()).map(|request| &request.roles);
        let retired = work.values().filter(|work| !work.is_leaving).map(|work| work.roles);
        let relays = declared.chain(retired).unique_by(|roles| &roles.writer).filter_map(|roles| {
            let direct_connections = self.exchange.connections(&self.database(&roles.writer));
            Some(LoginSpec { role: roles.additional.first()?, direct_connections, databases: BTreeSet::from([roles.writer.as_str()]), poolers })
        });
        let senders = self.databases.iter().flat_map(|request| {
            let databases = BTreeSet::from([request.share.object()]);
            producers(request.share).map(move |sender| LoginSpec { role: &sender.role, direct_connections: sender.replicas.max(1) as u64, databases: databases.clone(), poolers })
        });
        relays.chain(senders).collect()
    }

    pub(super) fn queue_work(&self, live: &LiveState) -> (BTreeMap<&str, QueueWork<'_>>, BTreeMap<&str, DeploymentError>) {
        let is_own = |database: &str, roles: &RoleNames| {
            let has_relay = roles.additional.first().is_some_and(|relay| self.stored.instance.logins.contains_key(relay));
            has_relay && live.databases.get(database).is_some_and(|database| database.claim == Claim::Own)
        };
        let declared = self.selected().filter(|request| !request.share.is_read()).map(|request| (request.share.object(), &request.roles, request.share.kind.messages().next().is_some()));
        let former = self.former.iter().map(|(name, roles)| (name.as_str(), roles, false));
        let reviewed = declared.chain(former).filter(|&(database, roles, exchanges)| exchanges || is_own(database, roles));
        let work = reviewed.filter_map(|(database, roles, _)| Some((database, self.exchange.work(&self.database(&roles.writer), roles).transpose()?)));
        work.partition_map(|(database, work)| match work {
            Ok(work) => Either::Left((database, work)),
            Err(failure) => Either::Right((database, failure)),
        })
    }
}

// --- [INSTALLATION]

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, runs_schedules: Option<bool>) -> Result<(), DeploymentError> {
    let QueueWork { roles, definitions, hindered, senders, receives, .. } = work;
    DeploymentError::all(hindered.iter().map(|(queue, reason)| refused(queue, reason.clone())))?;
    let change = async |connection: &mut PgConnection, schema: &Schema| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        let stored = schema.declare(&mut transaction, roles.additional.first().map(String::as_str), definitions).await?;
        if let Some(runs) = runs_schedules {
            schema.run_schedules(&mut *transaction, runs).await?;
        }
        let worker = (*receives || stored.values().any(StoredQueue::needs_worker)).then_some((roles.writer.as_str(), Schema::WORKER));
        let granted = senders.iter().map(|&role| (role, Schema::PRODUCER)).chain(worker).collect::<BTreeMap<_, _>>();
        server.grant_schema(&mut transaction, SCHEMA, &granted).await?;
        Ok(transaction.commit().await?)
    };
    session(server, database, change).await
}

// --- [MOVES]

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn move_queue(&self, step: &mut Step<'_, Infrastructure>) -> Result<bool, DeploymentError> {
        let (address, is_moving) = (&step.change.address, step.request.receipt.is_some() || matches!(step.change.observed, Some(Observed::Queue(_))));
        let Some((name, store, delivery)) = step.change.work.queue(address).filter(|_| is_moving) else { return Ok(false) };
        let home = self.state().services.database(store).ok_or_else(|| refused(store, "has no recorded database"))?;
        let definition = stored(&definition(&home.name, address, name, delivery)).ok_or_else(|| refused(address, "is stored with another app"))?;
        let relocation = Relocation { claimed: *self, address, definition, home };
        let was_giving_up = matches!(step.request.receipt, Some(Receipt::Message(MoveStage::GivingUp { .. })));
        if was_giving_up && step.request.withdrawal().is_none() {
            step.submit(MoveStage::Moving).await?;
        }
        step.proceed(MoveStage::Moving, async |step, stage| step.bounded(Box::pin(relocation.advance(stage))).await?).await?;
        Ok(true)
    }

    pub(crate) async fn discard_moved_databases(&self, instance: &Name) -> Result<(), DeploymentError> {
        let state = self.state();
        let Some(held) = state.services.instances.get(instance) else { return Ok(()) };
        let is_unowned = |database: &Database| *database.instance == *instance && !held.shares().any(|(name, _)| name == database.name);
        if !messaging(&state.services).any(|database| is_unowned(&database)) {
            return Ok(());
        }
        let exchange = MessageExchange::recorded(self, self.claim.into()).await;
        let left = exchange.databases().drained().into_iter().filter(|database| is_unowned(database)).map(|database| database.name.as_str()).collect::<BTreeSet<_>>();
        if left.is_empty() {
            return Ok(());
        }
        let discarding = async |server: Administration<'_>| {
            let (recorded, recorded_logins) = departing(held, &left);
            let observed = server.observe(&ServerSpec { recorded: &recorded, recorded_logins, .. }).await?;
            let is_empty = |name: &&str| observed.databases.get(*name).is_some_and(|database| database.claim == Claim::Own && database.schema == SchemaState::Empty);
            let empty = left.iter().copied().filter(is_empty).collect::<BTreeSet<_>>();
            if !empty.is_empty() {
                discard(&server, held, &empty).await?;
            }
            Ok(empty)
        };
        let discarded = Box::pin(self.administer(self.claim.into(), instance, discarding)).await?;
        Ok(self.claim.update(|next| next.services.instances.get_mut(instance).into_iter().for_each(|held| discarded.iter().for_each(|name| held.release(name)))).await?)
    }
}

// --- [SESSIONS]

impl Context<'_> {
    pub(crate) async fn with_queues<T>(&self, records: RecordSource<'_>, database: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
        Box::pin(self.administer(records, &database.instance, async |server| session(&server, &database.name, work).await)).await
    }
}

pub(crate) async fn hold_deliveries(server: &Server<'_>, database: &str) -> Result<Transaction<'static, sqlx::Postgres>, DeploymentError> {
    let pool = PgPoolOptions::new().max_connections(1).connect_lazy_with(server.options(database)?);
    let mut transaction = pool.begin().await.map_err(PostgresError::from)?;
    let held = Schema::default().hold_deliveries(&mut transaction).await;
    held.map(|()| transaction).map_err(|source| failed(database, source))
}

pub(crate) async fn session<T>(server: &Server<'_>, database: &str, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
    let schema = Schema::default();
    let attempt = async || {
        let worked = server.with_cluster(database, async |connection| Ok(work(connection, &schema).await)).await?;
        worked.map_err(|source| failed(database, source))
    };
    let is_blocked = |failure: &DeploymentError| matches!(failure.find(), Some(failure @ JobsError::Schema { .. }) if failure.is_transient());
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}

fn failed(database: &str, source: JobsError) -> DeploymentError { DeploymentError::from(source).during(format!("reconcile the queues of database `{database}`")) }
