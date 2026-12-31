use std::collections::{BTreeMap, BTreeSet};

use backon::{ExponentialBuilder, Retryable};
use itertools::{Either, Itertools};
use sqlx::postgres::PgPoolOptions;
use sqlx::{Connection, PgConnection, Transaction};
use zirbana::reference::Address;
use zirbana_jobs::JobsError;
use zirbana_jobs::postgres::Postgres;
use zirbana_jobs::postgres::schema::{QueueDefinition, Schema, StoredQueue};
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_placement::services::{DirectSender, Share};
use zirbana_postgres::databases::{Claim, LiveState, SchemaState};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::roles::LoginSpec;
use zirbana_postgres::{PostgresError, Server, ServerSpec};

use super::{ServerRequest, departing, discard, poolers};
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::Context;
use crate::services::{Administration, RecordSource};
use crate::state::record::Instance;
use crate::state::work::continuity::Database;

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
    hindered: BTreeMap<&'request Address, String>,
    senders: BTreeSet<&'request str>,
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

impl ServerRequest<'_> {
    pub(super) fn queue_logins<'run>(&'run self, work: &BTreeMap<&str, QueueWork<'run>>) -> Vec<LoginSpec<'run>> {
        let poolers = poolers(self.stored.instance).max(1);
        let declared = self.databases.iter().filter(|request| request.share.kind.messages().next().is_some()).map(|request| &request.roles);
        let retired = work.values().filter(|work| !work.is_leaving).map(|work| work.roles);
        let relays = declared.chain(retired).unique_by(|roles| &roles.writer).filter_map(|roles| {
            let direct_connections = self.exchange.connections(&self.database(&roles.writer));
            Some(LoginSpec { role: roles.additional.first()?, direct_connections, pooled_clients: BTreeMap::from([(roles.writer.as_str(), 1)]), poolers })
        });
        let senders = self.databases.iter().flat_map(|request| {
            producers(request.share).map(move |sender| {
                let replicas = sender.replicas as u64;
                let clients = replicas.saturating_mul(2 * u64::from(Postgres::CONNECTIONS));
                LoginSpec { role: &sender.role, direct_connections: replicas.max(1), pooled_clients: BTreeMap::from([(request.share.object(), clients)]), poolers }
            })
        });
        relays.chain(senders).collect()
    }

    pub(super) fn queue_work(&self, live: &LiveState) -> (BTreeMap<&str, QueueWork<'_>>, BTreeMap<&str, DeploymentError>) {
        let is_own = |database: &str, roles: &RoleNames| {
            let has_relay = roles.additional.first().is_some_and(|relay| self.stored.instance.logins.contains_key(relay));
            has_relay && live.databases.get(database).is_some_and(|database| database.claim == Claim::Own)
        };
        let declared = self.selected().filter(|request| !request.share.is_read()).map(|request| (request.share.object(), &request.roles, request.share.kind.messages().next().is_some()));
        let former = self.former.iter().map(|(name, roles)| (name.as_str(), roles, false));
        let reviewed = declared.chain(former).filter(|&(database, roles, exchanges)| exchanges || is_own(database, roles));
        let work = reviewed.filter_map(|(database, roles, _)| Some((database, self.exchange.work(&self.database(&roles.writer), roles).transpose()?)));
        work.partition_map(|(database, work)| match work {
            Ok(work) => Either::Left((database, work)),
            Err(failure) => Either::Right((database, failure)),
        })
    }
}

// --- [INSTALLATION]

pub(super) async fn apply(server: &Server<'_>, database: &str, work: &QueueWork<'_>, runs_schedules: Option<bool>) -> Result<(), DeploymentError> {
    let QueueWork { roles, relay, definitions, hindered, senders, receives, .. } = work;
    DeploymentError::all(hindered.iter().map(|(queue, reason)| refused(queue, reason.clone())))?;
    let change = async |connection: &mut PgConnection, schema: &Schema| -> Result<(), JobsError> {
        let mut transaction = connection.begin().await?;
        let stored = schema.declare(&mut transaction, Some(relay), definitions).await?;
        match runs_schedules {
            Some(true) => schema.start_schedules(&mut *transaction).await?,
            Some(false) => schema.stop_schedules(&mut *transaction).await?,
            None => false,
        };
        let worker = (*receives || stored.values().any(StoredQueue::needs_worker)).then_some((roles.writer.as_str(), Schema::WORKER));
        let granted = senders.iter().map(|&role| (role, Schema::PRODUCER)).chain(worker).collect::<BTreeMap<_, _>>();
        server.grant_schema(&mut transaction, SCHEMA, &granted).await?;
        Ok(transaction.commit().await?)
    };
    session(server, database, change).await
}

// --- [REMOVAL]

async fn discard_empty(server: &Administration<'_>, record: &Instance, names: &BTreeSet<&str>) -> Result<BTreeSet<String>, DeploymentError> {
    let (recorded, senders) = departing(record, names);
    let observed = server.observe(&ServerSpec { recorded: &recorded, recorded_logins: senders, .. }).await?;
    let is_empty = |name: &&str| observed.databases.get(*name).is_some_and(|database| database.claim == Claim::Own && database.schema == SchemaState::Empty);
    let empty = names.iter().copied().filter(is_empty).collect::<BTreeSet<_>>();
    if !empty.is_empty() {
        discard(server, record, &empty).await?;
    }
    Ok(empty.into_iter().map(str::to_owned).collect())
}

// --- [SESSIONS]

impl Context<'_> {
    pub(crate) async fn with_queues<T>(&self, records: RecordSource<'_>, database: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
        Box::pin(self.administer(records, &database.instance, async |server| session(&server, &database.name, work).await)).await
    }
}

pub(crate) async fn hold_deliveries(server: &Server<'_>, database: &str) -> Result<Transaction<'static, sqlx::Postgres>, DeploymentError> {
    let pool = PgPoolOptions::new().max_connections(1).connect_lazy_with(server.options(database)?);
    let mut transaction = pool.begin().await.map_err(PostgresError::from)?;
    let held = Schema::default().hold_deliveries(&mut transaction).await;
    held.map(|()| transaction).map_err(|source| failed(database, source))
}

pub(super) fn failed(database: &str, source: JobsError) -> DeploymentError { DeploymentError::from(source).during(format!("reconcile the queues of database `{database}`")) }

pub(crate) async fn session<T>(server: &Server<'_>, database: &str, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Result<T, DeploymentError> {
    let schema = Schema::default();
    let attempt = async || {
        let worked = server.with_cluster(database, async |connection| Ok(work(connection, &schema).await)).await?;
        worked.map_err(|source| failed(database, source))
    };
    let is_blocked = |failure: &DeploymentError| matches!(failure.find(), Some(failure @ JobsError::Schema { .. }) if failure.is_transient());
    attempt.retry(ExponentialBuilder::default().with_jitter()).when(is_blocked).await
}
