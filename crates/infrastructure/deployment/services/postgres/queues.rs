use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::Itertools;
use sqlx::{Connection, PgConnection};
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana_jobs::postgres::schema::{Installed, QueueDefinition, QueueLocation, RelayWork, RemoteDatabase, RemoteQueue, Schema, StreamStorage};
use zirbana_jobs::postgres::{OutboxRelay, Postgres};
use zirbana_jobs::{JobsError, PositiveDuration};
use zirbana_placement::catalog::{Generated, ServiceEngine};
use zirbana_placement::connection::Bindings;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DeliveryMode, MessageBinding, Share, resource_name};
use zirbana_postgres::databases::Claim;
use zirbana_postgres::roles::privileges::grant_schema;
use zirbana_postgres::roles::{LoginSpec, RoleNames};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{PostgresError, Server};

use super::DatabaseRequest;
use crate::DeploymentError;
use crate::record::Instance;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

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
    is_draining: bool,
    current: Option<RelayWork>,
}

impl QueueWork<'_> {
    fn is_retained(&self) -> bool { self.current.as_ref().is_none_or(|relay| relay.local || relay.queues.values().any(|queue| queue.retained || !queue.retired || queue.destination.is_none())) }

    fn undeclared_homes(&self) -> impl Iterator<Item = &RemoteDatabase> {
        let declared = self.wanted.iter().filter_map(|queue| match &queue.location {
            QueueLocation::Remote { destination, .. } => destination.database.as_ref(),
            QueueLocation::Local { .. } => None,
        });
        let declared = declared.collect::<Vec<_>>();
        let retained = self.current.iter().flat_map(|relay| relay.queues.values()).filter(|queue| queue.retained);
        retained.filter_map(|queue| queue.destination.as_ref()?.database.as_ref()).filter(move |home| !declared.contains(home))
    }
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
        let definitions = [(queues, None), (streams, Some(StreamStorage::default()))]
            .into_iter()
            .flat_map(|(listed, stream)| listed.iter().map(move |work| (work, stream)))
            .map(|(work @ MessageBinding { name, native_name, delivery }, stream)| {
                let (stream, location) = match delivery {
                    DeliveryMode::Stored { retention, partition, size, .. } => {
                        let stream = stream.map(|storage| StreamStorage { partition_size: partition.unwrap_or(storage.partition_size), max_bytes: size.map(|size| size.0) });
                        let retention = PositiveDuration::new(retention.as_ref().unsigned_abs()).unwrap_or(PositiveDuration::MAX);
                        (stream, QueueLocation::Local { retention, senders: producers(iter::once(work)).map(|(role, _)| role).sorted().collect() })
                    }
                    DeliveryMode::Forwarded(app) => {
                        let (instance, share) = bindings
                            .work_database(name)
                            .ok_or_else(|| DeploymentError::Resource { address: Box::new(name.clone()), reason: format!("has no receiving database on the same machine as {database}") })?;
                        let home = RemoteDatabase { instance: instance.name().to_string(), name: share.native_name.clone() };
                        let destination = RemoteQueue { app: app.name().to_string(), database: Some(home) };
                        (stream, QueueLocation::Remote { destination, senders: vec![database.to_owned()] })
                    }
                };
                Ok(QueueDefinition { name: native_name.clone(), stream, location })
            })
            .collect::<Result<_, DeploymentError>>()?;
        Ok(Self { definitions, relay_targets, producers: producers(queues.iter().chain(streams)).collect() })
    }
}

fn producers<'definition>(messages: impl Iterator<Item = &'definition MessageBinding>) -> impl Iterator<Item = (String, usize)> {
    let senders = messages.filter_map(|work| match &work.delivery {
        DeliveryMode::Stored { senders, .. } => Some(senders),
        DeliveryMode::Forwarded(_) => None,
    });
    senders.flatten().map(|(owner, &replicas)| (resource_name(owner, ServiceKind::RelationalDatabase), replicas))
}

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    relay.into_iter().chain(producers(share.kind.messages()).map(|(role, _)| role)).unique()
}

pub(super) fn logins<'request>(requests: &'request [DatabaseRequest<'request>], work: &BTreeMap<&str, QueueWork<'request>>, instance: &Name, live: &LiveState) -> Vec<LoginSpec<'request>> {
    let transfers = work.values().flat_map(|held| held.undeclared_homes().map(|home| (held.roles.writer.as_str(), (home.instance.as_str(), home.name.as_str())))).collect::<BTreeSet<_>>();
    let declared = requests.iter().filter(|request| !request.queues.definitions.is_empty()).map(|request| (&request.roles, request.queues.relay_targets, 0));
    let retired = work.values().filter(|held| held.wanted.is_empty() && held.is_retained()).map(|held| {
        let limit = held.roles.additional.first().and_then(|relay| live.roles.get(relay)?.connection_limit).unwrap_or_default();
        (held.roles, 0, u64::try_from(limit).unwrap_or_default().saturating_sub(1))
    });
    let relays = declared.chain(retired).filter_map(|(roles, targets, kept)| {
        let writer = roles.writer.as_str();
        let undeclared = transfers.iter().filter(|(source, home)| *source == writer || *home == (instance.as_ref(), writer)).count();
        let direct_connections = OutboxRelay::connections((targets + undeclared).max(1)).max(kept);
        Some(LoginSpec { role: roles.additional.first()?, direct_connections, pooled_clients: BTreeMap::from([(writer, 1)]) })
    });
    let senders = requests.iter().flat_map(|request| {
        let clients = |replicas: usize| (replicas as u64).saturating_mul(2 * u64::from(Postgres::CONNECTIONS));
        request.queues.producers.iter().map(move |(role, &replicas)| (role.as_str(), [(request.native_name, clients(replicas))]))
    });
    let senders = grouped(senders.filter(|(role, _)| requests.iter().all(|request| request.native_name != *role)));
    relays.chain(senders.into_iter().map(|(role, pooled_clients)| LoginSpec { role, direct_connections: 1, pooled_clients })).collect()
}

// --- [PLANNING]

pub(super) async fn review<'request>(
    server: &Server<'_>,
    (desired, recorded): (&'request [DatabaseRequest<'request>], &'request [(String, RoleNames)]),
    stored: &Instance,
    live: &LiveState,
    draining: Option<&BTreeSet<String>>,
) -> (BTreeMap<&'request str, QueueWork<'request>>, BTreeMap<&'request str, DeploymentError>) {
    let homes = recorded.iter().filter_map(|(database, roles)| {
        let held = live.databases.get(database);
        let wanted = desired.iter().find(|request| request.roles.writer == roles.writer).map_or(&[][..], |request| &request.queues.definitions);
        let has_relay = roles.additional.first().is_some_and(|relay| stored.share_secret(relay, Generated::Password).is_some());
        (!wanted.is_empty() || has_relay && held.is_some_and(|state| state.claim == Claim::Own)).then_some((database.as_str(), roles, wanted, held.is_some()))
    });
    let reviewing = stream::iter(homes).map(async |(database, roles, wanted, exists)| {
        let observed = async {
            let installed = async |connection: &mut PgConnection| Ok(Schema::default().installed(connection).await);
            let installed = if exists { server.endpoints.with_session(database, installed).await?.map_err(failed(database))? } else { Installed::Absent };
            let current = match installed {
                Installed::Absent | Installed::Foreign if wanted.is_empty() => return Ok(None),
                Installed::Foreign => return Err(PostgresError::UnmanagedSchema { schema: SCHEMA.to_owned() }.into()),
                Installed::Absent | Installed::Behind => None,
                Installed::Current(work) => Some(work),
            };
            Ok(Some((database, QueueWork { roles, wanted, is_draining: draining.is_some_and(|names| names.contains(database)), current })))
        };
        observed.await.map_err(|source: DeploymentError| Box::new((database, source))).transpose()
    });
    let reviewed = reviewing.buffered(server.concurrency.get()).filter_map(core::future::ready).collect::<Vec<_>>().await;
    let (work, unread): (_, Vec<_>) = reviewed.into_iter().partition_result();
    (work, unread.into_iter().map(|failed| *failed).collect())
}

fn failed(database: &str) -> impl Fn(JobsError) -> DeploymentError { move |source| DeploymentError::Queues { database: database.to_owned(), source } }

// --- [EXECUTION]

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, is_ready: &(dyn Fn(&str) -> bool + Sync)) -> Result<(), DeploymentError> {
    let QueueWork { roles, wanted, is_draining, .. } = *work;
    let writer = roles.writer.as_str();
    let senders = wanted.iter().flat_map(|queue| match &queue.location {
        QueueLocation::Local { senders, .. } | QueueLocation::Remote { senders, .. } => senders,
    });
    let expected = senders.map(String::as_str).collect::<BTreeSet<_>>();
    let Some(relay) = roles.additional.first().filter(|relay| expected.iter().copied().chain([writer, relay.as_str()]).all(is_ready)) else { return Ok(()) };
    let schema = Schema::default();
    let changed = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        if work.current.is_none() {
            Box::pin(schema.reconcile_owned(&mut transaction, relay)).await?;
        }
        let held = schema.queues(&mut *transaction).await?;
        for retired in held.iter().filter(|queue| !wanted.iter().any(|wanted| wanted.name == queue.name)) {
            schema.retire(&mut *transaction, &retired.name).await?;
        }
        for defined in wanted.iter().filter(|queue| !held.contains(queue)) {
            schema.define(&mut *transaction, defined).await?;
        }
        let is_declared = is_draining || wanted.iter().any(|queue| matches!(queue.location, QueueLocation::Local { .. }));
        let receives = is_declared || schema.has_worker_work(&mut *transaction).await?;
        let granted = expected.iter().map(|&role| (role, Schema::PRODUCER)).chain(receives.then_some((writer, Schema::WORKER))).collect::<BTreeMap<_, _>>();
        grant_schema(&mut transaction, SCHEMA, server.owner, (&granted, &roles.iter().collect::<Vec<_>>())).await?;
        Ok(transaction.commit().await?)
    };
    unblocked(async || server.endpoints.with_session(database, async |connection| Ok(changed(connection).await)).await?.map_err(failed(database))).await
}

pub(crate) async fn unblocked<T>(attempt: impl AsyncFn() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let is_blocked = |failure: &DeploymentError| matches!(failure, DeploymentError::Queues { source: JobsError::Schema { source, .. }, .. } if source.code() == Some("55P03"));
    (async || attempt().await).retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
