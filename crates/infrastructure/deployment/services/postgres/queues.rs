use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use itertools::Itertools;
use secrecy::SecretString;
use zirbana::hosting::ServiceKind;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{Definition, Privileges, QueueDefinition, QueueLocation, RelayWork, Schema, StreamStorage};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, MessageBinding, resource_name};
use zirbana_postgres::Server;
use zirbana_postgres::roles::privileges::SchemaGrant;
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::schema::comparison::SchemaObjects;

use super::DatabaseRequest;
use crate::{DriverError, RecordError};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

static DECLARED: LazyLock<Definition> = LazyLock::new(|| Schema::default().definition());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct QueueRequest {
    pub(crate) definitions: Vec<QueueDefinition>,
    pub(crate) relay_targets: usize,
    pub(crate) producers: BTreeMap<String, usize>,
}

struct Observed {
    queues: Vec<QueueDefinition>,
    workers: Vec<String>,
    producers: Vec<String>,
    grantees: Vec<String>,
}

#[derive(Debug)]
pub(super) enum QueuePlan {
    Reconcile { roles: RoleNames, wanted: Vec<QueueDefinition> },
    Change { changes: Vec<QueueChange>, retain_relay: bool },
}

impl QueuePlan {
    pub(super) const fn retains_relay(&self) -> bool {
        match self {
            Self::Reconcile { .. } => true,
            Self::Change { retain_relay, .. } => *retain_relay,
        }
    }
}

#[derive(Debug)]
pub(super) enum QueueChange {
    Retire { queue: String },
    Define { queue: QueueDefinition },
    GrantWorker { role: String },
    GrantProducer { role: String },
    RevokeProducer { role: String },
}

impl QueueChange {
    pub(super) fn required_role(&self) -> Option<&str> {
        match self {
            Self::GrantWorker { role } | Self::GrantProducer { role } => Some(role),
            Self::Retire { .. } | Self::Define { .. } | Self::RevokeProducer { .. } => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

pub(crate) fn queue_definitions(queues: &BTreeSet<MessageBinding>, streams: &BTreeSet<MessageBinding>) -> (Vec<QueueDefinition>, BTreeMap<String, usize>) {
    let (queues, producers): (Vec<_>, Vec<_>) = [(queues, ServiceKind::Queue), (streams, ServiceKind::Stream)]
        .into_iter()
        .flat_map(|(listed, category)| listed.iter().map(move |work| (work, category)))
        .map(|(MessageBinding { name, delivery }, category)| {
            let stream = (category == ServiceKind::Stream).then(StreamStorage::default);
            let (stream, location, producers) = match delivery {
                DeliveryMode::Stored { retention, partition, size, senders } => {
                    let stream = stream.map(|storage| StreamStorage { partition_size: partition.unwrap_or(storage.partition_size), max_bytes: size.map(|size| size.0) });
                    let producers = senders.iter().map(|(owner, &replicas)| (resource_name(owner, ServiceKind::RelationalDatabase), replicas)).collect::<Vec<_>>();
                    let retention = PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
                    (stream, QueueLocation::Local { retention, senders: producers.iter().map(|(role, _)| role.clone()).sorted().collect() }, producers)
                }
                DeliveryMode::Forwarded(app) => (stream, QueueLocation::Remote { app: app.name().to_string() }, Vec::new()),
            };
            (QueueDefinition { name: resource_name(name, category), stream, location }, producers)
        })
        .unzip();
    (queues, producers.into_iter().flatten().collect())
}

fn producers(definitions: &[QueueDefinition]) -> BTreeSet<&str> {
    let local = definitions.iter().filter_map(|queue| match &queue.location {
        QueueLocation::Local { senders, .. } => Some(senders),
        QueueLocation::Remote { .. } => None,
    });
    local.flatten().map(String::as_str).collect()
}

pub(crate) fn roles(database: &str, definitions: &[QueueDefinition]) -> impl Iterator<Item = String> {
    let relay = (!definitions.is_empty()).then(|| engine_role(database, EngineRole::Mover));
    relay.into_iter().chain(producers(definitions).into_iter().map(str::to_owned))
}

pub(super) fn logins<'request>(requests: &'request [DatabaseRequest<'request>]) -> Vec<LoginSpec<'request>> {
    let databases = requests.iter().map(|request| request.native_name).collect::<BTreeSet<_>>();
    let relays = requests.iter().filter(|request| !request.queues.definitions.is_empty()).filter_map(|request| relay_login(&request.roles, request.queues.relay_targets));
    let destinations = requests.iter().flat_map(|request| {
        producers(&request.queues.definitions).into_iter().map(move |role| {
            let replicas = request.queues.producers.get(role).copied().unwrap_or_default() as u64;
            (role, (request.native_name, replicas.saturating_mul(u64::from(Postgres::DEFAULT_POOL_CONNECTIONS))))
        })
    });
    let senders = destinations.filter(|(role, _)| !databases.contains(role)).into_group_map();
    let senders = senders.into_iter().sorted_by_key(|(role, _)| *role).map(|(role, clients)| LoginSpec { role, direct_connections: 1, pooled_clients: clients.into_iter().collect() });
    relays.chain(senders).collect()
}

pub(super) fn relay_login(roles: &RoleNames, targets: usize) -> Option<LoginSpec<'_>> {
    let direct_connections = 2 + targets.max(1) as u64;
    roles.additional.first().map(|role| LoginSpec { role, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]) })
}

fn declared() -> SchemaObjects<'static> {
    let Definition { name, types, tables, indexes, routines, rows } = &*DECLARED;
    SchemaObjects { name, types, tables, indexes, routines, rows, .. }
}

const fn grant(Privileges { tables, sequences, routines }: Privileges) -> SchemaGrant<'static> { SchemaGrant { schema: SCHEMA, tables, sequences, routines } }

const WORKER: SchemaGrant<'static> = grant(Privileges::WORKER);
const PRODUCER: SchemaGrant<'static> = grant(Privileges::PRODUCER);

// --- [PLANNING]

pub(super) async fn plan(server: &Server<'_>, roles: &RoleNames, wanted: &[QueueDefinition], exists: bool) -> Result<QueuePlan, DriverError> {
    let current = if exists { server.has_current_schema(&roles.writer, &declared()).await? } else { None };
    match current {
        Some(true) => {
            let (held, relay) = observed(server, &roles.writer).await?;
            let retain_relay = relay.local || !relay.outbound.is_empty() || !relay.receivers.is_empty() || !held.queues.is_empty();
            Ok(QueuePlan::Change { changes: changes(roles, wanted, &held), retain_relay })
        }
        None if wanted.is_empty() => Ok(QueuePlan::Change { changes: Vec::new(), retain_relay: false }),
        Some(false) | None => Ok(QueuePlan::Reconcile { roles: roles.clone(), wanted: wanted.to_vec() }),
    }
}

async fn observed(server: &Server<'_>, database: &str) -> Result<(Observed, RelayWork), DriverError> {
    let schema = Schema::default();
    server
        .endpoints
        .with_session(database, async |connection| {
            let workers = WORKER.holders(&mut *connection).await?;
            let producers = PRODUCER.holders(&mut *connection).await?;
            let grantees = PRODUCER.grantees(&mut *connection, server.owner).await?;
            let queues = schema.queues(&mut *connection).await;
            let relay = schema.relay_work(&mut *connection).await;
            Ok(queues.and_then(|queues| relay.map(|relay| (Observed { queues, workers, producers, grantees }, relay))))
        })
        .await?
        .map_err(|source| DriverError::Queues { database: database.to_owned(), source })
}

fn changes(names: &RoleNames, wanted: &[QueueDefinition], held: &Observed) -> Vec<QueueChange> {
    let expected = producers(wanted);
    let own = names.iter().collect::<BTreeSet<_>>();
    let retired = held.queues.iter().filter(|queue| !wanted.iter().any(|wanted| queue.name == wanted.name)).map(|queue| QueueChange::Retire { queue: queue.name.clone() });
    let defined = wanted.iter().filter(|queue| !held.queues.contains(queue)).map(|queue| QueueChange::Define { queue: queue.clone() });
    let worked = (!wanted.is_empty() && !held.workers.contains(&names.writer)).then(|| QueueChange::GrantWorker { role: names.writer.clone() });
    let former = held.grantees.iter().filter(|role| !expected.contains(role.as_str()) && !own.contains(role.as_str()));
    let revoked = former.map(|role| QueueChange::RevokeProducer { role: role.clone() });
    let granted = expected.iter().filter(|role| !held.producers.iter().any(|holder| holder == *role)).map(|role| QueueChange::GrantProducer { role: (*role).to_owned() });
    retired.chain(defined).chain(worked).chain(revoked).chain(granted).collect()
}

// --- [EXECUTION]

pub(super) async fn apply<'record>(
    server: &Server<'_>,
    database: &str,
    plan: &QueuePlan,
    relay_password: impl Fn(&str) -> Result<&'record SecretString, RecordError>,
    ready: impl Fn(&str) -> bool,
) -> Result<(), DriverError> {
    let refreshed;
    let changes = match plan {
        QueuePlan::Reconcile { roles, wanted } => {
            let Some(relay) = roles.additional.first().filter(|relay| ready(relay)) else { return Ok(()) };
            Box::pin(server.reconcile_schema(database, relay, relay_password(relay)?, &declared())).await?;
            let (held, _) = observed(server, database).await?;
            refreshed = changes(roles, wanted, &held);
            &refreshed
        }
        QueuePlan::Change { changes, .. } => changes,
    };
    for change in changes.iter().filter(|change| change.required_role().is_none_or(&ready)) {
        apply_change(server, database, change).await?;
    }
    Ok(())
}

async fn apply_change(server: &Server<'_>, database: &str, change: &QueueChange) -> Result<(), DriverError> {
    let failed = |source| DriverError::Queues { database: database.to_owned(), source };
    match change {
        QueueChange::Retire { queue } => {
            let retired = server.endpoints.with_session(database, async |connection| Ok(Schema::default().retire(connection, queue).await)).await?;
            retired.map(drop).map_err(failed)
        }
        QueueChange::Define { queue } => {
            let defined = server.endpoints.with_session(database, async |connection| Ok(Schema::default().define(connection, queue).await)).await?;
            defined.map_err(failed)
        }
        QueueChange::GrantWorker { role } => Ok(server.endpoints.with_session(database, async |connection| Ok(WORKER.grant(connection, database, role).await?)).await?),
        QueueChange::GrantProducer { role } => Ok(server.endpoints.with_session(database, async |connection| Ok(PRODUCER.grant(connection, database, role).await?)).await?),
        QueueChange::RevokeProducer { role } => Ok(server.endpoints.with_session(database, async |connection| Ok(PRODUCER.revoke(connection, database, role).await?)).await?),
    }
}
