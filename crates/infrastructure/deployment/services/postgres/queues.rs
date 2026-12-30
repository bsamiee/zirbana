use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, Transaction};
use zirbana::reference::Address;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{Installed, QueueDefinition, Schema, StoredQueue};
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DirectSender, Share};
use zirbana_postgres::databases::{Claim, LiveState, SchemaState};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::{PostgresError, Server, ServerSpec};

use self::exchange::{ServerQueues, is_gone};
use super::{DatabaseRequest, departing};
use crate::DeploymentError;
use crate::errors::refused;
use crate::state::record::Instance;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod exchange;
pub(crate) mod moves;
pub(crate) mod operator;
pub(crate) mod relays;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const SCHEMA: &str = "jobs";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) struct QueueWork<'request> {
    roles: &'request RoleNames,
    relay: &'request str,
    definitions: Vec<QueueDefinition>,
    hindered: BTreeMap<Address, String>,
    senders: BTreeSet<String>,
    receives: bool,
    is_leaving: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOGINS]

pub(crate) fn producers(share: &Share) -> impl Iterator<Item = &DirectSender> { share.kind.senders().map(|(_, sender)| sender) }

pub(crate) fn roles(share: &Share) -> impl Iterator<Item = String> {
    let relay = share.kind.messages().next().map(|_| engine_role(&share.native_name, EngineRole::Mover));
    relay.into_iter().chain(producers(share).map(|sender| sender.role.clone()))
}

pub(super) fn logins<'request>(requests: &'request [DatabaseRequest<'request>], work: &BTreeMap<&str, QueueWork<'request>>, queues: ServerQueues<'_>) -> Vec<LoginSpec<'request>> {
    let declared = requests.iter().filter(|request| request.share.kind.messages().next().is_some()).map(|request| &request.roles);
    let retired = work.values().filter(|work| !work.is_leaving).map(|work| work.roles);
    let relays = declared.chain(retired).unique_by(|roles| &roles.writer).filter_map(|roles| {
        let direct_connections = queues.connections(&roles.writer);
        Some(LoginSpec { role: roles.additional.first()?, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]), .. })
    });
    let senders = requests.iter().flat_map(|request| {
        producers(request.share).map(move |sender| {
            let replicas = sender.replicas as u64;
            let clients = replicas.saturating_mul(2 * u64::from(Postgres::CONNECTIONS));
            LoginSpec { role: &sender.role, direct_connections: replicas.max(1), pooled_clients: BTreeMap::from([(request.share.object(), clients)]), .. }
        })
    });
    relays.chain(senders).collect()
}

// --- [INSTALLATION]

pub(super) fn review<'request>(
    (desired, recorded): (&'request [DatabaseRequest<'request>], &'request [(String, RoleNames)]),
    stored: &Instance,
    live: &LiveState,
    queues: ServerQueues<'_>,
) -> (BTreeMap<&'request str, QueueWork<'request>>, BTreeMap<&'request str, DeploymentError>) {
    let is_own = |database: &str, roles: &RoleNames| {
        let has_relay = roles.additional.first().is_some_and(|relay| stored.share_secret(relay, Generated::Password).is_some());
        has_relay && live.databases.get(database).is_some_and(|database| database.claim == Claim::Own)
    };
    let reviewed = recorded.iter().filter(|(database, roles)| match desired.iter().find(|request| request.roles.writer == roles.writer) {
        Some(request) => request.is_selected && !request.share.is_read() && (request.share.kind.messages().next().is_some() || is_own(database, roles)),
        None => is_own(database, roles),
    });
    let work = reviewed.filter_map(|(database, roles)| Some((database.as_str(), queues.work(roles).transpose()?)));
    work.partition_map(|(database, work)| match work {
        Ok(work) => Either::Left((database, work)),
        Err(failure) => Either::Right((database, failure)),
    })
}

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, runs_schedules: Option<bool>) -> Result<(), DeploymentError> {
    let QueueWork { roles, relay, definitions, hindered, senders, receives, .. } = work;
    DeploymentError::all(hindered.iter().map(|(queue, reason)| refused(queue, reason.clone())))?;
    let change = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        let schema = Schema::default();
        let stored = schema.declare(&mut transaction, Some(relay), definitions).await?;
        if let Some(runs) = runs_schedules {
            schema.run_schedules(&mut *transaction, runs).await?;
        }
        let worker = (*receives || stored.values().any(StoredQueue::needs_worker)).then_some((roles.writer.as_str(), Schema::WORKER));
        let granted = senders.iter().map(|role| (role.as_str(), Schema::PRODUCER)).chain(worker).collect::<BTreeMap<_, _>>();
        server.grant_schema(&mut transaction, SCHEMA, &granted).await?;
        Ok(transaction.commit().await?)
    };
    session(server, database, None, change).await
}

pub(crate) async fn record_recoverable_since(server: &Server<'_>, database: &str, since: Option<Timestamp>) -> Result<(), DeploymentError> {
    let (schema, mover) = (Schema::default(), engine_role(database, EngineRole::Mover));
    let recording = async |connection: &mut PgConnection| -> Result<(), JobsError> {
        match schema.installed(&mut *connection, Some(&mover)).await? {
            Installed::Current(_) => schema.record_recoverable_since(connection, since).await,
            Installed::Behind(_) | Installed::Absent | Installed::Foreign => Ok(()),
        }
    };
    let recorded = session(server, database, None, recording).await;
    if recorded.as_ref().is_err_and(is_gone) { Ok(()) } else { recorded }
}

// --- [REMOVAL]

async fn discard_empty(server: &Server<'_>, record: &Instance, names: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    let (recorded, senders) = departing(record, names);
    let observed = server.observe(&ServerSpec { recorded: &recorded, recorded_logins: &senders, .. }).await?;
    let is_empty = |name: &&str| observed.databases.get(*name).is_some_and(|database| database.claim == Claim::Own && database.schema == SchemaState::Empty);
    let empty = names.iter().copied().filter(is_empty).collect::<BTreeSet<_>>();
    if empty.is_empty() {
        return Ok(BTreeSet::new());
    }
    let (recorded, senders) = departing(record, &empty);
    server.drop_databases(&ServerSpec { recorded: &recorded, recorded_logins: &senders, .. }).await?;
    Ok(empty.into_iter().map(str::to_owned).collect())
}

// --- [SESSIONS]

pub(crate) async fn hold_deliveries(server: &Server<'_>, database: &str) -> Result<Transaction<'static, sqlx::Postgres>, DeploymentError> {
    let pool = PgPoolOptions::new().max_connections(1).connect_lazy_with(server.options(database)?);
    let mut transaction = pool.begin().await.map_err(PostgresError::from)?;
    let held = Schema::default().hold_deliveries(&mut transaction).await;
    held.map(|()| transaction).map_err(|source| failed(database, source))
}

pub(super) fn failed(database: &str, source: JobsError) -> DeploymentError { DeploymentError::from(source).during(format!("reconcile the queues of database `{database}`")) }

pub(crate) async fn session<T>(server: &Server<'_>, database: &str, target: Option<u64>, work: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
    let attempt = async || {
        let worked = server.with_cluster(database, target, async |connection| Ok(work(connection).await)).await?;
        worked.map_err(|source| failed(database, source))
    };
    let is_blocked = |failure: &DeploymentError| matches!(failure.find(), Some(JobsError::SchemaInUse { .. }));
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
