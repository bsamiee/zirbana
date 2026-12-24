use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, NonEmptyIterator};
use procfs_core::FromBufRead;
use procfs_core::process::{LimitValue, Limits as ProcessLimits};
use secrecy::SecretString;
use strum::VariantArray;
use zirbana::app::process::Ready;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::reference::{Kind, Owner};
use zirbana::resource::postgres::{Extension, InvalidSettings, Limits, Setting};
use zirbana_docker::containers::files::Upload;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::Generated;
use zirbana_placement::postgres::{EngineRole, POOLER, POOLER_PORT, PORT, engine_role};
use zirbana_postgres::connection::MAINTENANCE_SETTINGS;
use zirbana_postgres::databases::{ApplyError, ChangeOutcome, ChangeTarget, DatabaseChange, DatabaseRefusal, ServerPlan, ServerSpec};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::Comparison;
use zirbana_postgres::server::LiveState;
use zirbana_postgres::{DatabaseSpec, Endpoints, Server, pgbouncer};

use self::definition::{LIMITS, USER};
use self::queues::{QueuePlan, QueueRequest, SCHEMA};
use self::schemas::SchemaInput;
use super::containers::ServiceContainer;
use super::{ContainerRequest, Service, ServiceShares, ServiceTarget, ShareRequest, raised};
use crate::containers::write_file;
use crate::record::{Instance, InstanceRecord};
use crate::{DeploymentError, DriverError, RecordError};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;
pub(crate) mod definition;
pub(crate) mod queues;
pub(crate) mod schemas;
pub(crate) mod tools;

// --- [VALUES] --------------------------------------------------------------------------

const SERVER_SETTINGS: [(&str, &str); MAINTENANCE_SETTINGS.len() + 1] = {
    let mut settings = [("session_preload_libraries", ""); MAINTENANCE_SETTINGS.len() + 1];
    let (inherited, _) = settings.split_at_mut(MAINTENANCE_SETTINGS.len());
    inherited.copy_from_slice(MAINTENANCE_SETTINGS);
    settings
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct DatabaseRequest<'request> {
    pub(crate) owner: &'request Owner,
    pub(crate) native_name: &'request str,
    pub(crate) roles: RoleNames,
    pub(crate) extensions: BTreeMap<String, Option<String>>,
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) limits: Limits,
    pub(crate) replicas: usize,
    pub(crate) schema: Option<&'request SchemaInput>,
    pub(crate) queues: &'request QueueRequest,
}

impl<'request> DatabaseRequest<'request> {
    pub(crate) fn new((owner, native_name): (&'request Owner, &'request str), (extensions, settings): (&BTreeSet<Extension>, &BTreeMap<String, Setting>), limits: Limits, replicas: usize) -> Self {
        const NO_QUEUES: &QueueRequest = &QueueRequest { definitions: Vec::new(), relay_targets: 0, producers: BTreeMap::new() };
        let (extensions, settings) = (requested_extensions(extensions), written(settings));
        Self { owner, native_name, roles: role_names(native_name), extensions, settings, limits, replicas, schema: None, queues: NO_QUEUES }
    }

    pub(crate) fn spec(&self) -> DatabaseSpec<'_> {
        let Self { native_name, roles, extensions, settings, limits: Limits { reserved_connections, temp_file_percent }, replicas, schema, .. } = self;
        DatabaseSpec {
            name: native_name,
            roles,
            extensions,
            settings,
            schema: schema.map(SchemaInput::declared),
            replicas: *replicas,
            reserved_connections: *reserved_connections,
            temp_file_percent: *temp_file_percent,
        }
    }
}

pub(super) struct Postgres;

impl Service for Postgres {
    fn containers(&self, request: ContainerRequest<'_>) -> NEVec<ServiceContainer> { definition::containers(request) }

    fn readiness(&self) -> BTreeMap<NonZero<u16>, Ready<NonZero<u16>>> { [PORT, POOLER_PORT].map(|port| (port, definition::ready(port))).into() }

    async fn reconcile(
        &self,
        target: ServiceTarget<'_>,
        shares: ServiceShares<'_>,
        before: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
    ) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError> {
        reconcile(target, &shares.requests.iter().filter_map(ShareRequest::database).collect::<Vec<_>>(), before).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [REQUESTS]

pub(crate) fn role_names(database: &str) -> RoleNames {
    let [owner, relay, reader] = [EngineRole::Migrator, EngineRole::Mover, EngineRole::Reader].map(|role| engine_role(database, role));
    RoleNames { writer: database.to_owned(), reader, owner, additional: vec![relay] }
}

pub(crate) fn requested_extensions(declared: &BTreeSet<Extension>) -> BTreeMap<String, Option<String>> {
    declared.iter().map(|extension| (extension.name().to_owned(), extension.version().map(str::to_owned))).collect()
}

pub(crate) fn written(settings: &BTreeMap<String, Setting>) -> BTreeMap<String, String> { settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.to_string())).collect() }

pub(crate) fn invalid(instance: &Name) -> impl Fn(InvalidSettings) -> DeploymentError { move |source| DeploymentError::Unsupported { target: instance.clone(), reason: source.to_string() } }

fn upload(path: &str, bytes: Vec<u8>) -> Upload {
    let (uid, gid) = USER;
    Upload { path: path.to_owned(), uid, gid, bytes: bytes.into(), .. }
}

// --- [SERVERS]

pub(crate) const fn server(endpoints: Endpoints<'_>, concurrency: NonZero<usize>) -> Server<'_> { Server { endpoints, owner: "zirbana", reserved_schemas: &[SCHEMA], concurrency } }

pub(crate) fn endpoints(stored: InstanceRecord<'_>) -> Result<Endpoints<'_>, RecordError> {
    Ok(Endpoints { server: stored.port(PORT)?, pooler: Some(stored.port(POOLER_PORT)?), password: stored.secret(Generated::Password)?, .. })
}

pub(crate) fn recorded_roles(desired: &[DatabaseRequest<'_>], record: &Instance) -> BTreeMap<String, RoleNames> {
    let names = desired.iter().map(|request| request.native_name).chain(record.shares.keys().map(String::as_str)).collect::<BTreeSet<_>>();
    let generated = names.iter().flat_map(|name| EngineRole::VARIANTS.iter().map(move |&role| engine_role(name, role))).collect::<BTreeSet<_>>();
    names.into_iter().filter(|name| !generated.contains(*name)).map(|name| (name.to_owned(), role_names(name))).collect()
}

pub(crate) fn passwords(record: &Instance) -> BTreeMap<String, &SecretString> {
    record.shares.keys().filter_map(|role| Some((role.clone(), record.share_secret(role, Generated::Password)?))).collect()
}

pub(crate) fn refused(refusals: &NEVec<DatabaseRefusal>, instance: &Name, desired: &[DatabaseRequest<'_>]) -> PlanError {
    let refusals = refusals.nonempty_iter().map(|refusal| {
        let (database, field, reason) = match refusal {
            DatabaseRefusal::Connections { database, available } => (database, "limits", format!("`{instance}` leaves {available} connections to every replica of it")),
            DatabaseRefusal::SchemaManagement { database } => (database, "structure", "the database already took another folder".to_owned()),
            DatabaseRefusal::SchemaFile { database, path } => (database, "structure", format!("`{}` is no `.sql` file at the top of the folder, and nothing else runs", path.display())),
        };
        let owner = desired.iter().find(|request| request.native_name == database).map(|request| Subject::Owner(request.owner.clone()));
        Site::from(owner.unwrap_or_else(|| Subject::Named { kind: Kind::Instance, name: instance.clone() })).keys(&["postgres", field]).refuse(reason)
    });
    PlanError::Refused(refusals.collect())
}

pub(crate) fn failures(applied: BTreeMap<ChangeTarget<'_>, ChangeOutcome<'_>>) -> impl Iterator<Item = DriverError> {
    applied.into_values().filter_map(|outcome| match outcome.failure {
        Some(ApplyError::Failed(error)) => Some(DriverError::from(error)),
        Some(ApplyError::Blocked { .. }) | None => None,
    })
}

fn created<'change>(changes: impl IntoIterator<Item = &'change DatabaseChange>) -> BTreeSet<String> {
    let databases = changes.into_iter().filter_map(|change| match change {
        DatabaseChange::CreateDatabase { database, .. } => Some(database.clone()),
        _ => None,
    });
    databases.collect()
}

// --- [RECONCILIATION]

pub(crate) async fn reconcile(
    target: ServiceTarget<'_>,
    desired: &[DatabaseRequest<'_>],
    before: impl AsyncFnOnce(&BTreeSet<String>) -> Result<(), DeploymentError>,
) -> Result<(BTreeSet<String>, Vec<DriverError>), DeploymentError> {
    let (plan, work, mut refused) = match review(target, desired).await {
        Ok(reviewed) => reviewed,
        Err(failures) => return Ok((BTreeSet::new(), failures.into_iter().collect())),
    };
    before(&created(&plan.changes)).await?;
    let (created, failed) = apply(target, &plan, &work).await?;
    refused.extend(failed);
    Ok((created, refused))
}

async fn review(target: ServiceTarget<'_>, desired: &[DatabaseRequest<'_>]) -> Result<(ServerPlan, BTreeMap<String, QueuePlan>, Vec<DriverError>), NEVec<DriverError>> {
    let ServiceTarget { stored, bound, .. } = target;
    let server = server(endpoints(stored).map_err(DriverError::from)?, bound);
    let (open_files, free_bytes) = tokio::join!(open_files(target), free_bytes(target));
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let mut logins = queues::logins(desired);
    let recorded = recorded_roles(desired, stored.instance);
    let spec = ServerSpec { databases: &databases, logins: &[], recorded: &recorded, open_files: Some(open_files?), free_bytes };
    let observed = server.observe(&ServerSpec { logins: &logins, ..spec }, &passwords(stored.instance)).await.map_err(raised)?;
    let definitions = desired.iter().map(|request| (request.native_name, request.queues.definitions.as_slice())).collect::<BTreeMap<_, _>>();
    let homes = recorded.iter().filter_map(|(database, roles)| {
        let held = observed.databases.get(database);
        let wanted = definitions.get(database.as_str()).copied().unwrap_or_default();
        let recorded_relay = roles.additional.first().is_some_and(|relay| stored.instance.share_secret(relay, Generated::Password).is_some());
        (!wanted.is_empty() || recorded_relay && held.is_some_and(|state| state.is_marked)).then_some((database, roles, wanted, held.is_some()))
    });
    let queueing = stream::iter(homes)
        .map(async |(database, roles, wanted, exists)| queues::plan(&server, roles, wanted, exists).await.map(|work| (database, roles, work)).map_err(|source| Box::new((database.clone(), source))))
        .buffered(bound.get())
        .collect::<Vec<_>>();
    let (work, unread): (Vec<_>, Vec<_>) = queueing.await.into_iter().partition_result();
    let relay = work.iter().filter_map(|(database, roles, plan)| {
        let no_relay = definitions.get(database.as_str()).is_none_or(|wanted| wanted.is_empty());
        let held = roles.additional.first().and_then(|role| observed.roles.get(role)).and_then(|role| role.connection_limit).unwrap_or_default();
        (no_relay && plan.retains_relay()).then(|| queues::relay_login(roles, usize::try_from(held.saturating_sub(2)).unwrap_or_default())).flatten()
    });
    logins.extend(relay);
    let spec = ServerSpec { logins: &logins, ..spec };
    let mut planned = spec.plan(&observed, bound).map_err(|refusals| DriverError::from(refused(&refusals, stored.name, desired)))?;
    let changing = planned
        .changes
        .iter()
        .filter_map(|change| match change {
            DatabaseChange::GrantPrivileges { database, .. }
            | DatabaseChange::AlterOwner { database, .. }
            | DatabaseChange::UpdateExtensions { database, .. }
            | DatabaseChange::Configure { database, .. } => Some(database.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let comparing = stream::iter(core::mem::take(&mut planned.changes)).map(|change| compared(target, &server, (&observed, &changing), change)).buffered(bound.get()).collect::<Vec<_>>();
    let (changes, mut errors): (Vec<_>, Vec<_>) = comparing.await.into_iter().partition_result();
    errors.extend(unread);
    let rejected = errors.iter().map(|failed| failed.0.as_str()).collect::<BTreeSet<_>>();
    let excluded = rejected.iter().flat_map(|&database| role_names(database).iter().map(str::to_owned).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    planned.changes.extend(changes.into_iter().flatten().filter(|change| match change.target() {
        ChangeTarget::Database(database) => !rejected.contains(database),
        ChangeTarget::Role(role) => !excluded.contains(role),
    }));
    planned.pooler_limits = planned.pooler_limits.filter(|_| rejected.is_empty());
    let work = work.into_iter().filter(|(database, _, _)| !rejected.contains(database.as_str())).map(|(database, _, work)| (database.clone(), work)).collect();
    Ok((planned, work, errors.into_iter().map(|failed| failed.1).collect()))
}

async fn open_files(target: ServiceTarget<'_>) -> Result<u64, DriverError> {
    let command = r#"for executable in /proc/[0-9]*/exe; do
case "$(readlink "$executable")" in
    */pgbouncer|*/pgbouncer\ \(deleted\)) exec cat "${executable%/*}/limits";;
esac
done
printf '%s\n' 'PgBouncer is not running' >&2
exit 1"#;
    let config = ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() };
    let limits = target.docker.output(&target.container(Some(POOLER))?, config).await?;
    let limits = ProcessLimits::from_buf_read(limits.as_slice()).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(match limits.max_open_files.soft_limit {
        LimitValue::Value(limit) => limit,
        LimitValue::Unlimited => u64::MAX,
    })
}

async fn free_bytes(target: ServiceTarget<'_>) -> Option<u64> {
    let command = ["sh", "-c", r#"stat -f -c '%a %S' "$PGDATA""#].map(str::to_owned);
    let config = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
    let measured = target.docker.output(&target.container(None).ok()?, config).await.ok()?;
    let (available, block) = core::str::from_utf8(&measured).ok()?.split_ascii_whitespace().next_tuple()?;
    available.parse::<u64>().ok()?.checked_mul(block.parse().ok()?)
}

async fn compared(
    target: ServiceTarget<'_>,
    server: &Server<'_>,
    (observed, changing): (&LiveState, &BTreeSet<String>),
    change: DatabaseChange,
) -> Result<Option<DatabaseChange>, Box<(String, DriverError)>> {
    let DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest, lock_timeout } = change else { return Ok(Some(change)) };
    let Some(found) = observed.databases.get(&database).filter(|_| !changing.contains(&database)) else {
        return Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest, lock_timeout }));
    };
    match Box::pin(schemas::plan(target, (&database, &roles.owner), server.endpoints.password, (&files, &allowed_hazards))).await {
        Ok(plans) if plans.is_empty() && found.schema.digest() == Some(&digest) => Ok(None),
        Ok(plans) => Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Planned(plans), digest, lock_timeout })),
        Err(source) => Err(Box::new((database, source))),
    }
}

async fn apply(target: ServiceTarget<'_>, ServerPlan { changes, pooler_limits }: &ServerPlan, work: &BTreeMap<String, QueuePlan>) -> Result<(BTreeSet<String>, Vec<DriverError>), DriverError> {
    let ServiceTarget { docker, stored, bound, .. } = target;
    let server = server(endpoints(stored)?, bound);
    let applied = server.apply(changes, &|role| stored.instance.share_secret(role, Generated::Password)).await;
    let is_ready = |changed: ChangeTarget<'_>| applied.get(&changed).is_none_or(|outcome| outcome.failure.is_none());
    let ready_work = work.iter().filter(|(database, _)| is_ready(ChangeTarget::Database(database)));
    let queued = stream::iter(ready_work)
        .map(async |(database, group)| queues::apply(&server, database, group, |role| stored.credential(role, Generated::Password), |role| is_ready(ChangeTarget::Role(role))).await)
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let declared = changes.iter().filter_map(|change| match change {
        DatabaseChange::ApplySchema { database, roles, schema, digest, lock_timeout } if is_ready(ChangeTarget::Database(database)) => Some((database, roles, schema, digest, *lock_timeout)),
        _ => None,
    });
    let structured = stream::iter(declared)
        .map(async |(database, roles, wanted, digest, lock_timeout)| {
            let password = stored.credential(&roles.owner, Generated::Password)?;
            let compared;
            let plans = match wanted {
                Comparison::Planned(plans) => plans,
                Comparison::Deferred { files, allowed_hazards } => {
                    compared = Box::pin(schemas::plan(target, (database, &roles.owner), server.endpoints.password, (files, allowed_hazards))).await?;
                    &compared
                }
            };
            Box::pin(schemas::apply(target, database, (&roles.owner, password), plans, lock_timeout)).await?;
            Ok::<_, DriverError>(server.record_schema_digest(database, roles, digest).await?)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let pooled = OptionFuture::from(pooler_limits.as_ref().map(async |limits| {
        write_file(docker, &target.container(Some(POOLER))?, LIMITS, USER, limits.to_string().as_bytes()).await?;
        Ok(pgbouncer::reload(stored.port(POOLER_PORT)?, server.endpoints.password, limits).await?)
    }))
    .await;
    let created = created(applied.values().flat_map(|outcome| outcome.completed.iter().copied()));
    let settled = queued.into_iter().chain(structured).chain(pooled).filter_map(Result::err);
    Ok((created, failures(applied).chain(settled).collect()))
}
