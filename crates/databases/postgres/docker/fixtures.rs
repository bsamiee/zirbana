use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::path::Path;

use bollard::models::{ContainerInspectResponse, HealthStatusEnum};
use futures::future::{OptionFuture, join_all, try_join};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NonEmptyIterator};
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::runtime::Handle;
use validated::Validated;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::containers::{is_running, labels, name_of};
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock};

use super::containers::{self, PASSWORD};
use super::helpers::draw;
use super::{Configuration, Container, Ports};
use crate::connection::{Endpoints, execute, execute_formatted, identifier, literal, milliseconds};
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::errors::PostgresError;
use crate::pgbouncer;
use crate::roles::privileges::Reach;
use crate::roles::{RoleNames, login};
use crate::schema::{Declaration, digest};
use crate::server::{self, MAX_IDENTIFIER_LENGTH, Server};
use crate::statements::{Description, describe_all};

// --- [VALUES] --------------------------------------------------------------------------

const NAME: &str = "postgres";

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
        let longest = RoleNames::derived(&suffix).iter().map(str::len).max().unwrap_or_default();
        let (name, _) = self.name.split_at(self.name.floor_char_boundary(MAX_IDENTIFIER_LENGTH - longest));
        format!("{name}{suffix}")
    }

    fn owner<'names>(&self, roles: &'names RoleNames) -> &'names str { if self.schema.is_some() { &roles.owner } else { &roles.writer } }
}

#[derive(Debug, Clone, Copy)]
pub enum Isolation<'lock> {
    Exclusive,
    Shared { lock: &'lock Path },
}

#[derive(Debug)]
#[must_use]
pub struct Fixture {
    pub database: String,
    pub ports: Ports,
    pub password: SecretString,
    pub reader_password: SecretString,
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
    Server,
    Database { name: String, ports: Ports, administrator: SecretString },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LEASES]

impl Fixture {
    pub async fn lease(docker: &Docker, project: &Project, configuration: &Configuration<'_>, declared: &FixtureDatabase<'_>, isolation: Isolation<'_>) -> Result<Self, PostgresError> {
        let runtime = Handle::try_current().map_err(io::Error::other)?;
        let scope = match isolation {
            Isolation::Exclusive => format!("{:032x}", UnwrapErr(SysRng).random::<u128>()),
            Isolation::Shared { .. } => {
                let started = serde_json::json!([env!("CARGO_PKG_VERSION"), configuration.image.reference, configuration.parameters(), configuration.planned()]);
                format!("{:.16}", digest([started.to_string()]))
            }
        };
        let project = Project { name: format!("{project}.{scope}"), ..project.clone() };
        let (password, reader_password) = (draw(), draw());
        let allocated = |held| Allocation { docker: docker.clone(), project: project.clone(), runtime, held: Some(held) };
        match isolation {
            Isolation::Exclusive => {
                let prepared = allocated(Held::Server).completed(async {
                    let (ports, administrator) = start(docker, &project, configuration).await?;
                    let server = Server { reserved_schemas: declared.reserved_schemas, ..server(docker, &project, ports, &administrator) };
                    provision(&server, declared, declared.name, [&password, &reader_password]).await?;
                    Ok(ports)
                });
                let (allocation, ports) = prepared.await?;
                Ok(Self { database: declared.name.to_owned(), ports, password, reader_password, allocation })
            }
            Isolation::Shared { lock } => {
                let (ports, administrator) = reached(docker, &project, configuration, lock).await?;
                let server = Server { reserved_schemas: declared.reserved_schemas, ..server(docker, &project, ports, &administrator) };
                let database = declared.copy();
                let copied = copy(&server, declared, &database, [&password, &reader_password]);
                let held = Held::Database { name: database.clone(), ports, administrator: administrator.clone() };
                let (allocation, ()) = allocated(held).completed(copied).await?;
                Ok(Self { database, ports, password, reader_password, allocation })
            }
        }
    }

    pub async fn release(&mut self) -> Result<(), PostgresError> { self.allocation.release().await }

    pub async fn describe(&self, statements: BTreeMap<String, String>, lock_timeout: Duration) -> Result<Vec<(String, Description)>, PostgresError> {
        let Allocation { docker, project, .. } = &self.allocation;
        let endpoints = Endpoints { server: self.ports.server, password: &self.password, container: Some(Container { docker, project, name: NAME }), .. };
        let limits = [("statement_timeout", STATEMENT_TIMEOUT), ("lock_timeout", lock_timeout.min(STATEMENT_TIMEOUT))].map(|(name, limit)| (name, format!("{}ms", milliseconds(limit))));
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
            drop(self.runtime.spawn(async move {
                released(&docker, &project, &held).await.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the abandoned fixture"));
            }));
        }
    }
}

async fn released(docker: &Docker, project: &Project, held: &Held) -> Result<(), PostgresError> {
    match held {
        Held::Server => {
            let containers = [containers::pooler(project, NAME), project.container_name(NAME)];
            join_all(containers.iter().map(|name| docker.remove(name))).await.into_iter().collect::<Validated<Vec<_>, _>>().ok()?;
            let network = project.network().name;
            let joined = docker.network(&network).await?.map(|_| docker.api().remove_network(&network));
            Ok(OptionFuture::from(joined).await.transpose().map(drop).map_err(DockerError::from)?)
        }
        Held::Database { name, ports, administrator } => dropped(&server(docker, project, *ports, administrator), name).await,
    }
}

async fn dropped(server: &Server<'_>, database: &str) -> Result<(), PostgresError> {
    let roles = RoleNames::derived(database);
    match server.drop_database(database, &roles).await {
        Err(failure) if matches!(failure.code(), Some("2BP01" | "55P03")) => server.drop_database(database, &roles).await,
        settled => settled,
    }
}

// --- [SERVERS]

const CONCURRENCY: NonZero<usize> = NonZero::new(4).unwrap();

const fn server<'server>(docker: &'server Docker, project: &'server Project, ports: Ports, password: &'server SecretString) -> Server<'server> {
    let endpoints = Endpoints { server: ports.server, pooler: Some(ports.pooler), password, container: Some(Container { docker, project, name: NAME }), .. };
    Server { endpoints, owner: NAME, concurrency: CONCURRENCY, .. }
}

async fn reached(docker: &Docker, project: &Project, configuration: &Configuration<'_>, lock: &Path) -> Result<(Ports, SecretString), PostgresError> {
    let is_healthy = |held: &ContainerInspectResponse| is_running(held) && held.state.as_ref().and_then(|state| state.health.as_ref()?.status) == Some(HealthStatusEnum::HEALTHY);
    let started = Lock::acquire_async(lock, Access::Shared).await?;
    let ready = serving(docker, project, is_healthy).await?;
    drop(started);
    match ready {
        Some(ready) => Ok(ready),
        None => {
            let _starting = Lock::acquire_async(lock, Access::Exclusive).await?;
            match serving(docker, project, is_healthy).await? {
                Some(ready) => Ok(ready),
                None => start(docker, project, configuration).await,
            }
        }
    }
}

async fn start(docker: &Docker, project: &Project, configuration: &Configuration<'_>) -> Result<(Ports, SecretString), PostgresError> {
    let mut observed = docker.observe_project(project, CONCURRENCY).await?;
    observed.retain_others = true;
    let name = project.container_name(NAME);
    let password = observed.containers.iter().find(|held| name_of(held) == Some(&name)).and_then(administrator).unwrap_or_else(draw);
    let plan = Plan::new(project, &[], &[containers::specs((project, NAME, &password), configuration, None)], &observed)?;
    docker.apply_plan(project, plan, CONCURRENCY).await?;
    Ok(serving(docker, project, is_running).await?.ok_or_else(|| DockerError::Missing { subject: format!("published ports of server {name} and its pooler") })?)
}

async fn serving(docker: &Docker, project: &Project, is_ready: impl Fn(&ContainerInspectResponse) -> bool) -> Result<Option<(Ports, SecretString)>, DockerError> {
    let (server, pooler) = (project.container_name(NAME), containers::pooler(project, NAME));
    let (server, pooler) = try_join(docker.container(&server), docker.container(&pooler)).await?;
    let ready = |held: Option<ContainerInspectResponse>| held.filter(|held| project.owns(labels(held)) && is_ready(held));
    Ok(ready(server).zip(ready(pooler)).and_then(|(server, pooler)| Some((Ports { server: published(&server, server::PORT)?, pooler: published(&pooler, pgbouncer::PORT)? }, administrator(&server)?))))
}

fn published(held: &ContainerInspectResponse, inside: NonZero<u16>) -> Option<NonZero<u16>> {
    let inside = format!("{inside}/tcp");
    bindings(held.network_settings.as_ref()?.ports.as_ref()).find_map(|(target, _, port)| port.filter(|_| target == inside))
}

fn administrator(held: &ContainerInspectResponse) -> Option<SecretString> {
    let environment = held.config.as_ref()?.env.as_ref()?;
    environment.iter().filter_map(|setting| setting.split_once('=')).find_map(|(variable, value)| (variable == PASSWORD).then(|| value.into()))
}

// --- [DATABASES]

async fn provision(server: &Server<'_>, declared: &FixtureDatabase<'_>, name: &str, [writer, reader]: [&SecretString; 2]) -> Result<(), PostgresError> {
    let FixtureDatabase { extensions, settings, schema, reserved_connections, temp_file_percent, .. } = *declared;
    let (roles, owner) = (RoleNames::derived(name), draw());
    let credentials = iter::zip([&roles.writer, &roles.reader, &roles.owner], [writer, reader, &owner]).map(|(role, password)| (role.clone(), password)).collect();
    let database = DatabaseSpec { name, roles: &roles, extensions, settings, schema, replicas: 1, reserved_connections, temp_file_percent, .. };
    let spec = ServerSpec { databases: &[database], logins: &[], recorded: const { &BTreeMap::new() } };
    server.reconcile(&spec, &credentials).await.map(drop)
}

async fn is_template(connection: &mut PgConnection, template: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $1 AND datistemplate)").bind(template).fetch_one(connection).await
}

async fn publish(connection: &mut PgConnection, server: &Server<'_>, declared: &FixtureDatabase<'_>, template: &str) -> Result<(), PostgresError> {
    if is_template(connection, template).await? {
        return Ok(());
    }
    let key = format!("hashtextextended({}, 0)", literal(template));
    execute(connection, format!("SET LOCAL lock_timeout = 0; SELECT pg_advisory_lock({key})")).await?;
    if !is_template(connection, template).await? {
        let server = Server { endpoints: Endpoints { pooler: None, ..server.endpoints }, ..*server };
        let (roles, name) = (RoleNames::derived(template), identifier(template));
        dropped(&server, template).await?;
        Box::pin(provision(&server, declared, template, [&draw(), &draw()])).await?;
        let others = roles.runtime().into_iter().filter(|role| *role != declared.owner(&roles)).map(identifier).join(", ");
        server.endpoints.with_session(template, async |session| Ok(execute(session, format!("DROP OWNED BY {others}")).await?)).await?;
        let administrator = identifier(server.endpoints.administrator);
        execute(connection, format!("ALTER DATABASE {name} OWNER TO {administrator}; ALTER DATABASE {name} IS_TEMPLATE true ALLOW_CONNECTIONS false")).await?;
    }
    Ok(execute(connection, format!("SELECT pg_advisory_unlock({key})")).await?)
}

async fn copy(server: &Server<'_>, declared: &FixtureDatabase<'_>, database: &str, [writer, reader]: [&SecretString; 2]) -> Result<(), PostgresError> {
    const SETTINGS: &str = "
        WITH renamed(role, target) AS (
            SELECT 0::oid, '' UNION ALL
            SELECT oid, format('ROLE %I IN ', given) FROM unnest($3::text[], $4::text[]) pair(held, given) JOIN pg_catalog.pg_roles ON rolname = held
        )
        SELECT string_agg(format('SELECT set_config(%1$L, %2$L, true); ALTER %3$sDATABASE %4$I SET %1$I FROM CURRENT',
                                 split_part(entry, '=', 1), substring(entry FROM strpos(entry, '=') + 1), target, $2::text), '; ')
        FROM pg_catalog.pg_db_role_setting JOIN pg_catalog.pg_database ON oid = setdatabase AND datname = $1 JOIN renamed ON role = setrole CROSS JOIN unnest(setconfig) entry
        HAVING count(*) > 0";
    let (template, unused) = (declared.template(), draw());
    let (held, given) = (RoleNames::derived(&template), RoleNames::derived(database));
    let [previous, owner] = [&held, &given].map(|roles| identifier(declared.owner(roles)));
    let passwords = [(&given.writer, writer), (&given.reader, reader)].into_iter().chain(declared.schema.map(|_| (&given.owner, &unused)));
    let logins = passwords.map(|(role, password)| login("CREATE", role, password, server.owner)).join("; ");
    let created = server.endpoints.with_session(server.endpoints.database, async |connection| {
        publish(connection, server, declared, &template).await?;
        execute(connection, format!("{logins}; SET file_copy_method = clone")).await?;
        execute(connection, format!("CREATE DATABASE {} OWNER {owner} TEMPLATE {} STRATEGY file_copy", identifier(database), identifier(&template))).await?;
        let settings = sqlx::query_scalar(SETTINGS).bind(&template).bind(database).bind(held.iter().collect::<Vec<_>>()).bind(given.iter().collect::<Vec<_>>());
        Ok(execute_formatted(connection, settings).await?)
    });
    created.await?;
    let granted = server.endpoints.with_session(database, async |connection| {
        execute(&mut *connection, format!("REASSIGN OWNED BY {previous} TO {owner}; DROP OWNED BY {previous}")).await?;
        server.reconcile_privileges(connection, &given, Reach::Managed).await
    });
    granted.await
}
