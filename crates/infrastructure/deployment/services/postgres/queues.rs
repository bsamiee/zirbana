use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, Transaction};
use zirbana::reference::Kind;
use zirbana_jobs::postgres::schema::{Installed, QueueDefinition, QueueLocation, Schema, StoredQueue, StreamStorage};
use zirbana_jobs::postgres::{OutboxRelay, Postgres};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, DirectSender, MessageBinding, Share};
use zirbana_postgres::databases::{Claim, LiveState};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::roles::privileges::grant_schema;
use zirbana_postgres::{PostgresError, Server};

use super::DatabaseRequest;
use crate::DeploymentError;
use crate::continuity::Database;
use crate::services::postgres::queues::relays::Transfers;
use crate::state::record::Instance;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod operator;
pub(crate) mod relays;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct QueueWork<'request> {
    roles: &'request RoleNames,
    relay: &'request str,
    wanted: &'request [QueueDefinition],
    is_draining: bool,
    is_drained: bool,
    runs_schedules: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

pub(crate) fn definitions<P>(database: &str, queues: &BTreeSet<MessageBinding>, streams: &BTreeSet<MessageBinding>, bindings: &Bindings<'_, P>) -> Result<Vec<QueueDefinition>, DeploymentError> {
    queues
        .iter()
        .chain(streams)
        .map(|MessageBinding { name, native_name, delivery }| {
            let is_stream = name.kind() == Kind::Stream;
            let (senders, location) = match delivery {
                DeliveryMode::Stored { retention, partition, size, senders } => {
                    let stream = is_stream.then(|| StreamStorage { partition_size: partition.unwrap_or_else(|| StreamStorage::default().partition_size), max_bytes: size.map(|size| size.0) });
                    let retention = PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
                    (senders.values().map(|sender| sender.role.clone()).sorted().collect(), QueueLocation::Local { retention, stream })
                }
                DeliveryMode::Forwarded(app) => {
                    let (instance, share) = bindings
                        .work_database(name)
                        .ok_or_else(|| DeploymentError::Resource { address: Box::new(name.clone()), reason: format!("has no receiving database on the same machine as {database}") })?;
                    let home = Database { instance: instance.name().clone(), name: share.native_name.clone() };
                    (vec![database.to_owned()], QueueLocation::Remote { app: app.name().to_string(), database: Some(home.to_string()), is_stream })
                }
            };
            Ok(QueueDefinition { name: native_name.clone(), address: Some(name.to_string()), senders, location })
        })
        .collect()
}

pub(super) fn producers(share: &Share) -> impl Iterator<Item = &DirectSender> { share.kind.received().flat_map(|(_, senders)| senders.values()) }

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    relay.into_iter().chain(producers(share).map(|sender| sender.role.clone()))
}

pub(super) fn logins<'request>(requests: &'request [DatabaseRequest<'request>], work: &BTreeMap<&str, QueueWork<'request>>, transfers: &Transfers) -> Vec<LoginSpec<'request>> {
    let declared = requests.iter().filter(|request| request.share.kind.messages().next().is_some()).map(|request| &request.roles);
    let retired = work.values().filter(|held| held.wanted.is_empty() && !held.is_drained).map(|held| held.roles);
    let relays = declared.chain(retired).filter_map(|roles| {
        let direct_connections = OutboxRelay::connections(transfers.partners.get(&roles.writer).copied().unwrap_or_default());
        Some(LoginSpec { role: roles.additional.first()?, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]) })
    });
    let senders = requests.iter().flat_map(|request| {
        producers(request.share).map(move |sender| {
            let replicas = sender.replicas as u64;
            let clients = replicas.saturating_mul(2 * u64::from(Postgres::CONNECTIONS));
            LoginSpec { role: &sender.role, direct_connections: replicas.max(1), pooled_clients: BTreeMap::from([(request.share.object(), clients)]) }
        })
    });
    relays.chain(senders).collect()
}

pub(super) fn first_work<'request>(request: &'request DatabaseRequest<'request>) -> Option<QueueWork<'request>> {
    let relay = request.roles.additional.first().filter(|_| !request.queues.is_empty())?;
    Some(QueueWork { roles: &request.roles, relay, wanted: request.queues, is_draining: false, is_drained: false, runs_schedules: None })
}

// --- [PLANNING]

pub(super) async fn review<'request>(
    server: &Server<'_>,
    (desired, recorded): (&'request [DatabaseRequest<'request>], &'request [(String, RoleNames)]),
    stored: &Instance,
    live: &LiveState,
    transfers: &Transfers,
) -> (BTreeMap<&'request str, QueueWork<'request>>, BTreeMap<&'request str, DeploymentError>) {
    let homes = recorded.iter().filter_map(|(database, roles)| {
        let held = live.databases.get(database);
        let wanted = match desired.iter().find(|request| request.roles.writer == roles.writer) {
            Some(request) if !request.is_selected || request.share.is_read() => return None,
            Some(request) => request.queues,
            None => &[][..],
        };
        let relay = roles.additional.first()?.as_str();
        let has_relay = stored.share_secret(relay, Generated::Password).is_some();
        (!wanted.is_empty() || has_relay && held.is_some_and(|state| state.claim == Claim::Own)).then_some((database.as_str(), roles, relay, wanted, held.is_some()))
    });
    let reviewing = stream::iter(homes).map(async |(database, roles, relay, wanted, exists)| {
        let observed = async {
            let installed = if exists { session(server, database, None, async |connection| Schema::default().installed(connection).await).await? } else { Installed::Absent };
            let is_drained = match installed {
                Installed::Absent | Installed::Foreign if wanted.is_empty() => return Ok(None),
                Installed::Foreign => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
                Installed::Absent | Installed::Behind => false,
                Installed::Current(queues) => queues.values().all(|queue| queue.is_drained() && queue.destination().is_some()),
            };
            Ok(Some(QueueWork { roles, relay, wanted, is_draining: transfers.draining.contains(database), is_drained, runs_schedules: transfers.runs_schedules }))
        };
        (database, observed.await)
    });
    let reviewed = reviewing.buffered(server.concurrency.get()).collect::<Vec<_>>().await;
    reviewed.into_iter().filter_map(|(database, work)| Some((database, work.transpose()?))).partition_map(|(database, work)| match work {
        Ok(work) => Either::Left((database, work)),
        Err(source) => Either::Right((database, source)),
    })
}

// --- [EXECUTION]

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, is_ready: &(dyn Fn(&str) -> bool + Sync)) -> Result<(), DeploymentError> {
    let QueueWork { roles, relay, wanted, is_draining, runs_schedules, .. } = *work;
    let writer = roles.writer.as_str();
    let expected = wanted.iter().flat_map(|queue| &queue.senders).map(String::as_str).collect::<BTreeSet<_>>();
    if let Some(role) = expected.iter().copied().chain([writer, relay]).find(|role| !is_ready(role)) {
        return Err(DeploymentError::Reported(format!("database `{database}` needs role `{role}` before it can install queues")));
    }
    let change = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        let schema = Schema::default();
        let queues = schema.declare(&mut transaction, Some(relay), wanted).await?;
        if let Some(runs) = runs_schedules {
            schema.run_schedules(&mut *transaction, runs).await?;
        }
        let receives = is_draining || queues.values().any(StoredQueue::needs_worker);
        let granted = expected.iter().map(|&role| (role, Schema::PRODUCER)).chain(receives.then_some((writer, Schema::WORKER))).collect::<BTreeMap<_, _>>();
        grant_schema(&mut transaction, SCHEMA, server.owner, (&granted, &roles.iter().collect::<Vec<_>>())).await?;
        Ok(transaction.commit().await?)
    };
    session(server, database, None, change).await
}

pub(crate) async fn hold_deliveries(server: &Server<'_>, database: &str) -> Result<Transaction<'static, sqlx::Postgres>, DeploymentError> {
    let pool = PgPoolOptions::new().max_connections(1).connect_lazy_with(server.options(database)?);
    let mut transaction = pool.begin().await.map_err(PostgresError::from)?;
    let held = Schema::default().hold_deliveries(&mut transaction).await;
    held.map(|()| transaction).map_err(|source| DeploymentError::Queues { database: database.to_owned(), source })
}

pub(crate) async fn session<T>(server: &Server<'_>, database: &str, target: Option<u64>, work: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
    let attempt = async || {
        let worked = server.with_cluster(database, target, async |connection| Ok(work(connection).await)).await?;
        worked.map_err(|source| DeploymentError::Queues { database: database.to_owned(), source })
    };
    let is_blocked = |failure: &DeploymentError| matches!(failure, DeploymentError::Queues { source: JobsError::SchemaInUse { .. }, .. });
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
