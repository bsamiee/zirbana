use core::iter;
use core::mem::DropGuard;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::path::Path;

use bollard::models::{ContainerInspectResponse, HealthStatusEnum};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::runtime::Handle;
use validated::Validated;
use zirbana_docker::containers::ports::endpoint;
use zirbana_docker::containers::{has_ended, is_running, labels};
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock};

use super::containers::{self, PASSWORD};
use super::helpers::draw;
use super::{Configuration, Container, Ports};
use crate::connection::{Endpoints, execute, execute_formatted, identifier, literal, milliseconds};
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::errors::PostgresError;
use crate::installation::{LOCK_TIMEOUT, MAX_IDENTIFIER_LENGTH, PORT, RoleNames};
use crate::pgbouncer;
use crate::roles::login;
use crate::roles::privileges::Reach;
use crate::schema::{Declaration, digest};
use crate::server::Server;
use crate::statements::{Description, describe_all};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "postgres";

const CONCURRENCY: NonZero<usize> = NonZero::new(4).unwrap();

const STATEMENT_TIMEOUT: Duration = Duration::from_secs(15);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct FixtureDatabase<'request> {
    pub name: &'request str,
    pub extensions: &'request BTreeMap<String, Option<String>> = const { &BTreeMap::new() },
    pub settings: &'request BTreeMap<String, String> = const { &BTreeMap::new() },
    pub schema: Option<Declaration<'request>> = None,
    pub reserved_schemas: &'request [&'request str] = &[],
    pub reserved_connections: u32 = 1,
    pub temp_file_percent: Option<NonZero<u8>> = None,
}

impl FixtureDatabase<'_> {
    fn template(&self) -> String {
        let Self { extensions, settings, schema, reserved_schemas, temp_file_percent, .. } = self;
        let stated = serde_json::json!([extensions, settings, reserved_schemas, temp_file_percent, schema.map(Declaration::digest)]);
        format!("template_{:.32}", digest([stated.to_string()]))
    }

    fn copy(&self) -> String {
        let suffix = format!("_{:016x}", UnwrapErr(SysRng).random::<u64>());
        let (name, _) = self.name.split_at(self.name.floor_char_boundary(MAX_IDENTIFIER_LENGTH - RoleNames::derived(&suffix).owner.len()));
        format!("{name}{suffix}")
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Isolation<'lock> {
    Exclusive,
    Durable,
    Shared { lock: &'lock Path },
}

#[derive(Debug)]
#[must_use]
pub struct Fixture {
    pub database: String,
    pub ports: Ports,
    pub password: SecretString,
    pub reader_password: SecretString,
    lock_timeout: Duration,
    allocation: Allocation,
}

#[derive(Debug)]
struct Allocation {
    docker: Docker,
    project: Project,
    runtime: Handle,
    held: Option<Held>,
}

#[derive(Debug)]
enum Held {
    Server { containers: NEVec<ContainerSpec> },
    Database { name: String, serving: Serving },
}

#[derive(Debug, Clone)]
struct Serving {
    ports: Ports,
    password: SecretString,
    id: String,
}

impl Serving {
    const fn server<'server>(&'server self, docker: &'server Docker, project: &'server Project, reserved_schemas: &'server [&'server str]) -> Server<'server> {
        let container = Some(Container { docker, project, name: NAME });
        let endpoints = Endpoints { server: self.ports.server, pooler: Some(self.ports.pooler), password: &self.password, container, .. };
        Server { endpoints, owner: NAME, reserved_schemas, concurrency: CONCURRENCY, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LEASES]

impl Fixture {
    pub async fn lease(docker: &Docker, project: &Project, configuration: &Configuration<'_>, declared: &FixtureDatabase<'_>, isolation: Isolation<'_>) -> Result<Self, PostgresError> {
        let scope = match isolation {
            Isolation::Exclusive | Isolation::Durable => format!("{:032x}", UnwrapErr(SysRng).random::<u128>()),
            Isolation::Shared { .. } => {
                let started = serde_json::json!([env!("CARGO_PKG_VERSION"), configuration.image.reference, configuration.parameters()?, configuration.planned()]);
                format!("{:.16}", digest([started.to_string()]))
            }
        };
        let project = Project { name: format!("{project}.{scope}"), ..project.clone() };
        let passwords = [draw(), draw()];
        let allocated = |held| Allocation { docker: docker.clone(), project: project.clone(), runtime: Handle::current(), held: Some(held) };
        let (allocation, database, ports) = match isolation {
            Isolation::Exclusive | Isolation::Durable => {
                let containers = containers::specs((&project, NAME, &draw()), configuration, None, matches!(isolation, Isolation::Durable))?;
                let held = Held::Server { containers: containers.clone() };
                let prepared = Box::pin(async {
                    let serving = run(docker, &project, containers).await?;
                    provision(&serving.server(docker, &project, declared.reserved_schemas), declared, declared.name, &passwords).await?;
                    Ok(serving.ports)
                });
                let (allocation, ports) = allocated(held).completed(prepared).await?;
                (allocation, declared.name.to_owned(), ports)
            }
            Isolation::Shared { lock } => {
                let serving = reached(docker, &project, configuration, lock).await?;
                let (server, database) = (serving.server(docker, &project, declared.reserved_schemas), declared.copy());
                let held = Held::Database { name: database.clone(), serving: serving.clone() };
                let (allocation, ()) = allocated(held).completed(copy(&server, declared, &database, &passwords)).await?;
                (allocation, database, serving.ports)
            }
        };
        let [password, reader_password] = passwords;
        let lock_timeout = declared.schema.map_or(LOCK_TIMEOUT, |schema| schema.lock_timeout);
        Ok(Self { database, ports, password, reader_password, lock_timeout, allocation })
    }

    pub async fn stop(&self) -> Result<(), PostgresError> {
        self.allocation.durable()?;
        Container { docker: &self.allocation.docker, project: &self.allocation.project, name: NAME }.stop().await
    }

    pub async fn crash(&self) -> Result<(), PostgresError> {
        let server = &self.allocation.durable()?.first().name;
        Ok(self.allocation.docker.api().kill_container(server, None).await.map_err(DockerError::from)?)
    }

    pub async fn start(&mut self) -> Result<(), PostgresError> {
        let containers = self.allocation.durable()?.clone();
        self.ports = run(&self.allocation.docker, &self.allocation.project, containers).await?.ports;
        Ok(())
    }

    pub async fn release(&mut self) -> Result<(), PostgresError> { self.allocation.release().await }

    pub async fn describe(&self, statements: BTreeMap<String, String>) -> Result<Vec<(String, Description)>, PostgresError> {
        let Allocation { docker, project, .. } = &self.allocation;
        let endpoints = Endpoints { server: self.ports.server, password: &self.password, container: Some(Container { docker, project, name: NAME }), .. };
        let limits = [("statement_timeout", STATEMENT_TIMEOUT), ("lock_timeout", self.lock_timeout.min(STATEMENT_TIMEOUT))].map(|(name, limit)| (name, format!("{}ms", milliseconds(limit))));
        let options = endpoints.login(&self.database, &self.password, &self.database)?.statement_cache_capacity(0).options(limits);
        let describing = endpoints.opened(options, async |connection| {
            let named = statements.iter().map(|(name, sql)| (name.as_str(), AssertSqlSafe(sql.as_str()))).collect::<Vec<_>>();
            let described = describe_all(connection, named).await.map_err(|refused| PostgresError::independent(refused.into_nonempty_iter().map(PostgresError::from).collect()))?;
            Ok(iter::zip(statements.into_values(), described).collect())
        });
        describing.await
    }
}

impl Allocation {
    fn durable(&self) -> Result<&NEVec<ContainerSpec>, PostgresError> {
        match &self.held {
            Some(Held::Server { containers }) if containers.first().volumes().next().is_some() => Ok(containers),
            _ => Err(PostgresError::refused("fixture", "keeps no data through a stop, because it was not leased as `Durable`")),
        }
    }

    async fn completed<T>(mut self, prepared: impl Future<Output = Result<T, PostgresError>>) -> Result<(Self, T), PostgresError> {
        match prepared.await {
            Ok(value) => Ok((self, value)),
            Err(source) => PostgresError::cleaned(Err(source), self.release().await),
        }
    }

    async fn release(&mut self) -> Result<(), PostgresError> {
        OptionFuture::from(self.held.as_ref().map(|held| released(&self.docker, &self.project, held))).await.transpose()?;
        self.held = None;
        Ok(())
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            let (docker, project) = (self.docker.clone(), self.project.clone());
            self.docker.release_later(&self.runtime, async move {
                released(&docker, &project, &held).await.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the abandoned fixture"));
            });
        }
    }
}

async fn released(docker: &Docker, project: &Project, held: &Held) -> Result<(), PostgresError> {
    match held {
        Held::Server { containers } => {
            join_all(containers.iter().map(|container| docker.remove(&container.name))).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
            join_all(containers.iter().flat_map(ContainerSpec::volumes).map(|volume| docker.remove_volume(volume))).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
            let network = project.network().name;
            let joined = docker.network(&network).await?.map(|_| docker.api().remove_network(&network));
            Ok(OptionFuture::from(joined).await.transpose().map(drop).map_err(DockerError::from)?)
        }
        Held::Database { name, serving } => {
            let endpoints = serving.server(docker, project, &[]).endpoints;
            match endpoints.with_session(endpoints.database, async |connection| dropped(connection, name).await).await {
                Err(_) if docker.container(&serving.id).await.is_ok_and(|found| found.as_ref().is_none_or(has_ended)) => Ok(()),
                settled => settled,
            }
        }
    }
}

// --- [SERVERS]

async fn reached(docker: &Docker, project: &Project, configuration: &Configuration<'_>, lock: &Path) -> Result<Serving, PostgresError> {
    let is_healthy = |held: &ContainerInspectResponse| is_running(held) && held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::HEALTHY);
    let waiting = Lock::acquire_async(lock, Access::Shared).await?;
    if let Some(found) = serving(docker, project, is_healthy).await? {
        return Ok(found);
    }
    drop(waiting);
    let runtime = Handle::current();
    let starting = DropGuard::new(Lock::acquire_async(lock, Access::Exclusive).await?, |lock| docker.release_later(&runtime, async move { drop(lock) }));
    let found = match serving(docker, project, is_healthy).await? {
        Some(found) => found,
        None => start(docker, project, configuration).await?,
    };
    drop(DropGuard::dismiss(starting));
    Ok(found)
}

async fn start(docker: &Docker, project: &Project, configuration: &Configuration<'_>) -> Result<Serving, PostgresError> {
    let password = docker.container(&project.container_name(NAME)).await?.as_ref().and_then(administrator).unwrap_or_else(draw);
    run(docker, project, containers::specs((project, NAME, &password), configuration, None, false)?).await
}

async fn run(docker: &Docker, project: &Project, containers: NEVec<ContainerSpec>) -> Result<Serving, PostgresError> {
    let mut observed = docker.observe_project(project, CONCURRENCY).await?;
    observed.retain_others = true;
    let plan = Plan::new(project, &[], &[containers], &observed)?;
    docker.apply_plan(project, plan, CONCURRENCY).await?;
    Ok(serving(docker, project, is_running).await?.ok_or_else(|| DockerError::Missing { subject: format!("published ports of server {} and its pooler", project.container_name(NAME)) })?)
}

async fn serving(docker: &Docker, project: &Project, is_ready: impl Fn(&ContainerInspectResponse) -> bool) -> Result<Option<Serving>, DockerError> {
    let (server, pooler) = (project.container_name(NAME), containers::pooler(project, NAME));
    let (server, pooler) = tokio::join!(docker.container(&server), docker.container(&pooler));
    let ready = |held: Option<ContainerInspectResponse>| held.filter(|held| project.owns(labels(held)) && is_ready(held));
    let published = |held: &ContainerInspectResponse, inside: NonZero<u16>| NonZero::new(endpoint(held, inside, |_| true)?.port());
    Ok(ready(server?).zip(ready(pooler?)).and_then(|(server, pooler)| {
        let ports = Ports { server: published(&server, PORT)?, pooler: published(&pooler, pgbouncer::PORT)? };
        Some(Serving { ports, password: administrator(&server)?, id: server.id? })
    }))
}

fn administrator(held: &ContainerInspectResponse) -> Option<SecretString> {
    held.config.as_ref()?.env.as_ref()?.iter().find_map(|setting| Some(setting.strip_prefix(PASSWORD)?.strip_prefix('=')?.into()))
}

// --- [DATABASES]

async fn provision(server: &Server<'_>, declared: &FixtureDatabase<'_>, name: &str, [writer, reader]: &[SecretString; 2]) -> Result<(), PostgresError> {
    let FixtureDatabase { extensions, settings, schema, reserved_connections, temp_file_percent, .. } = *declared;
    let (roles, owner) = (RoleNames::derived(name), draw());
    let credentials = iter::zip([&roles.writer, &roles.reader, &roles.owner], [writer, reader, &owner]).map(|(role, password)| (role.clone(), password)).collect();
    let database = DatabaseSpec { name, roles: &roles, extensions, settings, schema: schema.map(Into::into), replicas: 1, reserved_connections, temp_file_percent, .. };
    server.reconcile(&ServerSpec { databases: &[database], logins: &[], recorded: &[] }, &credentials).await.map(drop)
}

async fn publish(connection: &mut PgConnection, server: &Server<'_>, declared: &FixtureDatabase<'_>, template: &str) -> Result<(), PostgresError> {
    const PUBLISHED: &str = "SELECT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $1 AND datistemplate)";
    let is_published = async |session: &mut PgConnection| sqlx::query_scalar::<_, bool>(PUBLISHED).bind(template).fetch_one(session).await;
    if is_published(&mut *connection).await? {
        return Ok(());
    }
    execute(&mut *connection, locked(template)).await?;
    if !is_published(&mut *connection).await? {
        dropped(&mut *connection, template).await?;
        let direct = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..*server };
        if let Err(refused) = Box::pin(provision(&direct, declared, template, &[draw(), draw()])).await {
            return PostgresError::cleaned(Err(refused), dropped(connection, template).await);
        }
        let ungranted = RoleNames::derived(template).runtime().map(|login| format!("DROP OWNED BY {}", identifier(login))).join("; ");
        direct.endpoints.with_session(template, async |session| Ok(execute(session, ungranted).await?)).await?;
        execute(&mut *connection, format!("ALTER DATABASE {} IS_TEMPLATE true ALLOW_CONNECTIONS false", identifier(template))).await?;
    }
    Ok(execute(connection, "SELECT pg_advisory_unlock_all()".to_owned()).await?)
}

async fn copy(server: &Server<'_>, declared: &FixtureDatabase<'_>, database: &str, [writer, reader]: &[SecretString; 2]) -> Result<(), PostgresError> {
    const SETTINGS: &str = "
        SELECT string_agg(format('SELECT set_config(%1$L, %2$L, true); ALTER %3$sDATABASE %4$I SET %1$I FROM CURRENT', split_part(entry, '=', 1),
                                 substring(entry FROM strpos(entry, '=') + 1), 'ROLE ' || quote_ident(replace(rolname, $1, $2)) || ' IN ', $2), '; ')
        FROM pg_catalog.pg_db_role_setting JOIN pg_catalog.pg_database held ON held.oid = setdatabase AND datname = $1
        LEFT JOIN pg_catalog.pg_roles role ON role.oid = setrole CROSS JOIN unnest(setconfig) entry
        HAVING count(*) > 0";
    let (endpoints, template) = (server.endpoints, declared.template());
    let roles = RoleNames { owner: RoleNames::derived(&template).owner, ..RoleNames::derived(database) };
    let owner = declared.schema.map_or(&roles.writer, |_| &roles.owner);
    let logins = [(&roles.writer, writer), (&roles.reader, reader)].map(|(role, password)| login("CREATE", role, password, server.owner)).join("; ");
    let created = endpoints.with_session(endpoints.database, async |connection| {
        publish(&mut *connection, server, declared, &template).await?;
        execute(&mut *connection, format!("{}; {logins}; SET file_copy_method = clone", locked(database))).await?;
        execute(&mut *connection, format!("CREATE DATABASE {} OWNER {} TEMPLATE {} STRATEGY file_copy", identifier(database), identifier(owner), identifier(&template))).await?;
        Ok(execute_formatted(connection, sqlx::query_scalar(SETTINGS).bind(&template).bind(database)).await?)
    });
    created.await?;
    endpoints.with_session(database, async |connection| server.reconcile_privileges(connection, &roles, Reach::Managed).await).await
}

fn locked(database: &str) -> String { format!("SET LOCAL lock_timeout = 0; SELECT pg_advisory_lock(hashtextextended({}, 0))", literal(database)) }

async fn dropped(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let roles = RoleNames::derived(database);
    execute(&mut *connection, locked(database)).await?;
    execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?;
    Ok(execute(connection, roles.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
}
