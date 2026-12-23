use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use itertools::Itertools;
use secrecy::SecretString;
use zirbana::service::ServiceKind;
use zirbana_jobs::PositiveDuration;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{Definition, QueueDefinition, QueueLocation, Role, Routines, Schema, StreamStorage};
use zirbana_placement::catalog::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{Home, Work, spelled};
use zirbana_postgres::Server;
use zirbana_postgres::roles::privileges::{self, SchemaGrant};
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::schema::comparison::SchemaObjects;

use super::postgres::DatabaseRequest;
use crate::DriverError;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

static DECLARED: LazyLock<Definition> = LazyLock::new(|| Schema::default().definition());

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct QueueRequest<'request> {
    pub definitions: &'request [QueueDefinition],
    pub relay_targets: usize,
    pub producers: &'request BTreeMap<String, usize>,
}

impl QueueRequest<'_> {
    pub const NONE: QueueRequest<'static> = QueueRequest { definitions: &[], relay_targets: 0, producers: const { &BTreeMap::new() } };
}

#[derive(Debug, Clone, Default)]
pub struct QueueState {
    pub queues: Vec<QueueDefinition>,
    pub workers: Vec<String>,
    pub producers: Vec<String>,
    pub grantees: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueChange {
    ReconcileSchema { database: String, relay: String },
    Define { database: String, queue: QueueDefinition },
    GrantWorker { database: String, role: String },
    GrantProducer { database: String, role: String },
    RevokeProducer { database: String, role: String },
}

impl QueueChange {
    #[must_use]
    pub fn database(&self) -> &str {
        match self {
            Self::ReconcileSchema { database, .. }
            | Self::Define { database, .. }
            | Self::GrantWorker { database, .. }
            | Self::GrantProducer { database, .. }
            | Self::RevokeProducer { database, .. } => database,
        }
    }

    pub(crate) fn required_role(&self) -> Option<&str> {
        match self {
            Self::ReconcileSchema { relay: role, .. } | Self::GrantWorker { role, .. } | Self::GrantProducer { role, .. } => Some(role),
            Self::Define { .. } | Self::RevokeProducer { .. } => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

#[must_use]
pub fn queue_definitions(queues: &BTreeSet<Work>, streams: &BTreeSet<Work>) -> (Vec<QueueDefinition>, BTreeMap<String, usize>) {
    let (queues, producers): (Vec<_>, Vec<_>) = [(queues, ServiceKind::Queue), (streams, ServiceKind::Stream)]
        .into_iter()
        .flat_map(|(listed, category)| listed.iter().map(move |work| (work, category)))
        .map(|(Work { name, home }, category)| {
            let stream = (category == ServiceKind::Stream).then(StreamStorage::default);
            let (stream, location, producers) = match home {
                Home::Here { retention, partition, senders } => {
                    let stream = stream.map(|storage| StreamStorage { partition_size: partition.unwrap_or(storage.partition_size), ..storage });
                    let producers = senders.iter().map(|(owner, &replicas)| (spelled(owner, ServiceKind::RelationalDatabase), replicas)).collect::<Vec<_>>();
                    let retention = PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
                    (stream, QueueLocation::Local { retention, senders: producers.iter().map(|(role, _)| role.clone()).sorted().collect() }, producers)
                }
                Home::There(app) => (stream, QueueLocation::Remote { app: app.name().to_string() }, Vec::new()),
            };
            (QueueDefinition { name: spelled(name, category), stream, location }, producers)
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

pub fn roles(database: &str, definitions: &[QueueDefinition]) -> impl Iterator<Item = String> {
    let relay = (!definitions.is_empty()).then(|| engine_role(database, EngineRole::Mover));
    relay.into_iter().chain(producers(definitions).into_iter().map(str::to_owned))
}

pub fn logins<'request>(requests: &'request [DatabaseRequest<'request>]) -> Vec<LoginSpec<'request>> {
    let databases = requests.iter().map(|request| request.spelling).collect::<BTreeSet<_>>();
    let relays = requests.iter().filter(|request| !request.queues.definitions.is_empty()).flat_map(|request| {
        let direct_connections = 2 + request.queues.relay_targets.max(1) as u64;
        request.roles.additional.iter().map(move |role| LoginSpec { role, direct_connections, pooled_clients: BTreeMap::from([(request.spelling, 1)]) })
    });
    let destinations = requests.iter().flat_map(|request| {
        producers(request.queues.definitions).into_iter().map(move |role| {
            let replicas = request.queues.producers.get(role).copied().unwrap_or_default() as u64;
            (role, (request.spelling, replicas.saturating_mul(u64::from(Postgres::DEFAULT_POOL_CONNECTIONS))))
        })
    });
    let senders = destinations.filter(|(role, _)| !databases.contains(role)).into_group_map();
    let senders = senders.into_iter().sorted_by_key(|(role, _)| *role).map(|(role, clients)| LoginSpec { role, direct_connections: 1, pooled_clients: clients.into_iter().collect() });
    relays.chain(senders).collect()
}

fn declared() -> SchemaObjects<'static> {
    let Definition { name, types, tables, indexes, routines, rows } = &*DECLARED;
    SchemaObjects { name, types, tables, indexes, routines, rows }
}

const fn grant(role: Role) -> SchemaGrant<'static> {
    let Some(held) = role.privileges() else { return SchemaGrant { schema: SCHEMA, tables: &[], sequences: &[], routines: privileges::Routines::Named(&[]) } };
    let routines = match held.routines {
        Routines::All => privileges::Routines::All,
        Routines::Named(names) => privileges::Routines::Named(names),
    };
    SchemaGrant { schema: SCHEMA, tables: held.tables, sequences: held.sequences, routines }
}

const WORKER: SchemaGrant<'static> = grant(Role::Worker);
const PRODUCER: SchemaGrant<'static> = grant(Role::Producer);

// --- [PLANNING]

pub(crate) async fn plan(server: &Server<'_>, request: &DatabaseRequest<'_>, exists: bool) -> Result<Vec<QueueChange>, DriverError> {
    let database = request.spelling;
    if request.queues.definitions.is_empty() {
        return Ok(Vec::new());
    }
    let is_current = if exists { server.has_current_schema(database, &declared()).await? == Some(true) } else { false };
    let observed = if is_current {
        let (queues, state) = server
            .endpoints
            .with_session(database, async |connection| {
                let queues = Schema::default().queues(&mut *connection).await;
                let workers = WORKER.holders(&mut *connection, database).await?;
                let producers = PRODUCER.holders(&mut *connection, database).await?;
                let grantees = PRODUCER.grantees(&mut *connection, database, server.owner).await?;
                Ok((queues, QueueState { queues: Vec::new(), workers, producers, grantees }))
            })
            .await?;
        Some(QueueState { queues: queues.map_err(|source| DriverError::Queues { database: database.to_owned(), source })?, ..state })
    } else {
        None
    };
    Ok(changes(&request.roles, request.queues.definitions, observed.as_ref()))
}

#[must_use]
pub fn changes(names: &RoleNames, wanted: &[QueueDefinition], observed: Option<&QueueState>) -> Vec<QueueChange> {
    let database = || names.writer.clone();
    let absent = QueueState::default();
    let held = observed.unwrap_or(&absent);
    let expected = producers(wanted);
    let own = names.iter().collect::<BTreeSet<_>>();
    let installed = names.additional.first().filter(|_| observed.is_none()).map(|relay| QueueChange::ReconcileSchema { database: database(), relay: relay.clone() });
    let defined = wanted.iter().filter(|queue| !held.queues.contains(queue)).map(|queue| QueueChange::Define { database: database(), queue: queue.clone() });
    let worked = (!held.workers.contains(&names.writer)).then(|| QueueChange::GrantWorker { database: database(), role: names.writer.clone() });
    let former = held.grantees.iter().filter(|role| !expected.contains(role.as_str()) && !own.contains(role.as_str()));
    let revoked = former.map(|role| QueueChange::RevokeProducer { database: database(), role: role.clone() });
    let granted = expected.iter().filter(|role| !held.producers.iter().any(|holder| holder == *role)).map(|role| QueueChange::GrantProducer { database: database(), role: (*role).to_owned() });
    installed.into_iter().chain(defined).chain(worked).chain(revoked).chain(granted).collect()
}

// --- [EXECUTION]

pub(crate) async fn apply(server: &Server<'_>, change: &QueueChange, relay_password: impl Fn(&str) -> Result<SecretString, DriverError>) -> Result<(), DriverError> {
    match change {
        QueueChange::ReconcileSchema { database, relay } => Ok(server.reconcile_schema(database, relay, &relay_password(relay)?, &declared()).await?),
        QueueChange::Define { database, queue } => {
            let defined = server.endpoints.with_session(database, async |connection| Ok(Schema::default().define(connection, queue).await)).await?;
            defined.map_err(|source| DriverError::Queues { database: database.clone(), source })
        }
        QueueChange::GrantWorker { database, role } => Ok(server.endpoints.with_session(database, async |connection| WORKER.grant(connection, database, role).await).await?),
        QueueChange::GrantProducer { database, role } => Ok(server.endpoints.with_session(database, async |connection| PRODUCER.grant(connection, database, role).await).await?),
        QueueChange::RevokeProducer { database, role } => Ok(server.endpoints.with_session(database, async |connection| PRODUCER.revoke(connection, database, role).await).await?),
    }
}
