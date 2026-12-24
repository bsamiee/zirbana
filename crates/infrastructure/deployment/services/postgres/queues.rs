use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use zirbana::hosting::ServiceKind;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{Definition, Privileges, QueueDefinition, QueueLocation, RemoteDatabase, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, MessageBinding, Share, resource_name};
use zirbana_postgres::databases::ChangeTarget;
use zirbana_postgres::roles::privileges::SchemaGrant;
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::schema::comparison::{is_current, reconcile_owned};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{PostgresError, Server, docker};

use super::DatabaseRequest;
use crate::DriverError;
use crate::record::Instance;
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

#[derive(Debug)]
pub(super) struct QueueWork<'request> {
    roles: &'request RoleNames,
    wanted: &'request [QueueDefinition],
    activity: Option<&'request QueueActivity>,
    is_current: bool,
    retains_relay: bool,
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
    ) -> Result<Self, DriverError> {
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
                        let (instance, share) = bindings.work_database(name).ok_or_else(|| DriverError::MissingReceiver { queue: name.clone(), database: database.to_owned() })?;
                        let home = RemoteDatabase { instance: instance.name().to_string(), name: share.native_name.clone() };
                        let destination = RemoteQueue { app: app.name().to_string(), database: Some(home) };
                        (stream, QueueLocation::Remote { destination, senders: vec![database.to_owned()] }, Vec::new())
                    }
                };
                Ok::<_, DriverError>((QueueDefinition { name: resource_name(name, category), stream, location }, producers))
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

fn relay_login(roles: &RoleNames, targets: usize) -> Option<LoginSpec<'_>> {
    let direct_connections = 2 + targets.max(1) as u64;
    roles.additional.first().map(|role| LoginSpec { role, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]) })
}

const fn grant(Privileges { tables, sequences, routines }: Privileges) -> SchemaGrant<'static> { SchemaGrant { schema: SCHEMA, tables, sequences, routines } }

const WORKER: SchemaGrant<'static> = grant(Privileges::WORKER);
const PRODUCER: SchemaGrant<'static> = grant(Privileges::PRODUCER);

// --- [PLANNING]

pub(super) async fn review<'request>(
    server: &docker::Server<'_>,
    (desired, recorded): (&'request [DatabaseRequest<'request>], &'request BTreeMap<String, RoleNames>),
    stored: &Instance,
    live: &LiveState,
    activity: &'request BTreeMap<String, QueueActivity>,
) -> Result<(BTreeMap<&'request str, QueueWork<'request>>, BTreeMap<&'request str, DriverError>), PostgresError> {
    let homes = recorded.iter().filter_map(|(database, roles)| {
        let held = live.databases.get(database);
        let wanted = desired.iter().find(|request| request.native_name == database).map_or(&[][..], |request| &request.queues.definitions);
        let has_relay = roles.additional.first().is_some_and(|relay| stored.share_secret(relay, Generated::Password).is_some());
        (!wanted.is_empty() || has_relay && held.is_some_and(|state| state.is_marked)).then_some((database.as_str(), roles, wanted, held.is_some()))
    });
    let reviewed = server.administer(async |administered| {
        let reviewing = stream::iter(homes).map(async |(database, roles, wanted, exists)| {
            let observed = async {
                let current = if exists { administered.endpoints.with_session(database, async |connection| is_current(connection, &DECLARED.schema_objects()).await).await } else { Ok(None) };
                let is_current = match current {
                    Ok(None) | Err(PostgresError::UnmanagedSchema { .. }) if wanted.is_empty() => return Ok(None),
                    current => current? == Some(true),
                };
                let held = administered.endpoints.with_session(database, async |connection| Ok(retained(connection).await));
                let retains_relay = !is_current || held.await?.map_err(|source| DriverError::Queues { database: database.to_owned(), source })?;
                Ok(Some((database, QueueWork { roles, wanted, activity: activity.get(database), is_current, retains_relay })))
            };
            observed.await.map_err(|source: DriverError| Box::new((database, source))).transpose()
        });
        Ok::<_, PostgresError>(reviewing.buffered(administered.concurrency.get()).filter_map(core::future::ready).collect::<Vec<_>>().await)
    });
    let (work, unread): (_, Vec<_>) = reviewed.await?.into_iter().partition_result();
    Ok((work, unread.into_iter().map(|failed| *failed).collect()))
}

async fn retained(connection: &mut PgConnection) -> Result<bool, JobsError> {
    let schema = Schema::default();
    let relay = schema.relay_work(&mut *connection).await?;
    Ok(relay.local || !relay.outbound.is_empty() || !relay.receivers.is_empty() || !schema.queues(connection).await?.is_empty())
}

pub(super) fn retained_logins<'request>(work: &BTreeMap<&str, QueueWork<'request>>, live: &LiveState) -> impl Iterator<Item = LoginSpec<'request>> {
    work.values().filter(|work| work.wanted.is_empty() && work.retains_relay).filter_map(|work| {
        let held = work.roles.additional.first().and_then(|role| live.roles.get(role)).and_then(|role| role.connection_limit).unwrap_or_default();
        relay_login(work.roles, usize::try_from(held.saturating_sub(2)).unwrap_or_default())
    })
}

// --- [EXECUTION]

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, is_ready: &(dyn Fn(ChangeTarget<'_>) -> bool + Sync)) -> Result<(), DriverError> {
    let QueueWork { roles, wanted, activity, is_current, .. } = *work;
    let writer = roles.writer.as_str();
    let sends = wanted.iter().any(|queue| matches!(&queue.location, QueueLocation::Remote { senders, .. } if senders.iter().any(|sender| sender == writer)));
    let expected = producers(wanted).into_iter().chain(sends.then_some(writer)).collect::<BTreeSet<_>>();
    let Some(relay) = roles.additional.first().filter(|relay| expected.iter().copied().chain([writer, relay.as_str()]).all(|role| is_ready(ChangeTarget::Role(role)))) else { return Ok(()) };
    let schema = Schema::default();
    let changed = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        if !is_current {
            Box::pin(reconcile_owned(&mut transaction, relay, &DECLARED.schema_objects())).await.map_err(|source| JobsError::Schema { schema: SCHEMA.to_owned(), source: source.into() })?;
        }
        for (queue, (app, destination)) in activity.into_iter().flat_map(|activity| &activity.previous_destinations) {
            schema.record_destination(&mut *transaction, queue, app, destination).await?;
        }
        let held = schema.queues(&mut *transaction).await?;
        for retired in held.iter().filter(|queue| !wanted.iter().any(|wanted| wanted.name == queue.name)) {
            schema.retire(&mut *transaction, &retired.name).await?;
        }
        for defined in wanted.iter().filter(|queue| !held.contains(queue)) {
            schema.define(&mut *transaction, defined).await?;
        }
        let is_declared = activity.is_some_and(|activity| activity.draining) || wanted.iter().any(|queue| matches!(queue.location, QueueLocation::Local { .. }));
        let receives = is_declared || schema.has_worker_work(&mut *transaction).await?;
        let grantees = PRODUCER.grantees(&mut transaction, server.owner).await?;
        for former in grantees.iter().filter(|role| !expected.contains(role.as_str()) && !roles.iter().any(|own| own == *role)) {
            PRODUCER.revoke(&mut transaction, database, former).await?;
        }
        if !receives {
            PRODUCER.revoke_excess_object_privileges(&mut transaction, writer).await?;
        }
        if !receives && !sends && grantees.iter().any(|role| role == writer) {
            PRODUCER.revoke_in_schema(&mut transaction, writer).await?;
        }
        let (workers, senders) = (WORKER.holders(&mut transaction).await?, PRODUCER.holders(&mut transaction).await?);
        let granted = expected.iter().filter(|role| !receives || **role != writer).map(|&role| (PRODUCER, role, &senders)).chain(receives.then_some((WORKER, writer, &workers)));
        for (access, role, _) in granted.filter(|(_, role, holders)| !holders.iter().any(|holder| holder == role)) {
            access.grant(&mut transaction, database, role).await?;
        }
        Ok(transaction.commit().await?)
    };
    let attempt =
        async || server.endpoints.with_session(database, async |connection| Ok(changed(connection).await)).await?.map_err(|source| DriverError::Queues { database: database.to_owned(), source });
    let is_blocked = |failure: &DriverError| matches!(failure, DriverError::Queues { source: JobsError::Schema { source, .. }, .. } if source.code() == Some("55P03"));
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
