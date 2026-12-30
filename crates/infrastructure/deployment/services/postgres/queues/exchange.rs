use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::nebts;
use serde_json::json;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Kind, RecordedName};
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_jobs::postgres::homes::{Databases, Reading, Transfer};
use zirbana_jobs::postgres::moves::{Obstacle, Step};
use zirbana_jobs::postgres::schema::{Contents, Installation, Installed, QueueDefinition, QueueLocation, QueueStorage, Residence, Schema, StoredQueue, StreamStorage};
use zirbana_placement::catalog::Generated;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Delivery, Instance, MessageBinding, ServicePlacement};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::{PostgresError, Server};
use zirbana_provisioning::graph::Interruption;

use super::{QueueWork, SCHEMA, moves, session};
use crate::DeploymentError;
use crate::changes::comparison::{Field, fields};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::errors::{refused, unsupported_by};
use crate::host::Run;
use crate::operator::Operator;
use crate::services::postgres::recorded_databases;
use crate::services::{Administration, RecordSource};
use crate::state::Snapshot;
use crate::state::record::{Engine, Record};
use crate::state::work::continuity::Database;
use crate::state::work::observed::{Observed, QueueContents, QueueMove};
use crate::state::work::{Resource, databases};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [READINGS]

#[derive(Debug, Default)]
pub(crate) struct QueueTables(BTreeMap<Database, Result<Installed, Arc<DeploymentError>>>);

impl QueueTables {
    async fn read(operator: &Operator<'_>, run: &Run, (state, records): (&Snapshot, RecordSource<'_>), is_reached: impl Fn(&Name) -> bool) -> Self {
        let recorded = grouped::<_, _, Vec<_>>(messaging(&state.services).map(|database| (database.instance, [database.name])));
        let reading = stream::iter(recorded).map(async |(instance, names)| {
            let asking = async |administration: Administration<'_>| {
                let server = &*administration;
                let answers = stream::iter(&names).map(async |name| installed(server, name).await.map_err(Arc::new));
                Ok(answers.buffered(run.parallel.get()).collect::<Vec<_>>().await)
            };
            let asked = OptionFuture::from(is_reached(&instance).then(|| Box::pin(operator.administer(run, records, &instance, asking)))).await;
            let answers = asked.unwrap_or_else(|| Err(unsupported_by(&instance, "its server does not run")));
            let answers = answers.unwrap_or_else(|failure| vec![Err(Arc::new(failure)); names.len()]);
            let named = names.into_iter().zip(answers).map(|(name, answer)| (Database { instance: instance.clone(), name }, answer));
            named.collect::<Vec<_>>()
        });
        Self(reading.buffer_unordered(run.parallel.get()).flat_map(stream::iter).collect().await)
    }

    fn installation(&self, database: &Database) -> Option<&Installation> { self.0.get(database).and_then(|answer| answer.as_ref().ok()).and_then(installation) }

    fn installations(&self) -> impl Iterator<Item = (&Database, &Installation)> { self.0.iter().filter_map(|(database, answer)| Some((database, answer.as_ref().ok().and_then(installation)?))) }

    fn failure(&self, database: &Database) -> Option<DeploymentError> { self.0.get(database)?.as_ref().err().map(|failure| Arc::clone(failure).into()) }
}

const fn installation(installed: &Installed) -> Option<&Installation> {
    match installed {
        Installed::Behind(installation) | Installed::Current(installation) => Some(installation),
        Installed::Absent | Installed::Foreign => None,
    }
}

// --- [EXCHANGES]

#[derive(Debug, Clone, Copy)]
struct Home<'exchange> {
    message: &'exchange MessageBinding,
    database: &'exchange Database,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Abandonment {
    Destination,
    Move,
}

#[derive(Debug, Default)]
pub(crate) struct MessageExchange {
    tables: QueueTables,
    declared: BTreeMap<Database, BTreeSet<MessageBinding>>,
    instances: BTreeSet<Name>,
    stores: BTreeMap<Database, BTreeSet<String>>,
    contents: BTreeMap<Address, QueueContents>,
    unfollowed: BTreeSet<Name>,
    relays: BTreeMap<Database, usize>,
}

impl MessageExchange {
    pub(crate) fn new<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>, IntoIter: Clone>, state: &Snapshot, tables: QueueTables) -> Self {
        let instances = instances.into_iter();
        let shares = instances.clone().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
        let messaging =
            shares.filter(|(_, share)| share.kind.messages().next().is_some()).map(|(instance, share)| (Database { instance: instance.clone().into(), name: share.native_name.clone() }, share));
        let hosted = messaging.clone().filter(|(database, _)| state.is_hosted(&database.instance));
        let relays = hosted
            .map(|(database, share)| (database, state.copies().filter(|(process, ..)| process.parent() == share.owner.parent()).filter_map(|(_, on, _)| on.try_as_machine_ref()).unique().count()));
        let (relays, declared) = (relays.collect(), messaging.map(|(database, share)| (database, share.kind.messages().cloned().collect())).collect());
        Self { tables, declared, instances: instances.map(|instance| instance.name().clone()).collect(), stores: recorded(state), contents: BTreeMap::new(), unfollowed: BTreeSet::new(), relays }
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
        operator: &Operator<'_>,
        run: &Run,
        instances: impl IntoIterator<Item = &'definition Instance<P>, IntoIter: Clone>,
        (state, records): (&Snapshot, RecordSource<'_>),
        is_reached: impl Fn(&Name) -> bool,
    ) -> Self {
        let exchange = Self::new(instances, state, QueueTables::read(operator, run, (state, records), is_reached).await);
        exchange.vanished().for_each(|database| tracing::warn!(%database, "A recorded database that exchanged messages is gone from its server, and what it still had to send went with it"));
        exchange
    }

    pub(crate) async fn reviewed(self, operator: &Operator<'_>, run: &Run, records: RecordSource<'_>) -> Self {
        let (contents, unfollowed) = tokio::join!(self.moving_contents(operator, run, records), self.unfollowed(operator, run, records));
        Self { contents, unfollowed, ..self }
    }

    async fn unfollowed(&self, operator: &Operator<'_>, run: &Run, records: RecordSource<'_>) -> BTreeSet<Name> {
        let servers = self.departures().into_iter().flat_map(|(home, from)| [&home.database.instance.0, &from.instance.0]).collect::<BTreeSet<_>>();
        let asking = stream::iter(servers).map(async |server| {
            let follows = moves::follows_standbys(operator, run, records, server).await;
            follows.is_ok_and(|follows| !follows).then(|| server.clone())
        });
        asking.buffer_unordered(run.parallel.get()).filter_map(ready).collect().await
    }

    async fn moving_contents(&self, operator: &Operator<'_>, run: &Run, records: RecordSource<'_>) -> BTreeMap<Address, QueueContents> {
        let moving = self.departures().into_iter().filter_map(|(Home { message, database }, from)| {
            let residence = |database: &Database| Some(&self.tables.installation(database)?.queues.get(&message.native_name)?.residence);
            let holder = match (residence(from), residence(database)) {
                (Some(Residence::Stored { .. } | Residence::Closing { .. }), _) => from,
                (_, Some(Residence::Stored { .. } | Residence::Copied { .. })) => database,
                (Some(Residence::Frozen { .. }), _) => from,
                _ => database,
            };
            Some((&message.name, holder, moves::definition(&message.name, &message.native_name, &message.delivery)?))
        });
        let reviewing = stream::iter(moving).map(async |(queue, holder, definition)| {
            let preview = moves::preview(operator, run, records, holder, &definition).await;
            (queue.clone(), preview.map_or_else(|failure| QueueContents::Unread(Report::new(failure).to_string()), QueueContents::from))
        });
        reviewing.buffered(run.parallel.get()).collect().await
    }

    pub(crate) fn is_unread(&self, instance: &Name) -> bool { self.tables.0.iter().any(|(database, answer)| *database.instance == *instance && answer.is_err()) }

    pub(crate) const fn server<'exchange>(&'exchange self, instance: &'exchange Name) -> ServerQueues<'exchange> { ServerQueues { exchange: self, instance } }

    // --- [HOMES]

    fn homes(&self) -> impl Iterator<Item = Home<'_>> {
        let messages = self.declared.iter().flat_map(|(database, messages)| messages.iter().map(move |message| Home { message, database }));
        messages.filter(|home| home.message.delivery.is_stored())
    }

    fn home(&self, queue: &str) -> Option<Home<'_>> { self.homes().find(|home| home.message.native_name == queue) }

    fn databases(&self) -> BTreeSet<&Database> { self.declared.keys().chain(self.tables.0.keys()).collect() }

    pub(super) fn is_behind(&self, database: &Database) -> bool { matches!(self.tables.0.get(database), Some(Ok(Installed::Behind(_)))) }

    pub(super) fn readings(&self) -> Databases<'_, Database> { self.readings_without(None) }

    fn readings_without(&self, gone: Option<&Database>) -> Databases<'_, Database> {
        let answers = self.tables.0.iter().filter(|(database, _)| Some(*database) != gone);
        let readings = answers.filter_map(|(database, answer)| match answer {
            Ok(installed) => Some((database, Reading::Read(installation(installed)?))),
            Err(_) => Some((database, Reading::Unread { stores: self.stores.get(database).unwrap_or(const { &BTreeSet::new() }) })),
        });
        readings.collect()
    }

    fn departures(&self) -> Vec<(Home<'_>, &Database)> {
        let readings = self.readings();
        let departures = self.homes().filter_map(|home| match readings.transfer(&home.message.native_name, home.database) {
            Transfer::Move { from, .. } | Transfer::Unfinished { from, .. } => Some((home, from)),
            Transfer::New | Transfer::Settled | Transfer::Withheld { .. } | Transfer::Divided { .. } | Transfer::Lost { .. } | Transfer::Orphaned { .. } => None,
        });
        departures.collect()
    }

    fn is_in_place(&self, queue: &str) -> bool { self.home(queue).is_none_or(|home| matches!(self.readings().transfer(queue, home.database), Transfer::New | Transfer::Settled)) }

    pub(crate) fn moves(&self, queue: &Address) -> bool { self.homes().any(|home| home.message.name == *queue && !self.is_in_place(&home.message.native_name)) }

    fn hindered(&self, database: &Database) -> BTreeMap<Address, String> {
        let readings = self.readings();
        let homes = self.homes().filter(|home| home.database == database);
        homes.filter_map(|home| Some((home.message.name.clone(), hindrance(&home.message.name, &readings.transfer(&home.message.native_name, home.database))?))).collect()
    }

    pub(super) fn abandoned(&self, queue: &Address, home: Option<Database>, gone: Option<&Database>) -> Result<(String, Vec<(Database, Abandonment)>), DeploymentError> {
        let text = queue.to_string();
        let mut holders = self.tables.installations().filter_map(|(database, installation)| {
            let held = installation.queues.values().find(|stored| stored.address.as_deref() == Some(text.as_str()))?;
            Some((database, held.name.clone()))
        });
        let (holder, name) = holders.next().ok_or_else(|| refused(queue, "is in no database that answers"))?;
        let serving = gone.filter(|gone| self.tables.installation(gone).is_some());
        serving.map_or(Ok(()), |serving| Err(refused(queue, format!("can still go to {serving}, which answers"))))?;
        let home = home.or_else(|| gone.cloned()).unwrap_or_else(|| holder.clone());
        let readings = self.readings_without(gone);
        let abandoned = match readings.transfer(&name, &home) {
            Transfer::Lost { senders } => senders.into_iter().map(|sender| (sender.clone(), Abandonment::Destination)).collect(),
            Transfer::Orphaned { database } => vec![(database.clone(), Abandonment::Move)],
            Transfer::Withheld { unread } => {
                let unread = unread.iter().format(" and ");
                return Err(refused(queue, format!("may be stored in {unread}, which did not answer. Start its server, or name it with `--instance` and `--database` if it is gone for good")));
            }
            Transfer::New | Transfer::Settled | Transfer::Move { .. } | Transfer::Unfinished { .. } | Transfer::Divided { .. } => return Err(refused(queue, "waits for no database that is gone")),
        };
        Ok((name, abandoned))
    }

    // --- [DEFINITIONS]

    fn definitions(&self, database: &Database) -> Vec<QueueDefinition> {
        let declared = self.declared.get(database).into_iter().flatten().filter(|message| self.is_in_place(&message.native_name)).map(|message| self.definition(database, message));
        let stored = self.tables.installation(database).into_iter().flat_map(|installation| &installation.queues);
        let staying = stored.filter(|(name, queue)| !queue.is_retired && matches!(queue.residence, Residence::Stored { .. } | Residence::Remote { .. }) && !self.is_in_place(name));
        declared.chain(staying.map(|(_, queue)| queue.definition())).collect()
    }

    fn definition(&self, database: &Database, message: &MessageBinding) -> QueueDefinition {
        let MessageBinding { name, native_name, delivery } = message;
        let (senders, location) = match stored(delivery) {
            Some((senders, storage)) => (senders, QueueLocation::Local(storage)),
            None => {
                let home = self.home(native_name).map(|home| home.database);
                let receiver = home.and_then(|home| self.tables.installation(home)).map(|installation| installation.receiver(native_name));
                (vec![database.name.clone()], QueueLocation::Remote { destination: home.map(ToString::to_string), receiver, is_stream: name.kind() == Kind::Stream })
            }
        };
        QueueDefinition { name: native_name.clone(), address: Some(name.to_string()), senders, location }
    }

    fn senders<'exchange>(&'exchange self, database: &'exchange Database) -> BTreeSet<&'exchange str> {
        let declared = self.declared.get(database).into_iter().flatten();
        let forwarding = declared.clone().any(|message| !message.delivery.is_stored()).then_some(database.name.as_str());
        declared.flat_map(|message| message.delivery.senders()).map(|(_, sender)| sender.role.as_str()).chain(forwarding).collect()
    }

    fn receives(&self, database: &Database) -> bool {
        let is_draining = || {
            let stored =
                self.tables.installation(database).into_iter().flat_map(|installation| &installation.queues).filter(|(_, queue)| queue.is_stored()).map(|(name, _)| name).collect::<BTreeSet<_>>();
            let text = database.to_string();
            let sent = self.tables.installations().flat_map(|(_, installation)| &installation.queues);
            let is_sent = sent.filter(|(name, queue)| stored.contains(name) && queue.destination() == Some(text.as_str())).any(|(_, queue)| queue.is_publishing());
            is_sent || !stored.is_empty() && self.is_partly_unread()
        };
        self.homes().any(|home| home.database == database) || is_draining()
    }

    // --- [RELAYS]

    fn destinations(&self, database: &Database) -> BTreeSet<&Database> {
        let declared = self.declared.get(database).into_iter().flatten().filter(|message| !message.delivery.is_stored());
        let declared = declared.filter_map(|message| self.home(&message.native_name)).map(|home| home.database);
        let answers = |database: &Database| self.instances.contains::<Name>(&database.instance) || self.tables.installation(database).is_some();
        let named = self.databases().into_iter().filter(|database| answers(database)).map(|database| (database.to_string(), database)).collect::<BTreeMap<_, _>>();
        let queues = self.tables.installation(database).into_iter().flat_map(|installation| installation.queues.values());
        let sent = queues.filter(|queue| !queue.is_stored() && (!queue.is_retired || queue.holds(Contents::Records))).filter_map(|queue| named.get(queue.destination()?).copied());
        declared.chain(sent).filter(|destination| *destination != database).collect()
    }

    fn needs_relay(&self, database: &Database) -> bool {
        let is_kept = |queue: &StoredQueue| queue.holds(Contents::Work) || queue.holds(Contents::Expiring) || !queue.is_stored() && queue.holds(Contents::Records);
        self.declared.contains_key(database) || self.tables.installation(database).is_some_and(|installation| installation.queues.values().any(is_kept))
    }

    pub(crate) fn relayed(&self, is_here: impl Fn(&Database) -> bool, restoring: &BTreeSet<Database>) -> Result<BTreeMap<&Database, BTreeSet<&Database>>, DeploymentError> {
        let awaited = self.awaited();
        let is_declared = |database: &Database| self.instances.contains::<Name>(&database.instance);
        let is_served = |database: &Database| is_here(database) && !restoring.contains(database) && (is_declared(database) || awaited.contains::<Name>(&database.instance));
        let here = self.databases().into_iter().filter(|database| is_served(database)).collect::<Vec<_>>();
        let unread = here.iter().filter(|database| is_declared(database));
        DeploymentError::all(unread.filter_map(|database| Some(self.tables.failure(database)?.during(format!("read what {database} still has to send")))))?;
        let reached = |source: &Database| self.destinations(source).into_iter().filter(|destination| !restoring.contains(*destination)).collect::<BTreeSet<_>>();
        Ok(here.into_iter().filter(|database| self.needs_relay(database)).map(|database| (database, reached(database))).collect())
    }

    pub(crate) fn sends(&self, source: &Database, destination: &Database) -> bool {
        let messages = self.declared.get(source).into_iter().flatten().filter(|message| !message.delivery.is_stored());
        messages.filter_map(|message| self.home(&message.native_name)).any(|home| home.database == destination)
    }

    fn connections(&self, database: &Database) -> u64 {
        let senders = self.databases().into_iter().filter(|sender| self.destinations(sender).contains(database)).count() as u64;
        let (relays, collectors) = self.relays.get(database).map_or((1, 0), |&machines| (machines.max(1) as u64, 1));
        OutboxRelay::connections(self.destinations(database).len()).saturating_mul(relays).saturating_add(senders).saturating_add(collectors)
    }

    pub(crate) fn awaited(&self) -> BTreeSet<Name> {
        let left = self.tables.installations().map(|(database, _)| &database.instance.0).filter(|instance| !self.instances.contains(*instance));
        let sent = self.tables.installations().flat_map(|(_, installation)| installation.queues.values()).filter(|queue| queue.holds(Contents::Undelivered)).filter_map(StoredQueue::destination);
        let sent = sent.collect::<BTreeSet<_>>();
        let is_open = |database: &Database, queue: &StoredQueue| match queue.residence {
            Residence::Closing { .. } | Residence::Copied { .. } | Residence::Frozen { .. } | Residence::Reserved { .. } => true,
            Residence::Stored { .. } | Residence::Remote { .. } => queue.holds(Contents::Undelivered) && !self.destinations(database).is_empty(),
        };
        let open = self.tables.installations().filter(|(database, installation)| installation.queues.values().any(|queue| is_open(database, queue))).map(|(database, _)| database);
        let needed = self.departures().into_iter().map(|(_, from)| from).chain(open).collect::<BTreeSet<_>>();
        let is_unread = self.is_partly_unread();
        let is_needed = |database: &Database| needed.contains(database) || sent.contains(database.to_string().as_str());
        let awaits = |instance: &Name| is_unread || self.tables.0.keys().any(|database| *database.instance == *instance && is_needed(database));
        left.filter(|instance| awaits(instance)).cloned().collect()
    }

    pub(super) fn left_behind(&self) -> BTreeSet<&Database> {
        let queues = self.tables.installations().flat_map(|(_, installation)| installation.queues.values());
        let receivers = queues.filter(|queue| !queue.is_retired).filter_map(|queue| if let Residence::Remote { receiver, .. } = &queue.residence { receiver.as_ref() } else { None });
        let receivers = receivers.collect::<BTreeSet<_>>();
        let has_left = |queue: &StoredQueue| queue.is_drained() && matches!(queue.residence, Residence::Remote { receiver: Some(_), .. });
        let is_left = |installation: &Installation| !installation.queues.is_empty() && installation.queues.values().all(has_left) && !receivers.contains(&installation.origin);
        let is_read = self.tables.0.values().all(Result::is_ok);
        self.tables.installations().filter(|(_, installation)| is_read && is_left(installation)).map(|(database, _)| database).collect()
    }

    fn is_partly_unread(&self) -> bool { self.tables.0.iter().any(|(database, answer)| self.instances.contains::<Name>(&database.instance) && answer.is_err()) }

    fn vanished(&self) -> impl Iterator<Item = &Database> {
        let is_absent = |answer: &Result<Installed, _>| matches!(answer, Ok(Installed::Absent));
        self.tables.0.iter().filter(move |(database, answer)| is_absent(answer) && !self.declared.contains_key(*database)).map(|(database, _)| database)
    }

    // --- [OBSERVATIONS]

    pub(crate) fn observations(&self, state: &Snapshot) -> (BTreeMap<Address, ResourceObservation>, Vec<(Address, DeploymentError)>) {
        let readings = self.readings();
        self.homes().partition_map(|home @ Home { message, database }| {
            let (address, transfer) = (message.name.clone(), readings.transfer(&message.native_name, database));
            match (hindrance(&address, &transfer), transfer) {
                (None, Transfer::New) => Either::Left((address, ObservedState::Absent.into())),
                (None, Transfer::Move { from, .. }) if let Some(obstacle) = self.obstacle(&message.native_name, from, database) => {
                    let failure = refused(&address, obstacle);
                    Either::Right((address, failure))
                }
                (None, Transfer::Move { from, senders } | Transfer::Unfinished { from, senders, .. }) => {
                    let moving = QueueMove { from: from.clone(), to: database.clone(), senders: senders.into_iter().cloned().collect(), contents: self.contents.get(&address).cloned() };
                    let effects = Some((Interruption::Queries, moving.data_effect()));
                    Either::Left((address, ResourceObservation { effects, observed: Some(Observed::Queue(moving)), ..ObservedState::Differs(nebts! { "store".to_owned() }).into() }))
                }
                (None, _) => {
                    let fields = BTreeMap::from([(None, self.compared(home, state.work(&address).and_then(databases::Message::work)))]);
                    Either::Left((address, ResourceObservation { fields, ..ObservedState::Current.into() }))
                }
                (Some(reason), Transfer::Withheld { unread }) if unread.contains(&database) => Either::Left((address, ResourceObservation::unread(reason))),
                (Some(reason), _) => {
                    let failure = refused(&address, reason);
                    Either::Right((address, failure))
                }
            }
        })
    }

    fn obstacle(&self, queue: &str, from: &Database, to: &Database) -> Option<String> {
        if let Some(server) = [from, to].into_iter().map(|database| &database.instance.0).find(|server| self.unfollowed.contains(*server)) {
            let hidden = format!("cannot move from {from} to {to} while `{server}` has standbys, as its administrator may not see how far they are");
            return Some(format!("{hidden}. Grant that login `pg_read_all_stats` there, or remove the standbys until the queue has moved"));
        }
        let empty = Installation::default();
        let (source, target) = (self.tables.installation(from)?, self.tables.installation(to).unwrap_or(&empty));
        let obstacle = Step::next(queue, source, target).err()?;
        let remedy = match obstacle {
            Obstacle::NotStored | Obstacle::Unfinished | Obstacle::Arrived => return None,
            Obstacle::OtherKind => "Declare it under another name".to_owned(),
            Obstacle::Taken => format!("Handle or discard those of {to} first"),
            Obstacle::SchedulesOff => format!("Turn the schedules of {to} on first"),
            Obstacle::Rewound => format!("Restore {from} to a later time, or declare the queue under another name"),
        };
        Some(format!("cannot move from {from} to {to}, as {obstacle}. {remedy}"))
    }

    fn compared(&self, Home { message, database }: Home<'_>, recorded: Option<&databases::Message>) -> Vec<Field> {
        let observed = self.tables.installation(database).and_then(|installation| installation.queues.get(&message.native_name)).filter(|queue| !queue.is_retired);
        let recorded = recorded.filter(|recorded| recorded.delivery.is_stored()).map(|recorded| {
            let message = MessageBinding { name: message.name.clone(), native_name: recorded.name.clone(), delivery: recorded.delivery.clone() };
            json!(self.definition(database, &message))
        });
        let [declared, observed] = [Some(json!(self.definition(database, message))), observed.map(|queue| json!(queue.definition()))];
        fields("definition", [declared.as_ref(), recorded.as_ref(), observed.as_ref()])
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ServerQueues<'exchange> {
    exchange: &'exchange MessageExchange,
    instance: &'exchange Name,
}

impl ServerQueues<'_> {
    fn database(self, name: &str) -> Database { Database { instance: self.instance.clone().into(), name: name.to_owned() } }

    pub(super) fn connections(self, database: &str) -> u64 { self.exchange.connections(&self.database(database)) }

    pub(in crate::services::postgres) fn work(self, roles: &RoleNames) -> Result<Option<QueueWork<'_>>, DeploymentError> {
        let Some(relay) = roles.additional.first() else { return Ok(None) };
        let (exchange, database) = (self.exchange, self.database(&roles.writer));
        let is_declared = exchange.declared.contains_key(&database);
        let is_drained = match exchange.tables.0.get(&database) {
            Some(Err(failure)) => return Err(Arc::clone(failure).into()),
            Some(Ok(Installed::Foreign)) if is_declared => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
            Some(Ok(Installed::Absent | Installed::Foreign)) | None if !is_declared => return Ok(None),
            Some(Ok(Installed::Absent | Installed::Foreign | Installed::Behind(_))) | None => false,
            Some(Ok(Installed::Current(installation))) => installation.queues.values().all(StoredQueue::is_drained),
        };
        let receives = exchange.receives(&database);
        Ok(Some(QueueWork {
            roles,
            relay,
            definitions: exchange.definitions(&database),
            hindered: exchange.hindered(&database),
            senders: exchange.senders(&database).into_iter().map(str::to_owned).collect(),
            receives,
            is_leaving: !is_declared && is_drained && !receives,
        }))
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

pub(crate) fn uses_messaging<P>(instance: &Instance<P>, record: &Record) -> bool {
    instance.shares.iter().any(|share| share.kind.messages().next().is_some()) || messaging(record).any(|database| *database.instance == *instance.name())
}

pub(crate) fn homes<'definition, P: 'definition>(instances: impl IntoIterator<Item = &'definition Instance<P>>) -> BTreeMap<&'definition str, Database> {
    let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.name(), share)));
    let stored = shares.flat_map(|(instance, share)| {
        let stored = share.kind.messages().filter(|message| message.delivery.is_stored());
        stored.map(move |message| (message.native_name.as_str(), Database { instance: instance.clone().into(), name: share.native_name.clone() }))
    });
    stored.collect()
}

pub(super) fn hindrance(queue: &Address, transfer: &Transfer<'_, Database>) -> Option<String> {
    Some(match transfer {
        Transfer::New | Transfer::Settled | Transfer::Move { .. } | Transfer::Unfinished { .. } => return None,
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
    let declared = requests().filter_map(|request| databases::Database::work(&request.work)).flat_map(|work| {
        let stored = work.messages.iter().filter(|message| message.delivery.is_stored());
        named.get(&work.name).into_iter().flatten().cartesian_product(stored).map(|(database, message)| (database.clone(), [message.native_name.clone()]))
    });
    let withdrawn = requests().filter_map(|request| databases::Message::work(&request.work)).filter_map(|message| Some((located(&state.services, &message.store)?, [message.name.clone()])));
    grouped(declared.chain(withdrawn))
}

pub(super) fn stored(delivery: &Delivery) -> Option<(Vec<String>, QueueStorage)> {
    let kept = |retention: &Duration| PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
    match delivery {
        Delivery::Queue { retention, senders } => Some((senders.values().map(|sender| sender.role.clone()).sorted().collect(), QueueStorage { retention: kept(retention), stream: None })),
        Delivery::Stream { retention, partition, size } => {
            let own = StreamStorage { max_bytes: size.map(|size| size.0), ..StreamStorage::default() };
            let storage = StreamStorage { partition_size: partition.unwrap_or(own.partition_size), ..own };
            Some((Vec::new(), QueueStorage { retention: kept(retention), stream: Some(storage) }))
        }
        Delivery::Forwarded(_) => None,
    }
}

async fn installed(server: &Server<'_>, database: &str) -> Result<Installed, DeploymentError> {
    let mover = engine_role(database, EngineRole::Mover);
    match Box::pin(session(server, database, None, async |connection| Schema::default().installed(connection, Some(&mover)).await)).await {
        Err(failure) if is_gone(&failure) => Ok(Installed::Absent),
        answer => answer,
    }
}

pub(crate) fn is_gone(failure: &DeploymentError) -> bool { matches!(failure, DeploymentError::Postgres(source) if source.code() == Some("3D000")) }
