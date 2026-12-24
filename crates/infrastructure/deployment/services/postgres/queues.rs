use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use backon::{ExponentialBuilder, Retryable};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use zirbana::hosting::ServiceKind;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{Definition, Privileges, QueueDefinition, QueueLocation, RelayWork, RemoteDatabase, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, MessageBinding, Share, resource_name};
use zirbana_postgres::roles::privileges::SchemaGrant;
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::schema::comparison::reconcile_owned;
use zirbana_postgres::{PostgresError, Server};

use super::DatabaseRequest;
use crate::DeploymentError;
use crate::worker::QueueActivity;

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
    writer_has_excess_privileges: bool,
    worker_work: bool,
}

#[derive(Debug)]
pub(super) enum QueuePlan {
    Reconcile { roles: RoleNames, wanted: Vec<QueueDefinition>, activity: QueueActivity },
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
    RecordDestination { queue: String, app: String, database: RemoteDatabase },
    Retire { queue: String },
    Define { queue: QueueDefinition },
    GrantWorker { role: String },
    GrantProducer { role: String },
    RestrictWriter { role: String },
    RevokeWriter { role: String },
    RevokeProducer { role: String },
}

impl QueueChange {
    pub(super) fn required_role(&self) -> Option<&str> {
        match self {
            Self::GrantWorker { role } | Self::GrantProducer { role } => Some(role),
            Self::RecordDestination { .. } | Self::Retire { .. } | Self::Define { .. } | Self::RestrictWriter { .. } | Self::RevokeWriter { .. } | Self::RevokeProducer { .. } => None,
        }
    }

    const fn changes_queue(&self) -> bool { matches!(self, Self::RecordDestination { .. } | Self::Retire { .. } | Self::Define { .. }) }

    const fn restricts_writer(&self) -> bool { matches!(self, Self::RestrictWriter { .. } | Self::RevokeWriter { .. }) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

impl QueueRequest {
    pub(crate) fn resolve(
        database: &str,
        queues: &BTreeSet<MessageBinding>,
        streams: &BTreeSet<MessageBinding>,
        bindings: &Bindings<'_, ServiceEngine>,
        relay_targets: usize,
    ) -> Result<Self, DeploymentError> {
        let (definitions, producers): (Vec<_>, Vec<_>) = [(queues, ServiceKind::Queue), (streams, ServiceKind::Stream)]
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
                    DeliveryMode::Forwarded(app) => {
                        let (instance, share) = bindings.work_database(name).ok_or_else(|| DeploymentError::MissingReceiver { queue: name.clone(), database: database.to_owned() })?;
                        let home = RemoteDatabase { instance: instance.name().to_string(), name: share.native_name.clone() };
                        let destination = RemoteQueue { app: app.name().to_string(), database: Some(home) };
                        (stream, QueueLocation::Remote { destination, senders: vec![database.to_owned()] }, Vec::new())
                    }
                };
                Ok::<_, DeploymentError>((QueueDefinition { name: resource_name(name, category), stream, location }, producers))
            })
            .process_results(|requests| requests.unzip())?;
        Ok(Self { definitions, relay_targets, producers: producers.into_iter().flatten().collect() })
    }
}

fn producers(definitions: &[QueueDefinition]) -> BTreeSet<&str> {
    let local = definitions.iter().filter_map(|queue| match &queue.location {
        QueueLocation::Local { senders, .. } => Some(senders),
        QueueLocation::Remote { .. } => None,
    });
    local.flatten().map(String::as_str).collect()
}

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    let senders = share.kind.messages().filter_map(|work| match &work.delivery {
        DeliveryMode::Stored { senders, .. } => Some(senders.keys()),
        DeliveryMode::Forwarded(_) => None,
    });
    relay.into_iter().chain(senders.flatten().map(|owner| resource_name(owner, ServiceKind::RelationalDatabase))).unique()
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

const fn grant(Privileges { tables, sequences, routines }: Privileges) -> SchemaGrant<'static> { SchemaGrant { schema: SCHEMA, tables, sequences, routines } }

const WORKER: SchemaGrant<'static> = grant(Privileges::WORKER);
const PRODUCER: SchemaGrant<'static> = grant(Privileges::PRODUCER);

// --- [PLANNING]

pub(super) async fn plan(server: &Server<'_>, roles: &RoleNames, wanted: &[QueueDefinition], exists: bool, activity: &QueueActivity) -> Result<QueuePlan, DeploymentError> {
    let current = if exists { server.has_current_schema(&roles.writer, &DECLARED.schema_objects()).await } else { Ok(None) };
    match current {
        Ok(Some(true)) => {
            let (held, relay) = server.endpoints.with_session(&roles.writer, async |connection| Ok(observed(connection, server.owner, roles).await)).await??;
            let retain_relay = relay.local || !relay.outbound.is_empty() || !relay.receivers.is_empty() || !held.queues.is_empty();
            Ok(QueuePlan::Change { changes: changes(roles, wanted, &held, activity), retain_relay })
        }
        Ok(None) | Err(PostgresError::UnmanagedSchema { .. }) if wanted.is_empty() => Ok(QueuePlan::Change { changes: Vec::new(), retain_relay: false }),
        Ok(Some(false) | None) => Ok(QueuePlan::Reconcile { roles: roles.clone(), wanted: wanted.to_vec(), activity: activity.clone() }),
        Err(error) => Err(error.into()),
    }
}

async fn observed(connection: &mut PgConnection, owner: &str, roles: &RoleNames) -> Result<(Observed, RelayWork), DeploymentError> {
    let schema = Schema::default();
    let database = &roles.writer;
    let failed = |source| DeploymentError::Queues { database: database.to_owned(), source };
    let workers = WORKER.holders(connection).await.map_err(PostgresError::from)?;
    let producers = PRODUCER.holders(connection).await.map_err(PostgresError::from)?;
    let grantees = PRODUCER.grantees(connection, owner).await.map_err(PostgresError::from)?;
    let writer_has_excess_privileges = PRODUCER.has_excess_object_privileges(connection, database).await.map_err(PostgresError::from)?;
    let queues = schema.queues(&mut *connection).await.map_err(failed)?;
    let worker_work = schema.has_worker_work(&mut *connection).await.map_err(failed)?;
    let relay = schema.relay_work(connection).await.map_err(failed)?;
    Ok((Observed { queues, workers, producers, grantees, writer_has_excess_privileges, worker_work }, relay))
}

fn changes(names: &RoleNames, wanted: &[QueueDefinition], held: &Observed, activity: &QueueActivity) -> Vec<QueueChange> {
    let receives = activity.draining || wanted.iter().any(|queue| matches!(queue.location, QueueLocation::Local { .. })) || held.worker_work;
    let sends = wanted.iter().any(|queue| matches!(&queue.location, QueueLocation::Remote { senders, .. } if senders.contains(&names.writer)));
    let expected = producers(wanted).into_iter().chain(sends.then_some(names.writer.as_str())).collect::<BTreeSet<_>>();
    let own = names.iter().collect::<BTreeSet<_>>();
    let destinations = activity.previous_destinations.iter().map(|(queue, (app, database))| QueueChange::RecordDestination { queue: queue.clone(), app: app.clone(), database: database.clone() });
    let retired = held.queues.iter().filter(|queue| !wanted.iter().any(|wanted| queue.name == wanted.name)).map(|queue| QueueChange::Retire { queue: queue.name.clone() });
    let defined = wanted.iter().filter(|queue| !held.queues.contains(queue)).map(|queue| QueueChange::Define { queue: queue.clone() });
    let worked = (receives && !held.workers.contains(&names.writer)).then(|| QueueChange::GrantWorker { role: names.writer.clone() });
    let restricted = (!receives && held.writer_has_excess_privileges).then(|| QueueChange::RestrictWriter { role: names.writer.clone() });
    let removed = (!receives && !sends && held.grantees.contains(&names.writer)).then(|| QueueChange::RevokeWriter { role: names.writer.clone() });
    let former = held.grantees.iter().filter(|role| !expected.contains(role.as_str()) && !own.contains(role.as_str()));
    let revoked = former.map(|role| QueueChange::RevokeProducer { role: role.clone() });
    let granted = expected
        .iter()
        .copied()
        .filter(|role| !receives || *role != names.writer.as_str())
        .filter(|role| !held.producers.iter().any(|holder| holder.as_str() == *role))
        .map(|role| QueueChange::GrantProducer { role: role.to_owned() });
    destinations.chain(retired).chain(defined).chain(worked).chain(restricted).chain(removed).chain(revoked).chain(granted).collect()
}

// --- [EXECUTION]

pub(super) async fn apply(server: &Server<'_>, database: &str, plan: &QueuePlan, ready: impl Fn(&str) -> bool) -> Result<(), DeploymentError> {
    if matches!(plan, QueuePlan::Change { changes, .. } if changes.is_empty()) {
        return Ok(());
    }
    let failed = |source| DeploymentError::Queues { database: database.to_owned(), source };
    let attempt = async || {
        server
            .endpoints
            .with_session(database, async |connection| {
                Ok(async {
                    let mut transaction = connection.begin().await.map_err(PostgresError::from)?;
                    let refreshed;
                    let changes = match plan {
                        QueuePlan::Reconcile { roles, wanted, activity } => {
                            let Some(relay) = roles.additional.first().filter(|relay| ready(relay)) else { return Ok(()) };
                            Box::pin(reconcile_owned(&mut transaction, relay, &DECLARED.schema_objects())).await?;
                            let (held, _) = observed(&mut transaction, server.owner, roles).await?;
                            refreshed = changes(roles, wanted, &held, activity);
                            &refreshed
                        }
                        QueuePlan::Change { changes, .. } => changes,
                    };
                    if !changes.iter().filter_map(QueueChange::required_role).all(&ready) {
                        return Ok(());
                    }
                    let schema = Schema::default();
                    let (declarations, access): (Vec<_>, Vec<_>) = changes.iter().partition(|change| change.changes_queue());
                    for change in declarations {
                        apply_change(&mut transaction, database, &schema, change).await.map_err(failed)?;
                    }
                    let retain_worker = access.iter().any(|change| change.restricts_writer()) && schema.has_worker_work(&mut *transaction).await.map_err(failed)?;
                    for change in access.into_iter().filter(|change| !retain_worker || !change.restricts_writer()) {
                        apply_change(&mut transaction, database, &schema, change).await.map_err(failed)?;
                    }
                    transaction.commit().await.map_err(PostgresError::from)?;
                    Ok::<_, DeploymentError>(())
                }
                .await)
            })
            .await?
    };
    let blocked = |failure: &DeploymentError| {
        matches!(failure, DeploymentError::Postgres(failure)
            if failure.query().and_then(sqlx::Error::as_database_error).and_then(sqlx::error::DatabaseError::code).as_deref() == Some("55P03"))
    };
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(blocked).await
}

async fn apply_change(connection: &mut PgConnection, database_name: &str, schema: &Schema, change: &QueueChange) -> Result<(), JobsError> {
    match change {
        QueueChange::RecordDestination { queue, app, database } => schema.record_destination(connection, queue, app, database).await,
        QueueChange::Retire { queue } => schema.retire(connection, queue).await.map(drop),
        QueueChange::Define { queue } => schema.define(connection, queue).await,
        QueueChange::GrantWorker { role } => Ok(WORKER.grant(connection, database_name, role).await?),
        QueueChange::GrantProducer { role } => Ok(PRODUCER.grant(connection, database_name, role).await?),
        QueueChange::RestrictWriter { role } => Ok(PRODUCER.revoke_excess_object_privileges(connection, role).await?),
        QueueChange::RevokeWriter { role } => Ok(PRODUCER.revoke_in_schema(connection, role).await?),
        QueueChange::RevokeProducer { role } => Ok(PRODUCER.revoke(connection, database_name, role).await?),
    }
}
