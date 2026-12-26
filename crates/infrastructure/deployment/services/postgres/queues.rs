use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use sqlx::{Connection, PgConnection};
use zirbana::errors::grouped;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_jobs::postgres::schema::{Contents, Installed, QueueDefinition, QueueLocation, Schema, StoredQueue, StreamStorage};
use zirbana_jobs::postgres::{OutboxRelay, Postgres};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::Generated;
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, MessageBinding, Share, resource_name};
use zirbana_postgres::databases::{Claim, LiveState};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::roles::privileges::grant_schema;
use zirbana_postgres::{Endpoints, PostgresError, Server};

use super::DatabaseRequest;
use crate::DeploymentError;
use crate::continuity::Database;
use crate::record::Instance;
use crate::worker::Transfers;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod operator;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(crate) struct QueueRequest {
    pub(crate) definitions: Vec<QueueDefinition>,
    pub(crate) producers: BTreeMap<String, usize>,
}

#[derive(Debug)]
pub(super) struct QueueWork<'request> {
    roles: &'request RoleNames,
    wanted: &'request [QueueDefinition],
    is_draining: bool,
    current: Option<BTreeMap<String, StoredQueue>>,
}

impl QueueWork<'_> {
    fn is_retained(&self) -> bool {
        self.current.as_ref().is_none_or(|held| held.values().any(|queue| queue.holds(Contents::Records) || queue.holds(Contents::Expiring) || !queue.is_retired || queue.destination().is_none()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DECLARATION]

impl QueueRequest {
    pub(crate) fn resolve<P>(database: &str, queues: &BTreeSet<MessageBinding>, streams: &BTreeSet<MessageBinding>, bindings: &Bindings<'_, P>) -> Result<Self, DeploymentError> {
        let definitions = queues.iter().map(|work| (work, false)).chain(streams.iter().map(|work| (work, true))).map(|(work @ MessageBinding { name, native_name, delivery }, is_stream)| {
            let (senders, location) = match delivery {
                DeliveryMode::Stored { retention, partition, size, .. } => {
                    let storage = StreamStorage::default();
                    let stream = is_stream.then(|| StreamStorage { partition_size: partition.unwrap_or(storage.partition_size), max_bytes: size.map(|size| size.0) });
                    let retention = PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
                    (producers(iter::once(work)).map(|(role, _)| role).sorted().collect(), QueueLocation::Local { retention, stream })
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
        });
        Ok(Self { definitions: definitions.collect::<Result<_, DeploymentError>>()?, producers: producers(queues.iter().chain(streams)).collect() })
    }
}

fn producers<'definition>(messages: impl Iterator<Item = &'definition MessageBinding>) -> impl Iterator<Item = (String, usize)> {
    let senders = messages.filter_map(|work| match &work.delivery {
        DeliveryMode::Stored { senders, .. } => Some(senders),
        DeliveryMode::Forwarded(_) => None,
    });
    senders.flatten().map(|(owner, &replicas)| (resource_name(owner, ServiceKind::Resource(ResourceKind::Postgres)), replicas))
}

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    relay.into_iter().chain(producers(share.kind.messages()).map(|(role, _)| role)).unique()
}

pub(super) fn logins<'request>(requests: &'request [DatabaseRequest<'request>], work: &BTreeMap<&str, QueueWork<'request>>, transfers: &Transfers) -> Vec<LoginSpec<'request>> {
    let declared = requests.iter().filter(|request| !request.queues.definitions.is_empty()).map(|request| &request.roles);
    let retired = work.values().filter(|held| held.wanted.is_empty() && held.is_retained()).map(|held| held.roles);
    let relays = declared.chain(retired).filter_map(|roles| {
        let direct_connections = OutboxRelay::connections(transfers.partners.get(&roles.writer).copied().unwrap_or_default());
        Some(LoginSpec { role: roles.additional.first()?, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]) })
    });
    let senders = requests.iter().flat_map(|request| {
        let clients = |replicas: usize| (replicas as u64).saturating_mul(2 * u64::from(Postgres::CONNECTIONS));
        request.queues.producers.iter().map(move |(role, &replicas)| (role.as_str(), [(request.share.object(), clients(replicas))]))
    });
    let senders = grouped(senders.filter(|(role, _)| requests.iter().all(|request| request.share.object() != *role)));
    relays.chain(senders.into_iter().map(|(role, pooled_clients)| LoginSpec { role, direct_connections: 1, pooled_clients })).collect()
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
        let wanted = desired.iter().find(|request| request.roles.writer == roles.writer).map_or(&[][..], |request| &request.queues.definitions);
        let has_relay = roles.additional.first().is_some_and(|relay| stored.share_secret(relay, Generated::Password).is_some());
        (!wanted.is_empty() || has_relay && held.is_some_and(|state| state.claim == Claim::Own)).then_some((database.as_str(), roles, wanted, held.is_some()))
    });
    let reviewing = stream::iter(homes).map(async |(database, roles, wanted, exists)| {
        let observed = async {
            let installed = if exists { session(server.endpoints, database, async |connection| Schema::default().installed(connection).await).await? } else { Installed::Absent };
            let current = match installed {
                Installed::Absent | Installed::Foreign if wanted.is_empty() => return Ok(None),
                Installed::Foreign => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
                Installed::Absent | Installed::Behind => None,
                Installed::Current(queues) => Some(queues),
            };
            Ok(Some(QueueWork { roles, wanted, is_draining: transfers.draining.contains(database), current }))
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
    let QueueWork { roles, wanted, is_draining, .. } = *work;
    let writer = roles.writer.as_str();
    let expected = wanted.iter().flat_map(|queue| &queue.senders).map(String::as_str).collect::<BTreeSet<_>>();
    let Some(relay) = roles.additional.first().filter(|relay| expected.iter().copied().chain([writer, relay.as_str()]).all(is_ready)) else { return Ok(()) };
    let schema = Schema::default();
    let change = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        if work.current.is_none() {
            Box::pin(schema.reconcile_owned(&mut transaction, relay)).await?;
        }
        let held = schema.queues(&mut *transaction).await?;
        for (retired, _) in held.iter().filter(|(name, queue)| !queue.is_retired && !wanted.iter().any(|wanted| wanted.name == **name)) {
            schema.retire(&mut *transaction, retired).await?;
        }
        for defined in wanted.iter().filter(|wanted| held.get(&wanted.name).is_none_or(|queue| queue.is_retired || queue.definition != **wanted)) {
            schema.define(&mut *transaction, defined).await?;
        }
        let is_declared = is_draining || wanted.iter().any(|queue| matches!(queue.location, QueueLocation::Local { .. }));
        let receives = is_declared || held.values().any(|queue| queue.holds(Contents::Work));
        let granted = expected.iter().map(|&role| (role, Schema::PRODUCER)).chain(receives.then_some((writer, Schema::WORKER))).collect::<BTreeMap<_, _>>();
        grant_schema(&mut transaction, SCHEMA, server.owner, (&granted, &roles.iter().collect::<Vec<_>>())).await?;
        Ok(transaction.commit().await?)
    };
    session(server.endpoints, database, change).await
}

pub(crate) async fn session<T>(endpoints: Endpoints<'_>, database: &str, work: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
    let attempt = async || {
        let worked = endpoints.with_session(database, async |connection| Ok(work(connection).await)).await?;
        worked.map_err(|source| DeploymentError::Queues { database: database.to_owned(), source })
    };
    let is_blocked = |failure: &DeploymentError| matches!(failure, DeploymentError::Queues { source: JobsError::Schema { source, .. }, .. } if source.code() == Some("55P03"));
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
