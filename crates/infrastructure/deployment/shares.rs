use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;

use backon::{BackoffBuilder, ConstantBuilder};
use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use strum::VariantArray;
use validated::Validated;
use zirbana::app::process::Ready;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::reference::Kind;
use zirbana_docker::{Docker, DockerError, Host, Project};
use zirbana_object_storage::AccessKey;
use zirbana_object_storage::seaweedfs::{self, BucketSpec, RuleNames, TenantChange};
use zirbana_placement::catalog::postgres::{EngineRole, POOLER, POOLER_PORT, PORT, engine_role};
use zirbana_placement::catalog::{Generated, Member, ports};
use zirbana_postgres::databases::{ApplyError, ChangeTarget, DatabaseChange, DatabaseRefusal, ServerPlan, ServerSpec};
use zirbana_postgres::roles::RoleNames;
use zirbana_postgres::schema::definition::MisplacedFile;
use zirbana_postgres::schema::hazards::{HazardKind, SchemaPlan};
use zirbana_postgres::schema::{self, Comparison, InterruptedApply, PlanRequest};
use zirbana_postgres::server::LiveState;
use zirbana_postgres::tools::ToolSession;
use zirbana_postgres::{Endpoints, Server, pgbouncer};
use zirbana_reverse_proxy::traefik::configuration::Http;
use zirbana_ssh::forwarding::Forward;
use zirbana_state::record::{ShareCredentials, draw};
use zirbana_valkey::access_control::AccessChange;

use crate::DriverError;
use crate::containers::{read_file, write_file};
use crate::ingress::proxies::{has_buckets, overwritable_buckets};
use crate::services::definitions::postgres::LIMITS;
use crate::services::definitions::traefik::BUCKETS;
use crate::services::postgres::tools::{HelperMode, with_helper};
use crate::services::postgres::{DatabaseRequest, role_names};
use crate::services::queues::{self, QueueChange, SCHEMA};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const OWNER: &str = "zirbana";

const BUCKET_RULES: RuleNames<'static> = RuleNames { public_statement: "ZirbanaPublicRead", expiration_rule: "zirbana-expire" };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    #[error("{member} serves no tenant")]
    Tenants { member: Member },
    #[error("the store keeps no loopback port for port {port} of `{instance}`")]
    Port { instance: Name, port: NonZero<u16> },
    #[error("the store's record of `{instance}` holds no {word}")]
    Secret { instance: Name, word: Generated },
    #[error("the store's record of `{instance}` holds no {word} of `{tenant}`")]
    TenantSecret { instance: Name, tenant: String, word: Generated },
}

#[derive(Debug)]
pub enum ShareRequests<'request> {
    Postgres(Vec<DatabaseRequest<'request>>),
    KeyValue(Vec<&'request str>),
    Seaweedfs(Vec<(&'request str, BucketSpec)>),
    Traefik(&'request [(Name, String)]),
}

struct StoredService<'name, 'record> {
    name: &'name Name,
    record: &'record zirbana_state::record::Instance,
}

impl<'record> StoredService<'_, 'record> {
    fn port(&self, container: NonZero<u16>) -> Result<NonZero<u16>, RecordError> {
        self.record.ports.get(&container).copied().ok_or_else(|| RecordError::Port { instance: self.name.clone(), port: container })
    }

    async fn valkey(&self) -> Result<zirbana_valkey::Server, DriverError> {
        Ok(zirbana_valkey::Server::connect(self.port(crate::services::definitions::valkey::PORT)?, self.secret(Generated::Password)?, Ready::within().into()).await?)
    }

    fn secret(&self, word: Generated) -> Result<&'record SecretString, RecordError> { self.record.secrets.get(&word).ok_or_else(|| RecordError::Secret { instance: self.name.clone(), word }) }

    fn kept(&self, share: &str, word: Generated) -> Result<&'record SecretString, RecordError> {
        self.record.share_secret(share, word).ok_or_else(|| RecordError::TenantSecret { instance: self.name.clone(), tenant: share.to_owned(), word })
    }

    fn spellings<'shares>(&'shares self, wanted: impl IntoIterator<Item = &'shares str>) -> BTreeSet<&'shares str> { iter::chain(wanted, self.record.shares.keys().map(String::as_str)).collect() }
}

#[derive(Debug, PartialEq)]
pub enum SharePlan {
    Databases(DatabasePlan),
    Users(Vec<AccessChange>),
    Buckets(Vec<TenantChange>),
    Routers(Option<Vec<u8>>),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct DatabasePlan {
    pub server: ServerPlan,
    pub queues: Vec<QueueChange>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn plan(
    requests: ShareRequests<'_>,
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::record::Instance,
    bound: NonZero<usize>,
) -> Result<SharePlan, NEVec<DriverError>> {
    let (steps, failures) = review(requests, docker, project, instance, record, bound).await?;
    NEVec::try_from_vec(failures).map_or(Ok(steps), Err)
}

pub(crate) async fn review(
    requests: ShareRequests<'_>,
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::record::Instance,
    bound: NonZero<usize>,
) -> Result<(SharePlan, Vec<DriverError>), NEVec<DriverError>> {
    let input = StoredService { name: instance, record };
    match requests {
        ShareRequests::Postgres(desired) => review_databases(docker, project, instance, record, &desired, bound).await.map(|(plan, failures)| (SharePlan::Databases(plan), failures)),
        ShareRequests::KeyValue(wanted) => {
            let users = input.valkey().await?.observe().await.map_err(DriverError::from)?;
            let desired = wanted.into_iter().collect::<BTreeSet<_>>();
            let (changes, failures): (Vec<_>, Vec<_>) = input
                .spellings(desired.iter().copied())
                .into_iter()
                .map(|user| {
                    let requested = desired.contains(user).then(|| input.kept(user, Generated::Password)).transpose()?;
                    Ok::<_, RecordError>(users.plan(user, requested))
                })
                .partition_result();
            Ok((SharePlan::Users(changes.into_iter().flatten().collect()), failures.into_iter().map(DriverError::from).collect()))
        }
        ShareRequests::Seaweedfs(wanted) => {
            let server = object_server(&input)?;
            let desired = wanted.into_iter().collect::<BTreeMap<_, _>>();
            let read = server.observe(input.spellings(desired.keys().copied()), bound).await;
            let (changes, failures): (Vec<_>, Vec<_>) = read
                .into_iter()
                .map(|(name, observed)| {
                    let observed = observed.map_err(raised)?;
                    let request = desired
                        .get(name)
                        .map(|&spec| {
                            let key = input.kept(name, Generated::AccessKeyId).map_err(DriverError::from)?;
                            Ok::<_, NEVec<DriverError>>((key.expose_secret(), spec))
                        })
                        .transpose()?;
                    observed.plan(name, request, BUCKET_RULES).map_err(raised)
                })
                .partition_result();
            Ok((SharePlan::Buckets(changes.into_iter().flatten().collect()), failures.into_iter().flatten().collect()))
        }
        ShareRequests::Traefik(unlocked) => {
            let proxy = container(project, instance, None)?;
            let held = read_file(docker, &proxy, BUCKETS).await.map_err(DriverError::from)?;
            let wanted = overwritable_buckets(unlocked.iter().map(|(front, spelling)| (front, spelling.as_str())));
            let rendered = wanted.render().map_err(DriverError::from)?;
            let update = match held.as_deref() != Some(rendered.as_slice()) {
                true => Some(rendered),
                false if has_buckets(&crate::ingress::observed(docker, &proxy).await?, &wanted) => None,
                false => held,
            };
            Ok((SharePlan::Routers(update), Vec::new()))
        }
    }
}

pub(crate) async fn review_databases(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::record::Instance,
    desired: &[DatabaseRequest<'_>],
    bound: NonZero<usize>,
) -> Result<(DatabasePlan, Vec<DriverError>), NEVec<DriverError>> {
    let pooler = container(project, instance, Some(POOLER))?;
    let target = container(project, instance, None)?;
    let server = postgres_server(postgres_address(instance, record)?, bound);
    let command = r#"for executable in /proc/[0-9]*/exe; do
case "$(readlink "$executable")" in
    */pgbouncer|*/pgbouncer\ \(deleted\)) exec cat "${executable%/*}/limits";;
esac
done
printf '%s\n' 'PgBouncer is not running' >&2
exit 1"#;
    let (limits, process, free) = tokio::join!(
        read_file(docker, &pooler, LIMITS),
        docker.output(&pooler, ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() }),
        postgres_space(docker, &target),
    );
    let open_files = process.map_err(DriverError::from).and_then(|limits| pgbouncer::open_file_limit(&limits).map_err(DriverError::from));
    let (limits, open_files) = Validated::from(limits.map_err(DriverError::from)).map2(Validated::from(open_files), |limits, open_files| (limits, open_files)).ok()?;
    let databases = desired.iter().map(DatabaseRequest::spec).collect::<Vec<_>>();
    let logins = queues::logins(desired);
    let recorded = recorded_roles(desired, record);
    let spec = ServerSpec { databases: &databases, logins: &logins, recorded: &recorded };
    let observed = server.observe(&spec, &credentials(record), Some(open_files), free).await.map_err(raised)?;
    let active = pgbouncer::active_limits(postgres_port(record, instance, POOLER_PORT)?, server.endpoints.password, limits.as_deref()).await.map_err(DriverError::from)?;
    let mut planned = spec.plan(&observed, active, bound).map_err(|refusals| DriverError::from(refused(&refusals, instance, desired)))?;
    let changing = planned
        .changes
        .iter()
        .filter_map(|change| match change {
            DatabaseChange::GrantPrivileges { database, .. }
            | DatabaseChange::AlterOwner { database, .. }
            | DatabaseChange::UpdateExtensions { database, .. }
            | DatabaseChange::SetExtensionPath { database, .. }
            | DatabaseChange::Configure { database, .. } => Some(database.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let compared = stream::iter(core::mem::take(&mut planned.changes))
        .map(|change| compare_schema((docker, project, instance), &server, (&observed, &changing), change))
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (changes, mut errors): (Vec<_>, Vec<_>) = compared.into_iter().partition_result();
    let work = stream::iter(desired)
        .map(async |request| {
            let planned = queues::plan(&server, request, observed.databases.contains_key(request.spelling)).await;
            planned.map_err(|source| (request.spelling.to_owned(), source))
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (work, unread): (Vec<_>, Vec<_>) = work.into_iter().partition_result();
    errors.extend(unread);
    let rejected = errors.iter().map(|(database, _)| database.as_str()).collect::<BTreeSet<_>>();
    let excluded = rejected.iter().flat_map(|&database| role_names(database).iter().map(str::to_owned).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
    planned.changes.extend(changes.into_iter().flatten().filter(|change| match change.target() {
        ChangeTarget::Database(database) => !rejected.contains(database),
        ChangeTarget::Role(role) => !excluded.contains(role),
    }));
    planned.pooler_limits = planned.pooler_limits.filter(|_| rejected.is_empty());
    let work = work.into_iter().flatten().filter(|change| !rejected.contains(change.database())).collect();
    Ok((DatabasePlan { server: planned, queues: work }, errors.into_iter().map(|(_, source)| source).collect()))
}

pub(crate) fn recorded_roles(desired: &[DatabaseRequest<'_>], record: &zirbana_state::record::Instance) -> BTreeMap<String, RoleNames> {
    let names = desired.iter().map(|request| request.spelling).chain(record.shares.keys().map(String::as_str)).collect::<BTreeSet<_>>();
    let generated = names.iter().flat_map(|name| EngineRole::VARIANTS.iter().map(move |&role| engine_role(name, role))).collect::<BTreeSet<_>>();
    names.into_iter().filter(|name| !generated.contains(*name)).map(|name| (name.to_owned(), role_names(name))).collect()
}

pub(crate) fn credentials(record: &zirbana_state::record::Instance) -> BTreeMap<String, &SecretString> {
    let credentials = record.shares.iter().flat_map(|(role, share)| match share {
        ShareCredentials::Login { password } => [Some((role.clone(), password)), None],
        ShareCredentials::Migrated { password, migrator } => [Some((role.clone(), password)), Some((engine_role(role, EngineRole::Migrator), migrator))],
        ShareCredentials::Key { .. } => [None, None],
    });
    credentials.flatten().collect()
}

pub(crate) fn refused(refusals: &NEVec<DatabaseRefusal>, instance: &Name, desired: &[DatabaseRequest<'_>]) -> zirbana_placement::PlanError {
    let refusals = refusals.nonempty_iter().map(|refusal| {
        let (database, field, reason) = match refusal {
            DatabaseRefusal::Connections { database, available } => (database, "limits", format!("`{instance}` leaves {available} connections to every replica of it")),
            DatabaseRefusal::SchemaManagement { database } => (database, "structure", "the database already took another folder".to_owned()),
            DatabaseRefusal::SchemaFile { database, path, problem } => {
                let problem = match problem {
                    MisplacedFile::Nested => "is inside a subfolder",
                    MisplacedFile::ExtensionCase => "writes `.sql` in another case",
                };
                (database, "structure", format!("`{}` {problem}, which its folder's transaction never runs", path.display()))
            }
        };
        let owner = desired.iter().find(|request| request.spelling == database).map(|request| Subject::Owner(request.owner.clone()));
        Site::from(owner.unwrap_or_else(|| Subject::Thing { kind: Kind::Instance, name: instance.clone() })).keys(&["postgres", field]).refuse(reason)
    });
    zirbana_placement::PlanError::Refused(refusals.collect())
}

async fn postgres_space(docker: &Docker, target: &str) -> Option<u64> {
    let command = ["sh", "-c", r#"stat -f -c '%a %S' "$PGDATA""#].map(str::to_owned);
    let config = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
    let measured = docker.output(target, config).await.ok()?;
    let (available, block) = core::str::from_utf8(&measured).ok()?.split_ascii_whitespace().next_tuple()?;
    available.parse::<u64>().ok()?.checked_mul(block.parse().ok()?)
}

async fn compare_schema(
    (docker, project, instance): (&Docker, &Project, &Name),
    server: &Server<'_>,
    (observed, changing): (&LiveState, &BTreeSet<String>),
    change: DatabaseChange,
) -> Result<Option<DatabaseChange>, (String, DriverError)> {
    let DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest } = change else { return Ok(Some(change)) };
    let Some(found) = observed.databases.get(&database).filter(|_| !changing.contains(&database)) else {
        return Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest }));
    };
    match plan_schema(docker, project, instance, &database, &roles.owner, server.endpoints.password, &files, &allowed_hazards).await {
        Ok(plans) if plans.is_empty() && found.schema.digest() == Some(&digest) => Ok(None),
        Ok(plans) => Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Planned(plans), digest })),
        Err(source) => Err((database, source)),
    }
}

#[expect(clippy::too_many_arguments, reason = "The schema helper needs the container's location, the database and its declaration")]
async fn plan_schema(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    database: &str,
    owner: &str,
    administrator: &SecretString,
    files: &[(PathBuf, Vec<u8>)],
    allowed_hazards: &BTreeSet<HazardKind>,
) -> Result<Vec<SchemaPlan>, DriverError> {
    let [secret, fence] = [(); 2].map(|()| draw(Generated::Password, &mut UnwrapErr(SysRng)));
    with_helper(docker, project, instance, HelperMode::Shadow { password: &secret, database }, async |helper| {
        let target = helper.administrator(instance.as_ref(), database, administrator);
        let scratch = helper.administrator("127.0.0.1", database, &secret);
        schema::plan(target, scratch, PlanRequest { owner, files, allowed_hazards, reserved_schemas: &[SCHEMA], fence: &fence }).await
    })
    .await
}

async fn apply_schema(docker: &Docker, project: &Project, instance: &Name, database: &str, (owner, password): (&str, &SecretString), plans: &[SchemaPlan]) -> Result<(), DriverError> {
    if !plans.iter().any(SchemaPlan::is_executable) {
        return Ok(());
    }
    with_helper(docker, project, instance, HelperMode::SchemaApply, async |helper| {
        let target = ToolSession { user: owner, ..helper.administrator(instance.as_ref(), database, password) };
        let applied = schema::apply(target, plans, &[SCHEMA]).await;
        applied.map_err(|InterruptedApply { schema, completed, source }| DriverError::SchemaApply { database: database.to_owned(), schema, completed, source: Box::new(source) })
    })
    .await
}

pub async fn apply(docker: &Docker, project: &Project, instance: &Name, record: &zirbana_state::record::Instance, steps: &SharePlan) -> Result<BTreeSet<String>, NEVec<DriverError>> {
    let bound = std::thread::available_parallelism().map_err(DriverError::from)?;
    let (created, failures) = reconcile(docker, project, instance, record, steps, bound).await?;
    NEVec::try_from_vec(failures).map_or(Ok(created), Err)
}

pub(crate) async fn reconcile(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::record::Instance,
    steps: &SharePlan,
    bound: NonZero<usize>,
) -> Result<(BTreeSet<String>, Vec<DriverError>), NEVec<DriverError>> {
    let input = StoredService { name: instance, record };
    match steps {
        SharePlan::Databases(plan) => reconcile_databases(docker, project, instance, record, plan, bound).await,
        SharePlan::Users(users) => {
            let connection = input.valkey().await?;
            let outcome = connection.apply(users).await.map_err(DriverError::from)?;
            let errors = outcome.users.into_iter().map(|(_, result)| result).chain([outcome.saved]).filter_map(Result::err);
            Ok((BTreeSet::new(), errors.map(DriverError::from).collect()))
        }
        SharePlan::Buckets(buckets) => {
            let server = object_server(&input)?;
            let outcome = server.apply(buckets, |user| input.kept(user, Generated::AccessKeyId).ok().zip(input.kept(user, Generated::SecretAccessKey).ok()), bound).await;
            let errors = outcome.into_values().filter_map(|outcome| outcome.failed).map(|(_, error)| error);
            Ok((BTreeSet::new(), errors.map(DriverError::from).collect()))
        }
        SharePlan::Routers(None) => Ok((BTreeSet::new(), Vec::new())),
        SharePlan::Routers(Some(file)) => {
            let proxy = container(project, instance, None)?;
            let wanted = Http::read(file).map_err(DriverError::from)?;
            write_file(docker, &proxy, BUCKETS, crate::services::definitions::traefik::USER, file).await.map_err(DriverError::from)?;
            let deadline = tokio::time::Instant::now() + core::time::Duration::from(Ready::within());
            let mut pauses = ConstantBuilder::default().without_max_times().build();
            let mut last = None;
            let expired =
                |error: Option<DriverError>| NEVec::new(error.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, format!("Traefik has yet to load the bucket routes on {proxy}")).into()));
            loop {
                match tokio::time::timeout_at(deadline, crate::ingress::observed(docker, &proxy)).await {
                    Ok(Ok(observed)) if has_buckets(&observed, &wanted) => break,
                    Ok(Ok(_)) => last = None,
                    Ok(Err(error)) => last = Some(error),
                    Err(_) => return Err(expired(last)),
                }
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    return Err(expired(last));
                }
                tokio::time::sleep(pauses.next().unwrap_or_default().min(remaining)).await;
            }
            Ok((BTreeSet::new(), Vec::new()))
        }
    }
}

pub(crate) async fn reconcile_databases(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    record: &zirbana_state::record::Instance,
    DatabasePlan { server: ServerPlan { changes, pooler_limits }, queues: work }: &DatabasePlan,
    bound: NonZero<usize>,
) -> Result<(BTreeSet<String>, Vec<DriverError>), NEVec<DriverError>> {
    let input = StoredService { name: instance, record };
    let server = postgres_server(postgres_address(instance, record)?, bound);
    let applied = server.apply(changes, &|role| record.share_secret(role, Generated::Password)).await;
    let is_ready = |target: ChangeTarget<'_>| applied.get(&target).is_none_or(|outcome| outcome.failure.is_none());
    let ready_work = work.iter().filter(|change| is_ready(ChangeTarget::Database(change.database())) && change.required_role().is_none_or(|role| is_ready(ChangeTarget::Role(role))));
    let queued = stream::iter(zirbana::errors::grouped::<_, _, Vec<_>>(ready_work.map(|change| (change.database(), [change]))))
        .map(async |(_, group)| {
            for change in group {
                queues::apply(&server, change, |role| Ok(input.kept(role, Generated::Password)?.clone())).await?;
            }
            Ok::<_, DriverError>(())
        })
        .buffered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    let schemas = changes.iter().filter_map(|change| match change {
        DatabaseChange::ApplySchema { database, roles, schema, digest } if is_ready(ChangeTarget::Database(database)) => Some((database, roles, schema, digest)),
        _ => None,
    });
    let outcomes = stream::iter(schemas)
        .map(async |(database, roles, wanted, digest)| {
            let password = input.kept(&roles.owner, Generated::Password)?;
            let compared;
            let plans = match wanted {
                Comparison::Planned(plans) => plans,
                Comparison::Deferred { files, allowed_hazards } => {
                    compared = plan_schema(docker, project, instance, database, &roles.owner, server.endpoints.password, files, allowed_hazards).await?;
                    &compared
                }
            };
            apply_schema(docker, project, instance, database, (&roles.owner, password), plans).await?;
            Ok::<_, DriverError>(server.record_schema_digest(database, roles, digest).await?)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let pool = OptionFuture::from(pooler_limits.as_ref().map(async |file| {
        let pooler = container(project, instance, Some(POOLER))?;
        write_file(docker, &pooler, LIMITS, crate::services::definitions::postgres::USER, file).await?;
        Ok(pgbouncer::reload(input.port(POOLER_PORT)?, server.endpoints.password, file).await?)
    }))
    .await;
    let created = applied
        .values()
        .flat_map(|outcome| &outcome.completed)
        .filter_map(|change| match change {
            DatabaseChange::CreateDatabase { database, .. } => Some(database.clone()),
            _ => None,
        })
        .collect();
    let failures = applied.into_values().filter_map(|outcome| match outcome.failure {
        Some(ApplyError::Failed { error, .. }) => Some(DriverError::from(error)),
        Some(ApplyError::Blocked { .. }) | None => None,
    });
    let errors = failures.chain(queued).chain(outcomes.into_iter().chain(pool).filter_map(Result::err)).collect();
    Ok((created, errors))
}

pub(crate) const fn postgres_server(endpoints: Endpoints<'_>, concurrency: NonZero<usize>) -> Server<'_> { Server { endpoints, owner: OWNER, reserved_schemas: &[SCHEMA], concurrency } }

pub(crate) fn postgres_address<'record>(name: &Name, record: &'record zirbana_state::record::Instance) -> Result<Endpoints<'record>, DriverError> {
    let input = StoredService { name, record };
    Ok(Endpoints { server: input.port(PORT)?, pooler: Some(input.port(POOLER_PORT)?), password: input.secret(Generated::Password)?, .. })
}

pub(crate) async fn with_pooler<T, E>(docker: &Docker, port: NonZero<u16>, password: &SecretString, run: impl AsyncFnOnce(NonZero<u16>, &SecretString) -> Result<T, E>) -> Result<T, E>
where E: From<DockerError> {
    let forward = match docker.host() {
        Host::Ssh(connection) => Some(connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await.map_err(DockerError::from)?),
        _ => None,
    };
    let local = forward.as_ref().map_or(port, Forward::port);
    let observed = run(local, password).await;
    let closed = OptionFuture::from(forward.map(Forward::close)).await.transpose().map_err(DockerError::from);
    match (observed, closed) {
        (Ok(value), Ok(_)) => Ok(value),
        (Ok(_), Err(error)) => Err(E::from(error)),
        (Err(error), Ok(_)) => Err(error),
        (Err(error), Err(close)) => {
            tracing::warn!(%close, "could not close forwarded pooler port");
            Err(error)
        }
    }
}

fn port(input: &StoredService<'_, '_>, member: Member) -> Result<NonZero<u16>, DriverError> {
    let [port] = ports(member) else { return Err(RecordError::Tenants { member }.into()) };
    input.port(*port).map_err(DriverError::from)
}

fn object_server(input: &StoredService<'_, '_>) -> Result<seaweedfs::Server, DriverError> {
    let port = port(input, Member::Seaweedfs)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
    let key = input.secret(Generated::AccessKeyId)?;
    let secret = input.secret(Generated::SecretAccessKey)?;
    let access = AccessKey { id: key.expose_secret(), secret: secret.expose_secret(), session_token: None };
    Ok(seaweedfs::Server::connect(&format!("http://{address}"), zirbana_placement::catalog::REGION, access, core::time::Duration::from(Ready::within())))
}

pub(crate) fn postgres_port(record: &zirbana_state::record::Instance, instance: &Name, port: NonZero<u16>) -> Result<NonZero<u16>, DriverError> {
    Ok(StoredService { name: instance, record }.port(port)?)
}

pub(crate) fn postgres_admin<'record>(record: &'record zirbana_state::record::Instance, instance: &Name) -> Result<&'record SecretString, DriverError> {
    Ok(StoredService { name: instance, record }.secret(Generated::Password)?)
}

pub(crate) fn raised<E>(failures: NEVec<E>) -> NEVec<DriverError>
where DriverError: From<E> {
    failures.into_nonempty_iter().map(DriverError::from).collect()
}

pub(crate) fn container(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, DriverError> {
    crate::ownership::unit(project, instance, unit).map_err(|invalid| zirbana_placement::PlanError::from(invalid).into())
}
