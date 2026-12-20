use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use backon::{BackoffBuilder, ConstantBuilder};
use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use futures::stream::{self, StreamExt};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::{ExposeSecret, SecretString};
use strum::VariantArray;
use zirbana_docker::archive::{read, written};
use zirbana_docker::endpoint::{Docker, Reach};
use zirbana_docker::DockerError;
use zirbana_docker::project::Project;
use zirbana_document::catalog::postgres::{EngineRole, LIMITS, POOLER, POOLER_PORT, PORT, engine_role};
use zirbana_document::catalog::traefik::BUCKETS;
use zirbana_document::catalog::{Member, ports};
use zirbana_document::category::Category;
use zirbana_document::error::Subject;
use zirbana_document::identity::Kind;
use zirbana_document::names::Name;
use zirbana_document::process::Ready;
use zirbana_document::secret::Generated;
use zirbana_plan::services::spelled;
use zirbana_shares::error::ShareFailure;
use zirbana_shares::postgres::server::Address;
use zirbana_shares::postgres::structure::Structure;
use zirbana_shares::postgres::{Change, Desired, Home, Interruption, Plan, Row, Server, Target, pooler};
use zirbana_shares::redis;
use zirbana_shares::seaweedfs::{self, Action, BucketPolicy};
use zirbana_shares::traefik::Routes;
use zirbana_ssh::forward::Forward;
use zirbana_state::record::ShareCredentials;

use crate::DriverError;
use crate::structure;

#[derive(Debug)]
pub enum ShareRequests<'request> {
    Postgres(Vec<Desired<'request>>),
    KeyValue(Vec<&'request str>),
    Seaweedfs(Vec<(&'request str, BucketPolicy)>),
    Traefik(&'request [(Name, String)]),
}

struct StoredService<'name, 'record> {
    name: &'name Name,
    record: &'record zirbana_state::record::Instance,
}

impl<'record> StoredService<'_, 'record> {
    fn port(&self, container: NonZero<u16>) -> Result<NonZero<u16>, ShareFailure> {
        self.record.ports.get(&container).copied().ok_or_else(|| ShareFailure::Unported { instance: self.name.clone(), port: container })
    }

    async fn redis(&self) -> Result<redis::Server, ShareFailure> {
        redis::Server::connect(self.port(zirbana_document::catalog::redis::PORT)?, self.secret(Generated::Password)?, Ready::within().into()).await
    }

    fn secret(&self, word: Generated) -> Result<&'record SecretString, ShareFailure> { self.record.secrets.get(&word).ok_or_else(|| ShareFailure::Unkept { instance: self.name.clone(), word }) }

    fn kept(&self, share: &str, word: Generated) -> Result<&'record SecretString, ShareFailure> {
        self.record.share_secret(share, word).ok_or_else(|| ShareFailure::Keyless { instance: self.name.clone(), share: share.to_owned(), word })
    }

    fn spellings<'shares>(&'shares self, wanted: impl IntoIterator<Item = &'shares str>) -> BTreeSet<&'shares str> { iter::chain(wanted, self.record.shares.keys().map(String::as_str)).collect() }
}

#[derive(Debug, PartialEq)]
pub enum SharePlan {
    Databases(Plan),
    Users(Vec<redis::Change>),
    Buckets(Vec<Action>),
    Routers(Option<Vec<u8>>),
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
            let users = input.redis().await.map_err(DriverError::from)?.observe().await.map_err(DriverError::from)?;
            let desired = wanted.into_iter().collect::<BTreeSet<_>>();
            let (changes, failures): (Vec<_>, Vec<_>) = input
                .spellings(desired.iter().copied())
                .into_iter()
                .map(|user| {
                    let requested = desired.contains(user).then(|| input.kept(user, Generated::Password)).transpose()?;
                    Ok::<_, ShareFailure>(users.plan(user, requested))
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
                    let observed = observed?;
                    let request = desired
                        .get(name)
                        .map(|&policy| {
                            let key = input.kept(name, Generated::AccessKeyId)?;
                            Ok::<_, ShareFailure>((key.expose_secret(), policy))
                        })
                        .transpose()?;
                    seaweedfs::plan(name, request, &observed)
                })
                .partition_result();
            Ok((SharePlan::Buckets(changes.into_iter().flatten().collect()), failures.into_iter().flatten().map(DriverError::from).collect()))
        }
        ShareRequests::Traefik(unlocked) => {
            let proxy = container(project, instance, None)?;
            let held = read(docker, &proxy, BUCKETS).await.map_err(DriverError::from)?;
            let wanted = Routes::buckets(unlocked.iter().map(|(front, spelling)| (front, spelling.as_str()))).map_err(DriverError::from)?;
            let update = match wanted.changed(held.as_deref()).map_err(DriverError::from)? {
                Some(update) => Some(update),
                None if wanted.buckets_loaded(&crate::ingress::local_query(docker, &proxy, "/api/rawdata").await?) => None,
                None => held,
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
    desired: &[Desired<'_>],
    bound: NonZero<usize>,
) -> Result<(Plan, Vec<DriverError>), NEVec<DriverError>> {
    let pooler = container(project, instance, Some(POOLER))?;
    let target = container(project, instance, None)?;
    let address = postgres_address(instance, record)?;
    let command = r#"for executable in /proc/[0-9]*/exe; do
case "$(readlink "$executable")" in
    */pgbouncer|*/pgbouncer\ \(deleted\)) exec cat "${executable%/*}/limits";;
esac
done
printf '%s\n' 'PgBouncer is not running' >&2
exit 1"#;
    let (limits, process, free) = tokio::join!(
        read(docker, &pooler, LIMITS),
        docker.output(&pooler, ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() }),
        postgres_space(docker, &target),
    );
    let (limits, nofile) = match (
        limits.map_err(DriverError::from),
        process.map_err(DriverError::from).and_then(|bytes| zirbana_shares::postgres::pooler_nofile(&bytes).map_err(DriverError::from)),
    ) {
        (Ok(limits), Ok(nofile)) => (limits, nofile),
        (Err(first), Err(second)) => {
            let mut errors = NEVec::new(first);
            errors.push(second);
            return Err(errors);
        }
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => return Err(NEVec::new(error)),
    };
    let credentials = record
        .shares
        .iter()
        .flat_map(|(role, share)| match share {
            ShareCredentials::Login { password } => [Some((role.clone(), password)), None],
            ShareCredentials::Migrated { password, migrator } => [Some((role.clone(), password)), Some((engine_role(role, EngineRole::Migrator), migrator))],
            ShareCredentials::Key { .. } => [None, None],
        })
        .flatten()
        .collect();
    let held = record.shares.keys().map(String::as_str).collect();
    let server = zirbana_shares::postgres::server::observe(address, desired, &held, &credentials, bound, nofile, free).await.map_err(raised)?;
    let active = pooler::active(address.pooler, address.password, limits.as_deref()).await.map_err(DriverError::from)?;
    let within = Subject::Thing { kind: Kind::Instance, name: instance.clone() };
    let mut planned = zirbana_shares::postgres::plan(desired, &server, active, bound, &within).map_err(|refusals| DriverError::from(ShareFailure::Refused(refusals)))?;
    let changing = planned
        .steps
        .iter()
        .filter_map(|step| match step {
            Change::Grant { database, .. } | Change::Own { database, .. } | Change::Extensions { database, .. } | Change::ExtensionPath { database, .. } | Change::Configure { database, .. } => Some(database.clone()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let observed = stream::iter(core::mem::take(&mut planned.steps))
        .map(|step| prepare_structure((docker, project, instance, address.password), &server, &changing, step))
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let (structures, errors): (Vec<_>, Vec<_>) = observed.into_iter().partition_map(core::convert::identity);
    let rejected = errors.iter().map(|(database, _)| database.as_str()).collect::<BTreeSet<_>>();
    let excluded = rejected.iter().flat_map(|&database| iter::once(database.to_owned()).chain(EngineRole::VARIANTS.iter().map(move |&kind| engine_role(database, kind)))).collect::<BTreeSet<_>>();
    planned.steps.extend(structures.into_iter().flatten().filter(|step| match step.target() {
        Target::Database(database) => !rejected.contains(database),
        Target::Role(role) => !excluded.contains(role),
    }));
    planned.limits = planned.limits.filter(|_| rejected.is_empty());
    Ok((planned, errors.into_iter().map(|(_, source)| source).collect()))
}

async fn postgres_space(docker: &Docker, target: &str) -> Option<u64> {
    let command = ["sh", "-c", r#"stat -f -c '%a %S' "$PGDATA""#].map(str::to_owned);
    let config = ExecConfig { cmd: Some(command.into()), ..ExecConfig::default() };
    let measured = docker.output(target, config).await.ok()?;
    let (available, block) = core::str::from_utf8(&measured).ok()?.split_ascii_whitespace().next_tuple()?;
    available.parse::<u64>().ok()?.checked_mul(block.parse().ok()?)
}

async fn prepare_structure(
    (docker, project, instance, secret): (&Docker, &Project, &Name, &SecretString),
    server: &Server,
    changing: &BTreeSet<String>,
    change: Change,
) -> Either<Option<Change>, (String, DriverError)> {
    let Change::Apply { database, structure: Structure::Declared { files, allow }, hash } = change else {
        return Either::Left(Some(change));
    };
    let found = server.shares.get(&database).and_then(|share| share.database.as_ref()).filter(|_| !changing.contains(&database));
    let Some(found) = found else {
        return Either::Left(Some(Change::Apply { database, structure: Structure::Declared { files, allow }, hash }));
    };
    match structure::prepare(docker, project, instance, &database, secret, &files, &allow).await {
        Ok(native) => Either::Left((!native.is_empty() || found.structure.digest() != Some(&hash)).then_some(Change::Apply { database, structure: Structure::Planned(native), hash })),
        Err(source) => Either::Right((database, source)),
    }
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
            let connection = input.redis().await.map_err(DriverError::from)?;
            let outcome = connection.apply(users).await.map_err(DriverError::from)?;
            let errors = outcome.users.into_iter().map(|(_, result)| result).chain([outcome.saved]).filter_map(Result::err);
            Ok((BTreeSet::new(), errors.map(DriverError::from).collect()))
        }
        SharePlan::Buckets(buckets) => {
            let server = object_server(&input)?;
            let outcome = server.apply(buckets, |user| Ok((input.kept(user, Generated::AccessKeyId)?, input.kept(user, Generated::SecretAccessKey)?)), bound).await;
            let errors = outcome.into_values().filter_map(|outcome| outcome.failed).flat_map(|(_, errors)| errors);
            Ok((BTreeSet::new(), errors.map(DriverError::from).collect()))
        }
        SharePlan::Routers(None) => Ok((BTreeSet::new(), Vec::new())),
        SharePlan::Routers(Some(file)) => {
            let proxy = container(project, instance, None)?;
            let wanted = Routes::read(file).map_err(DriverError::from)?;
            written(docker, &proxy, BUCKETS, zirbana_document::catalog::traefik::USER, file).await.map_err(DriverError::from)?;
            let deadline = tokio::time::Instant::now() + core::time::Duration::from(Ready::within());
            let mut pauses = ConstantBuilder::default().without_max_times().build();
            let mut last = None;
            let expired = |error: Option<DriverError>| {
                NEVec::new(error.unwrap_or_else(|| io::Error::new(io::ErrorKind::TimedOut, format!("Traefik has yet to load the bucket routes on {proxy}")).into()))
            };
            loop {
                match tokio::time::timeout_at(deadline, crate::ingress::local_query(docker, &proxy, "/api/rawdata")).await {
                    Ok(Ok(observed)) if wanted.buckets_loaded(&observed) => break,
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
    Plan { steps: databases, limits }: &Plan,
    bound: NonZero<usize>,
) -> Result<(BTreeSet<String>, Vec<DriverError>), NEVec<DriverError>> {
    let input = StoredService { name: instance, record };
    let address = postgres_address(instance, record)?;
    let applied = zirbana_shares::postgres::server::apply(address, databases, &|role| input.kept(role, Generated::Password), bound).await;
    let structures = databases.iter().filter_map(|step| match step {
        Change::Apply { database, structure, hash } if applied.get(&Target::Database(database)).is_some_and(|outcome| outcome.interruption.is_none()) => Some((database, structure, hash)),
        _ => None,
    });
    let outcomes = stream::iter(structures)
        .map(async |(database, wanted, hash)| {
            let role = engine_role(database, EngineRole::Migrator);
            let password = input.kept(&role, Generated::Password).map_err(DriverError::from)?;
            let prepared;
            let native = match wanted {
                Structure::Planned(native) => native,
                Structure::Declared { files, allow } => {
                    prepared = structure::prepare(docker, project, instance, database, address.password, files, allow).await?;
                    &prepared
                }
            };
            structure::apply(docker, project, instance, database, password, native).await?;
            zirbana_shares::postgres::server::recorded_structure(address, database, hash).await.map_err(raised)
        })
        .buffered(bound.get())
        .collect::<Vec<_>>()
        .await;
    let pool = OptionFuture::from(limits.as_ref().map(async |file| {
        let pooler = container(project, instance, Some(POOLER))?;
        written(docker, &pooler, LIMITS, zirbana_document::catalog::postgres::USER, file).await.map_err(DriverError::from)?;
        pooler::reload(address, file).await.map_err(raised)
    }))
    .await;
    let created = applied
        .values()
        .flat_map(|outcome| &outcome.completed)
        .filter_map(|operation| match operation {
            Change::CreateDatabase { name, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    let failures = applied.into_values().filter_map(|outcome| match outcome.interruption {
        Some(Interruption::Failed { error, .. }) => Some(raised(error)),
        Some(Interruption::Close(error)) => Some(NEVec::new(error.into())),
        Some(Interruption::Blocked { .. }) | None => None,
    });
    let errors = failures.chain(outcomes.into_iter().chain(pool).filter_map(Result::err)).flat_map(|failures| failures.into_nonempty_iter().into_iter()).collect();
    Ok((created, errors))
}

pub(crate) fn postgres_address<'record>(name: &Name, record: &'record zirbana_state::record::Instance) -> Result<Address<'record>, DriverError> {
    let input = StoredService { name, record };
    Ok(Address { server: input.port(PORT)?, pooler: input.port(POOLER_PORT)?, password: input.secret(Generated::Password)? })
}

pub(crate) async fn with_pooler<T, E>(docker: &Docker, port: NonZero<u16>, password: &SecretString, run: impl AsyncFnOnce(NonZero<u16>, &SecretString) -> Result<T, E>) -> Result<T, E>
where E: From<DockerError> {
    let forward = match docker.reach() {
        Reach::Machine(connection) => Some(connection.forward_local((Ipv4Addr::LOCALHOST, 0).into(), SocketAddr::from((Ipv4Addr::LOCALHOST, port.get())).into()).await.map_err(DockerError::from)?),
        Reach::Socket(_) | Reach::Lima(_) => None,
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
    let [port] = ports(member) else { return Err(ShareFailure::Unshared { member }.into()) };
    input.port(*port).map_err(DriverError::from)
}

fn object_server(input: &StoredService<'_, '_>) -> Result<seaweedfs::Server, DriverError> {
    let port = port(input, Member::Seaweedfs)?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
    let key = input.secret(Generated::AccessKeyId)?;
    let secret = input.secret(Generated::SecretAccessKey)?;
    Ok(seaweedfs::Server::connect(&format!("http://{address}"), zirbana_document::catalog::seaweedfs::REGION, key, secret, core::time::Duration::from(Ready::within())))
}

pub(crate) fn postgres_port(record: &zirbana_state::record::Instance, instance: &Name, port: NonZero<u16>) -> Result<NonZero<u16>, DriverError> {
    Ok(StoredService { name: instance, record }.port(port)?)
}

pub(crate) fn postgres_admin<'record>(record: &'record zirbana_state::record::Instance, instance: &Name) -> Result<&'record SecretString, DriverError> {
    Ok(StoredService { name: instance, record }.secret(Generated::Password)?)
}

fn raised(failures: NEVec<ShareFailure>) -> NEVec<DriverError> { failures.into_nonempty_iter().map(DriverError::from).collect() }

pub(crate) fn container(project: &Project, instance: &Name, unit: Option<&str>) -> Result<String, DriverError> {
    zirbana_docker::project::unit(project, instance, unit).map_err(|refusal| zirbana_plan::PlanError::Refused(NEVec::new(refusal)).into())
}

#[must_use]
pub fn worked(queues: &BTreeSet<zirbana_plan::services::Work>, streams: &BTreeSet<zirbana_plan::services::Work>) -> (Vec<Row>, BTreeMap<String, usize>) {
    let kinds = [(queues, Category::Queue, false), (streams, Category::Stream, true)];
    let rows = kinds.into_iter().flat_map(|(listed, category, stream)| listed.iter().map(move |work| (work, category, stream)));
    let (work, senders): (Vec<_>, Vec<_>) = rows
        .map(|(zirbana_plan::services::Work { name, home }, category, stream)| {
            let (home, replicas) = match home {
                zirbana_plan::services::Home::Here { retention, senders } => {
                    let replicas = senders.iter().map(|(owner, &copies)| (spelled(owner, Category::RelationalDatabase), copies)).collect::<Vec<_>>();
                    (Home::Here { retention: *retention.as_ref(), senders: replicas.iter().map(|(role, _)| role.clone()).collect() }, replicas)
                }
                zirbana_plan::services::Home::There(app) => (Home::There { receiver: app.name().to_string() }, Vec::new()),
            };
            (Row { name: spelled(name, category), stream, home }, replicas)
        })
        .unzip();
    (work, senders.into_iter().flatten().collect())
}
