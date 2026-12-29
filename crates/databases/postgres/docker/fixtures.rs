use core::{iter, mem::DropGuard, num::NonZero, time::Duration};
use std::{collections::BTreeMap, error::Report, path::Path};

use bollard::models::{ContainerInspectResponse, HealthStatusEnum};
use futures::future::{OptionFuture, join_all};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use rand::{RngExt, rand_core::UnwrapErr, rngs::SysRng};
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::runtime::Handle;
use validated::Validated;
use zirbana_docker::containers::ports::endpoint;
use zirbana_docker::containers::{has_ended, is_running, labels};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, projects::plan::Plan};
use zirbana_filesystem::locks::{Access, Lock};

use super::{Configuration, Container, Ports, containers::PASSWORD, programs::random_password};
use crate::connection::{Endpoints, Server, execute, execute_formatted, identifier, literal, milliseconds};
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::errors::PostgresError;
use crate::installation::{LOCK_TIMEOUT, MAX_IDENTIFIER_LENGTH, POOLER_PORT, PORT, RoleNames};
use crate::schema::{Declaration, digest};
use crate::statements::{Description, describe_all};
use crate::{roles::login, roles::privileges::PrivilegeScope};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "postgres";

const CONCURRENCY: NonZero<usize> = NonZero::new(4).unwrap();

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

    fn replica_name(&self) -> String {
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
    const fn server<'server>(&'server self, container: Container<'server>, reserved_schemas: &'server [&'server str]) -> Server<'server> {
        let endpoints = Endpoints { server: self.ports.server, pooler: Some(self.ports.pooler), password: &self.password, container: Some(container), .. };
        Server { endpoints, owner: NAME, reserved_schemas, concurrency: CONCURRENCY, .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LEASES]

impl Fixture {
    pub async fn lease(docker: &Docker, project: &Project, configuration: &Configuration, declared: &FixtureDatabase<'_>, isolation: Isolation<'_>) -> Result<Self, PostgresError> {
        let scope = match isolation {
            Isolation::Exclusive | Isolation::Durable => format!("{:032x}", UnwrapErr(SysRng).random::<u128>()),
            Isolation::Shared { .. } => {
                let started = serde_json::json!([env!("CARGO_PKG_VERSION"), configuration.image.reference, configuration.parameters()?, configuration.rounded_memory_bytes()]);
                format!("{:.16}", digest([started.to_string()]))
            }
        };
        let project = Project { name: format!("{project}.{scope}"), ..project.clone() };
        let mut allocation = Allocation { docker: docker.clone(), project, runtime: Handle::current(), held: None };
        let passwords = [random_password(), random_password()];
        let (database, ports) = match Box::pin(allocation.fill(configuration, declared, isolation, &passwords)).await {
            Ok(filled) => filled,
            Err(source) => return PostgresError::cleaned(Err(source), allocation.release().await),
        };
        let [password, reader_password] = passwords;
        let lock_timeout = declared.schema.map_or(LOCK_TIMEOUT, |schema| schema.lock_timeout);
        Ok(Self { database, ports, password, reader_password, lock_timeout, allocation })
    }

    pub async fn stop(&self) -> Result<(), PostgresError> {
        self.allocation.durable()?;
        self.allocation.container().stop().await
    }

    pub async fn crash(&self) -> Result<(), PostgresError> {
        let server = &self.allocation.durable()?.first().name;
        Ok(self.allocation.docker.api().kill_container(server, None).await.map_err(DockerError::from)?)
    }

    pub async fn start(&mut self) -> Result<(), PostgresError> {
        self.ports = self.allocation.container().serve(self.allocation.durable()?.clone()).await?.ports;
        Ok(())
    }

    pub async fn release(&mut self) -> Result<(), PostgresError> { self.allocation.release().await }

    pub async fn describe(&self, statements: BTreeMap<String, String>) -> Result<Vec<(String, Description)>, PostgresError> {
        let endpoints = Endpoints { server: self.ports.server, password: &self.password, container: Some(self.allocation.container()), .. };
        let bound = Duration::from_secs(15);
        let limits = [("statement_timeout", bound), ("lock_timeout", self.lock_timeout.min(bound))].map(|(name, limit)| (name, format!("{}ms", milliseconds(limit))));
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
    const fn container(&self) -> Container<'_> { Container { docker: &self.docker, project: &self.project, name: NAME } }

    fn durable(&self) -> Result<&NEVec<ContainerSpec>, PostgresError> {
        match &self.held {
            Some(Held::Server { containers }) if containers.first().volumes().next().is_some() => Ok(containers),
            _ => Err(PostgresError::refused("fixture", "keeps no data through a stop, because it was not leased as `Durable`")),
        }
    }

    async fn fill(&mut self, configuration: &Configuration, declared: &FixtureDatabase<'_>, isolation: Isolation<'_>, passwords: &[SecretString; 2]) -> Result<(String, Ports), PostgresError> {
        match isolation {
            Isolation::Exclusive | Isolation::Durable => {
                let password = random_password();
                let containers = self.container().specs(((crate::installation::ADMINISTRATOR, &password), None), configuration, None, matches!(isolation, Isolation::Durable))?;
                self.held = Some(Held::Server { containers: containers.clone() });
                let serving = self.container().serve(containers).await?;
                provision(&serving.server(self.container(), declared.reserved_schemas), declared, declared.name, passwords).await?;
                Ok((declared.name.to_owned(), serving.ports))
            }
            Isolation::Shared { lock } => {
                let (serving, database) = (self.container().reach(configuration, lock).await?, declared.replica_name());
                self.held = Some(Held::Database { name: database.clone(), serving: serving.clone() });
                clone_database(&serving.server(self.container(), declared.reserved_schemas), declared, &database, passwords).await?;
                Ok((database, serving.ports))
            }
        }
    }

    async fn release(&mut self) -> Result<(), PostgresError> {
        OptionFuture::from(self.held.as_ref().map(|held| held.release(self.container()))).await.transpose()?;
        self.held = None;
        Ok(())
    }
}

impl Drop for Allocation {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            let (docker, project) = (self.docker.clone(), self.project.clone());
            self.docker.release_later(&self.runtime, async move {
                let released = held.release(Container { docker: &docker, project: &project, name: NAME }).await;
                released.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the abandoned fixture"));
            });
        }
    }
}

impl Held {
    async fn release(&self, container: Container<'_>) -> Result<(), PostgresError> {
        let Container { docker, project, .. } = container;
        match self {
            Self::Server { containers } => {
                join_all(containers.iter().map(|spec| docker.remove(&spec.name))).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
                join_all(containers.iter().flat_map(ContainerSpec::volumes).map(|volume| docker.remove_volume(volume))).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
                let network = project.network().name;
                let joined = docker.network(&network).await?.map(|_| docker.api().remove_network(&network));
                Ok(OptionFuture::from(joined).await.transpose().map(drop).map_err(DockerError::from)?)
            }
            Self::Database { name, serving } => {
                let endpoints = serving.server(container, &[]).endpoints;
                match endpoints.with_session(endpoints.database, async |connection| drop_database_and_roles(connection, name).await).await {
                    Err(_) if docker.container(&serving.id).await.is_ok_and(|found| found.as_ref().is_none_or(has_ended)) => Ok(()),
                    settled => settled,
                }
            }
        }
    }
}

// --- [SERVERS]

impl Container<'_> {
    async fn reach(self, configuration: &Configuration, lock: &Path) -> Result<Serving, PostgresError> {
        let is_healthy = |held: &ContainerInspectResponse| is_running(held) && held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::HEALTHY);
        let waiting = Lock::acquire_async(lock, Access::Shared).await?;
        if let Some(found) = self.serving(is_healthy).await? {
            return Ok(found);
        }
        drop(waiting);
        let runtime = Handle::current();
        let starting = DropGuard::new(Lock::acquire_async(lock, Access::Exclusive).await?, |lock| self.docker.release_later(&runtime, async move { drop(lock) }));
        let found = match self.serving(is_healthy).await? {
            Some(found) => found,
            None => {
                let password = self.docker.container(&self.primary_name()).await?.as_ref().and_then(administrator).unwrap_or_else(random_password);
                self.serve(self.specs(((crate::installation::ADMINISTRATOR, &password), None), configuration, None, false)?).await?
            }
        };
        drop(DropGuard::dismiss(starting));
        Ok(found)
    }

    async fn serve(self, containers: NEVec<ContainerSpec>) -> Result<Serving, PostgresError> {
        let mut observed = self.docker.observe_project(self.project, CONCURRENCY).await?;
        observed.retain_others = true;
        let plan = Plan::new(self.project, &[], &[containers], &observed)?;
        self.docker.apply_plan(self.project, plan, CONCURRENCY).await?;
        Ok(self.serving(is_running).await?.ok_or_else(|| DockerError::Missing { subject: format!("published ports of server {} and its pooler", self.primary_name()) })?)
    }

    async fn serving(self, is_ready: impl Fn(&ContainerInspectResponse) -> bool) -> Result<Option<Serving>, DockerError> {
        let (server, pooler) = (self.primary_name(), self.pooler_name());
        let (server, pooler) = tokio::join!(self.docker.container(&server), self.docker.container(&pooler));
        let ready = |held: Option<ContainerInspectResponse>| held.filter(|held| self.project.owns(labels(held)) && is_ready(held));
        let published = |held: &ContainerInspectResponse, inside: NonZero<u16>| NonZero::new(endpoint(held, inside, |_| true)?.port());
        Ok(ready(server?).zip(ready(pooler?)).and_then(|(server, pooler)| {
            let ports = Ports { server: published(&server, PORT)?, pooler: published(&pooler, POOLER_PORT)? };
            Some(Serving { ports, password: administrator(&server)?, id: server.id? })
        }))
    }
}

fn administrator(held: &ContainerInspectResponse) -> Option<SecretString> {
    held.config.as_ref()?.env.as_ref()?.iter().find_map(|setting| {
        let (variable, value) = setting.split_once('=')?;
        (variable == PASSWORD).then(|| value.into())
    })
}

// --- [DATABASES]

async fn provision(server: &Server<'_>, declared: &FixtureDatabase<'_>, name: &str, [writer, reader]: &[SecretString; 2]) -> Result<(), PostgresError> {
    let FixtureDatabase { extensions, settings, schema, reserved_connections, temp_file_percent, .. } = *declared;
    let (roles, owner) = (RoleNames::derived(name), random_password());
    let credentials = iter::zip([&roles.writer, &roles.reader, &roles.owner], [writer, reader, &owner]).map(|(role, password)| (role.clone(), password)).collect();
    let database = DatabaseSpec { name, roles: &roles, extensions, settings, schema: schema.map(Into::into), replicas: 1, reserved_connections, temp_file_percent, .. };
    server.reconcile(&ServerSpec { databases: &[database], logins: &[], recorded: &[], .. }, &credentials).await.map(drop)
}

async fn ensure_template(connection: &mut PgConnection, server: &Server<'_>, declared: &FixtureDatabase<'_>, template: &str) -> Result<(), PostgresError> {
    const PUBLISHED: &str = "SELECT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $1 AND datistemplate)";
    let is_published = async |session: &mut PgConnection| sqlx::query_scalar::<_, bool>(PUBLISHED).bind(template).fetch_one(session).await;
    if is_published(&mut *connection).await? {
        return Ok(());
    }
    execute(&mut *connection, lock_statement(template)).await?;
    if !is_published(&mut *connection).await? {
        drop_database_and_roles(&mut *connection, template).await?;
        let direct = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..*server };
        if let Err(refused) = Box::pin(provision(&direct, declared, template, &[random_password(), random_password()])).await {
            return PostgresError::cleaned(Err(refused), drop_database_and_roles(connection, template).await);
        }
        let ungranted = RoleNames::derived(template).runtime().map(|login| format!("DROP OWNED BY {}", identifier(login))).join("; ");
        direct.endpoints.with_session(template, async |session| Ok(execute(session, ungranted).await?)).await?;
        execute(&mut *connection, format!("ALTER DATABASE {} IS_TEMPLATE true ALLOW_CONNECTIONS false", identifier(template))).await?;
    }
    Ok(execute(connection, "SELECT pg_advisory_unlock_all()".to_owned()).await?)
}

async fn clone_database(server: &Server<'_>, declared: &FixtureDatabase<'_>, database: &str, [writer, reader]: &[SecretString; 2]) -> Result<(), PostgresError> {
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
        ensure_template(&mut *connection, server, declared, &template).await?;
        execute(&mut *connection, format!("{}; {logins}; SET file_copy_method = clone", lock_statement(database))).await?;
        execute(&mut *connection, format!("CREATE DATABASE {} OWNER {} TEMPLATE {} STRATEGY file_copy", identifier(database), identifier(owner), identifier(&template))).await?;
        Ok(execute_formatted(connection, sqlx::query_scalar(SETTINGS).bind(&template).bind(database)).await?)
    });
    created.await?;
    endpoints.with_session(database, async |connection| server.reconcile_privileges(connection, &roles, PrivilegeScope::Managed).await).await
}

fn lock_statement(database: &str) -> String { format!("SET LOCAL lock_timeout = 0; SELECT pg_advisory_lock(hashtextextended({}, 0))", literal(database)) }

async fn drop_database_and_roles(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    let roles = RoleNames::derived(database);
    execute(&mut *connection, lock_statement(database)).await?;
    execute(&mut *connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?;
    Ok(execute(connection, roles.iter().map(|role| format!("DROP ROLE IF EXISTS {}", identifier(role))).join("; ")).await?)
}
