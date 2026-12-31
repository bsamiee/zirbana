use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::nebts;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, RecordedName};
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::homes::{Databases, Transfer};
use zirbana_jobs::postgres::moves::Obstacle;
use zirbana_jobs::postgres::schema::{Installation, Installed, QueueDefinition, QueueLocation, QueueStorage, Schema, StoredQueue, StreamStorage};
use zirbana_placement::catalog::Generated;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Delivery, Instance, ServicePlacement, Share};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::{PostgresError, Server};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::Interruption;

use super::{QueueWork, SCHEMA, session};
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading, fields};
use crate::changes::observation::ResourceObservation;
use crate::errors::{refused, unsupported_by};
use crate::operator::Context;
use crate::services::postgres::recorded_databases;
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::record::{Engine, Record};
use crate::state::work::continuity::Database;
use crate::state::work::databases;
use crate::state::work::observed::{Observed, QueueContents, QueueMove};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct MessageExchange {
    declared: BTreeMap<Database, BTreeMap<Address, QueueDefinition>> = BTreeMap::new(),
    instances: BTreeSet<Name> = BTreeSet::new(),
    stores: BTreeMap<Database, BTreeSet<String>> = BTreeMap::new(),
    relays: BTreeMap<Database, usize> = BTreeMap::new(),
    installed: BTreeMap<Database, Result<Installed, Arc<DeploymentError>>> = BTreeMap::new(),
    contents: BTreeMap<String, QueueContents> = BTreeMap::new(),
    unfollowed: BTreeSet<Name> = BTreeSet::new(),
}

impl MessageExchange {
    // --- [READING]

    pub(crate) fn new<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>, IntoIter: Clone>, state: &Snapshot) -> Self {
        let instances = instances.into_iter();
        let hosted = exchanging(instances.clone()).filter(|(database, _)| state.is_hosted(&database.instance));
        let relays = hosted.map(|(database, share)| {
            let copies = state.copies().filter(|(process, ..)| process.parent() == share.owner.parent());
            (database, copies.filter_map(|(_, on, _)| on.try_as_machine_ref()).unique().count())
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
                let answers = stream::iter(&names).map(async |name| installed(&server, name).await.map_err(Arc::new));
                Ok(answers.buffered(server.concurrency.get()).collect::<Vec<_>>().await)
            };
            let asked = OptionFuture::from(is_reached(&instance).then(|| Box::pin(context.administer(records, &instance, asking)))).await;
            let answers = asked.unwrap_or_else(|| Err(unsupported_by(&instance, "its server does not run")));
            let answers = answers.unwrap_or_else(|failure| vec![Err(Arc::new(failure)); names.len()]);
            names.into_iter().zip(answers).map(|(name, answer)| (Database { instance: instance.clone(), name }, answer)).collect::<Vec<_>>()
        });
        let installed = reading.buffer_unordered(context.run.parallel.get()).flat_map(stream::iter).collect::<BTreeMap<_, _>>().await;
        let exchange = Self { installed, ..Self::new(instances, &state) };
        let gone = exchange.installed.iter().filter(|(database, answer)| matches!(answer, Ok(Installed::Absent)) && !exchange.declared.contains_key(*database));
        gone.for_each(|(database, _)| tracing::warn!(%database, "A recorded database that exchanged messages is gone from its server, and what it still had to send went with it"));
        exchange
    }

    pub(crate) async fn reviewed(self, context: &Context<'_>, records: RecordSource<'_>) -> Self {
        let (contents, unfollowed) = self.review(context, records).await;
        Self { contents, unfollowed, ..self }
    }

    async fn review(&self, context: &Context<'_>, records: RecordSource<'_>) -> (BTreeMap<String, QueueContents>, BTreeSet<Name>) {
        let (databases, parallel) = (self.databases(None), context.run.parallel.get());
        let moving = databases.transfers().filter_map(|(queue, home, transfer)| if let Transfer::Move { from, holder, .. } = transfer { Some((queue, [home, from], holder)) } else { None });
        let moving = moving.collect::<Vec<_>>();
        let servers = moving.iter().flat_map(|(_, ends, _)| ends).map(|database| &database.instance.0).collect::<BTreeSet<_>>();
        let following = stream::iter(servers).map(async |server| context.follows_standbys(records, server).await.is_ok_and(|follows| !follows).then(|| server.clone()));
        let reviewing = stream::iter(moving.iter().filter_map(|(queue, _, holder)| Some((stored(queue)?, *holder)))).map(async |(queue, holder)| {
            let preview = context.preview_move(records, holder, &queue).await;
            (queue.name, preview.map_or_else(|failure| QueueContents::Unread(Report::new(failure).to_string()), QueueContents::from))
        });
        tokio::join!(reviewing.buffered(parallel).collect::<BTreeMap<_, _>>(), following.buffer_unordered(parallel).filter_map(ready).collect::<BTreeSet<_>>())
    }

    // --- [DATABASES]

    pub(super) fn databases(&self, gone: Option<&Database>) -> Databases<'_, Database> {
        let readings = self.installed.iter().filter(|(database, _)| Some(*database) != gone).map(|(database, answer)| {
            let installed = answer.as_ref().map_err(|_| self.stores.get(database).unwrap_or(const { &BTreeSet::new() }));
            (database, zirbana_jobs::postgres::homes::Reading { installed, is_leaving: !self.is_declared(database) })
        });
        Databases::new(readings, self.declared.iter().map(|(database, queues)| (database, queues.values())))
    }

    fn installation(&self, database: &Database) -> Option<&Installation> { self.installed.get(database)?.as_ref().ok()?.contents() }

    fn is_declared(&self, database: &Database) -> bool { self.instances.contains::<Name>(&database.instance) }

    pub(super) fn is_behind(&self, database: &Database) -> bool { matches!(self.installed.get(database), Some(Ok(Installed::Behind(_)))) }

    pub(crate) fn is_unread(&self, instance: &Name) -> bool { self.installed.iter().any(|(database, answer)| *database.instance == *instance && answer.is_err()) }

    pub(crate) fn moves(&self, queue: &Address) -> bool {
        let text = queue.to_string();
        self.databases(None).transfers().any(|(queue, _, transfer)| queue.address.as_ref() == Some(&text) && !matches!(transfer, Transfer::New | Transfer::Settled))
    }

    pub(super) fn abandoned(&self, queue: &Address, home: Option<Database>, gone: Option<&Database>) -> Result<(String, Vec<(Database, Uuid)>), DeploymentError> {
        let text = queue.to_string();
        let mut holders = self.installed.keys().filter_map(|database| {
            let held = self.installation(database)?.queues.values().find(|stored| stored.definition.address.as_ref() == Some(&text))?;
            Some((database, held.definition.name.clone()))
        });
        let (holder, name) = holders.next().ok_or_else(|| refused(queue, "is in no database that answers"))?;
        let serving = gone.filter(|gone| self.installation(gone).is_some());
        serving.map_or(Ok(()), |serving| Err(refused(queue, format!("can still go to {serving}, which answers"))))?;
        let home = home.or_else(|| gone.cloned()).unwrap_or_else(|| holder.clone());
        let observed = |database: &Database| Some((database.clone(), self.installation(database)?.queues.get(&name)?.route));
        let abandoned = match self.databases(gone).transfer(&name, &home) {
            Transfer::Lost { senders } => senders.into_iter().filter_map(observed).collect(),
            Transfer::Orphaned { database } => observed(database).into_iter().collect(),
            Transfer::Withheld { unread } => {
                let unread = unread.iter().format(" and ");
                return Err(refused(queue, format!("may be stored in {unread}, which did not answer. Start its server, or name it with `--database` if it is gone for good")));
            }
            Transfer::New | Transfer::Settled | Transfer::Move { .. } | Transfer::Divided { .. } => return Err(refused(queue, "waits for no database that is gone")),
        };
        Ok((name, abandoned))
    }

    // --- [INSTALLATION]

    pub(in crate::services::postgres) fn work<'request>(&'request self, database: &Database, roles: &'request RoleNames) -> Result<Option<QueueWork<'request>>, DeploymentError> {
        let Some(relay) = roles.additional.first() else { return Ok(None) };
        let declared = self.declared.get(database);
        let is_drained = match self.installed.get(database) {
            Some(Err(failure)) => return Err(Arc::clone(failure).into()),
            Some(Ok(Installed::Foreign)) if declared.is_some() => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
            Some(Ok(Installed::Absent | Installed::Foreign)) | None if declared.is_none() => return Ok(None),
            Some(Ok(Installed::Absent | Installed::Foreign | Installed::Behind(_))) | None => false,
            Some(Ok(Installed::Current(installation))) => installation.queues.values().all(StoredQueue::is_drained),
        };
        let databases = self.databases(None);
        let receives = databases.receives(database);
        let hindered = databases.transfers().filter(|(_, home, _)| *home == database).filter_map(|(stored, _, transfer)| {
            let (address, _) = declared?.iter().find(|(_, queue)| queue.name == stored.name)?;
            Some((address, hindrance(address, &transfer)?))
        });
        Ok(Some(QueueWork {
            roles,
            relay,
            definitions: databases.definitions(database),
            hindered: hindered.collect(),
            senders: declared.into_iter().flat_map(BTreeMap::values).flat_map(|queue| &queue.senders).map(String::as_str).collect(),
            receives,
            is_leaving: declared.is_none() && is_drained && !receives,
        }))
    }

    // --- [RELAYS]

    pub(crate) fn sends(&self, source: &Database, destination: &Database) -> bool { self.databases(None).sends(source, destination) }

    pub(crate) fn relayed(&self, is_here: impl Fn(&Database) -> bool, restoring: &BTreeSet<Database>) -> Result<BTreeMap<&Database, BTreeSet<&Database>>, DeploymentError> {
        let (databases, awaited) = (self.databases(None), self.awaited());
        let is_served = |database: &Database| is_here(database) && !restoring.contains(database) && (self.is_declared(database) || awaited.contains::<Name>(&database.instance));
        let here = self.declared.keys().chain(self.installed.keys()).filter(|database| is_served(database)).collect::<BTreeSet<_>>();
        let unread = here.iter().filter(|database| self.is_declared(database)).filter_map(|database| Some((database, self.installed.get(*database)?.as_ref().err()?)));
        DeploymentError::all(unread.map(|(database, failure)| DeploymentError::from(Arc::clone(failure)).during(format!("read what {database} still has to send"))))?;
        let reached = |source: &Database| databases.destinations(source).into_iter().filter(|destination| !restoring.contains(*destination)).collect::<BTreeSet<_>>();
        Ok(here.into_iter().filter(|database| databases.needs_relay(database)).map(|database| (database, reached(database))).collect())
    }

    pub(super) fn connections(&self, database: &Database) -> u64 {
        let databases = self.databases(None);
        let (relays, collectors) = self.relays.get(database).map_or((1, 0), |&machines| (machines.max(1) as u64, 1));
        let own = OutboxRelay::connections(databases.destinations(database).len()).saturating_mul(relays);
        own.saturating_add(databases.senders(database).count() as u64).saturating_add(collectors)
    }

    pub(crate) fn awaited(&self) -> BTreeSet<Name> {
        let answers = |instance: &Name| self.installed.keys().any(|database| *database.instance == *instance && self.installation(database).is_some());
        self.databases(None).awaited().into_iter().map(|database| &database.instance.0).filter(|instance| answers(instance)).cloned().collect()
    }

    // --- [OBSERVATIONS]

    pub(crate) fn observations(&self, state: &Snapshot) -> (BTreeMap<Address, ResourceObservation>, Vec<(Address, DeploymentError)>) {
        let databases = self.databases(None);
        let addresses = self.declared.values().flatten().map(|(address, queue)| (queue.name.as_str(), address)).collect::<BTreeMap<_, _>>();
        let transfers = databases.transfers().filter_map(|(queue, home, transfer)| Some((*addresses.get(queue.name.as_str())?, queue, home, transfer)));
        transfers.partition_map(|(address, queue, home, transfer)| {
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
            observed.map_or_else(|failure| Either::Right((address.clone(), failure)), |observation| Either::Left((address.clone(), observation)))
        })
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn messaging(record: &Record) -> impl Iterator<Item = Database> {
    let servers = record.instances.iter().filter(|(_, instance)| matches!(instance.engine(), Some(Engine::Postgres(_)) | None));
    servers.flat_map(|(name, instance)| {
        let relayed = recorded_databases(instance).filter(move |database| instance.share_secret(&engine_role(database, EngineRole::Mover), Generated::Password).is_some());
        relayed.map(move |database| Database { instance: name.clone(), name: database.to_owned() })
    })
}

pub(crate) fn uses_messaging<P>(instance: &Instance<P>, record: &Record) -> bool { exchanging([instance]).next().is_some() || messaging(record).any(|database| *database.instance == *instance.name()) }

fn exchanging<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> impl Iterator<Item = (Database, &'definition Share)> {
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
    let exchanging = shares.filter(|(_, share)| share.kind.messages().next().is_some());
    exchanging.map(|(instance, share)| (Database { instance: instance.clone().into(), name: share.native_name.clone() }, share))
}

pub(crate) fn homes<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> BTreeMap<&'definition str, Database> {
    let stored = exchanging(instances).flat_map(|(database, share)| {
        let stored = share.kind.messages().filter(|message| message.delivery.is_stored());
        stored.map(move |message| (message.native_name.as_str(), database.clone()))
    });
    stored.collect()
}

pub(super) fn hindrance(queue: &Address, transfer: &Transfer<'_, Database>) -> Option<String> {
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

pub(super) fn located(record: &Record, owner: &Address) -> Option<Database> { record.home(owner).map(|(instance, name)| Database { instance: RecordedName(instance.clone()), name: name.to_owned() }) }

fn recorded(state: &Snapshot) -> BTreeMap<Database, BTreeSet<String>> {
    let requests = || state.records.values().flat_map(zirbana_provisioning::record::Record::live);
    let named = grouped::<_, _, Vec<_>>(messaging(&state.services).map(|database| (database.name.clone(), [database])));
    let declared = requests().filter_map(|request| request.work_of::<databases::Share>()).flat_map(|work| {
        let stored = work.kind.messages().filter(|message| message.delivery.is_stored()).collect_vec();
        named.get(&work.native_name).into_iter().flatten().cartesian_product(stored).map(|(database, message)| (database.clone(), [message.native_name.clone()]))
    });
    let withdrawn = requests().filter_map(|request| request.work_of::<databases::Message>()).filter_map(|message| Some((located(&state.services, &message.store)?, [message.name.clone()])));
    grouped(declared.chain(withdrawn))
}

pub(super) fn definition(sender: &str, address: &Address, name: &str, delivery: &Delivery) -> QueueDefinition {
    let kept = |retention: &Duration| PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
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

pub(super) fn stored(QueueDefinition { name, address, senders, location }: &QueueDefinition) -> Option<QueueDefinition<QueueStorage>> {
    let QueueLocation::Local(location) = *location else { return None };
    Some(QueueDefinition { name: name.clone(), address: address.clone(), senders: senders.clone(), location })
}

async fn installed(server: &Server<'_>, database: &str) -> Result<Installed, DeploymentError> {
    let mover = engine_role(database, EngineRole::Mover);
    match Box::pin(session(server, database, async |connection| Schema::default().installed(connection, Some(&mover)).await)).await {
        Err(failure) if is_gone(&failure) => Ok(Installed::Absent),
        answer => answer,
    }
}

pub(crate) fn is_gone(failure: &DeploymentError) -> bool { matches!(failure, DeploymentError::Postgres(source) if source.code() == Some("3D000")) }
