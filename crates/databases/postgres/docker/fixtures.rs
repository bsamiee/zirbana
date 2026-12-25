use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::error::Report;
use std::io;
use std::path::Path;

use futures::future::OptionFuture;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::SecretString;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::runtime::Handle;
use zirbana_docker::containers::name_of;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{Docker, DockerError, Project};
use zirbana_filesystem::locks::{Access, Lock};

use super::containers::{self, PASSWORD};
use super::helpers::draw;
use super::{Configuration, Container, Ports};
use crate::connection::{Endpoints, execute, identifier, milliseconds};
use crate::database_settings;
use crate::databases::{DatabaseSpec, ServerSpec};
use crate::errors::PostgresError;
use crate::pgbouncer;
use crate::roles::privileges::Reach;
use crate::roles::{RoleNames, login};
use crate::schema::{Declaration, digest};
use crate::server::{self, Server};
use crate::statements::{Description, describe};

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
        let Self { name, extensions, settings, schema, reserved_schemas, reserved_connections, temp_file_percent } = self;
        let stated = serde_json::json!([extensions, settings, reserved_schemas, reserved_connections, temp_file_percent, schema.map(Declaration::approval_digest)]);
        format!("{name}_{:.16}", digest([stated.to_string()]))
    }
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
    held: Option<Allocation>,
    docker: Docker,
    runtime: Handle,
}

#[derive(Debug, Clone)]
struct Allocation {
    project: Project,
    clone: Option<(String, Ports, SecretString)>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LEASES]

impl Fixture {
    pub async fn lease(docker: &Docker, project: &Project, configuration: &Configuration<'_>, declared: &FixtureDatabase<'_>, isolation: Isolation<'_>) -> Result<Self, PostgresError> {
        let runtime = Handle::try_current().map_err(io::Error::other)?;
        let (scope, lock) = match isolation {
            Isolation::Exclusive => (format!("{:032x}", UnwrapErr(SysRng).random::<u128>()), None),
            Isolation::Shared { lock } => (format!("{:.16}", digest([configuration.image.reference.clone(), serde_json::json!(configuration.settings).to_string()])), Some(lock)),
        };
        let project = Project { name: format!("{project}.{scope}"), ..project.clone() };
        let guard = OptionFuture::from(lock.map(|path| Lock::acquire_async(path, Access::Exclusive))).await.transpose()?;
        let mut fixture = Self {
            database: declared.name.to_owned(),
            ports: Ports { server: server::PORT, pooler: pgbouncer::PORT },
            password: draw(),
            reader_password: draw(),
            held: lock.is_none().then(|| Allocation { project: project.clone(), clone: None }),
            docker: docker.clone(),
            runtime,
        };
        let prepared = async {
            let (ports, administrator) = start(docker, &project, configuration).await?;
            fixture.ports = ports;
            let server = Server { reserved_schemas: declared.reserved_schemas, ..server(docker, &project, ports, &administrator) };
            if guard.is_none() {
                return provision(&server, declared, declared.name, [&fixture.password, &fixture.reader_password]).await;
            }
            let template = declared.template();
            let is_template = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND datistemplate)").bind(&template);
            if !maintained(&server, async |connection| is_template.fetch_one(connection).await).await? {
                maintained(&server, async |connection| execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(&template))).await).await?;
                provision(&server, declared, &template, [&draw(), &draw()]).await?;
                maintained(&server, async |connection| execute(connection, format!("ALTER DATABASE {} IS_TEMPLATE true ALLOW_CONNECTIONS false", identifier(&template))).await).await?;
            }
            drop(guard);
            fixture.database = format!("{template}_{:08x}", UnwrapErr(SysRng).random::<u32>());
            fixture.held = Some(Allocation { project: project.clone(), clone: Some((fixture.database.clone(), ports, administrator.clone())) });
            copy(&server, declared, &template, &fixture).await?;
            Ok(())
        };
        match prepared.await {
            Ok(()) => Ok(fixture),
            Err(source) => PostgresError::cleaned(Err(source), fixture.release().await),
        }
    }

    pub async fn release(&mut self) -> Result<(), PostgresError> {
        OptionFuture::from(self.held.as_ref().map(|held| release(&self.docker, held))).await.transpose()?;
        self.held = None;
        Ok(())
    }

    pub async fn describe(&self, statements: BTreeMap<String, String>, lock_timeout: Duration) -> Result<Vec<(String, Description)>, PostgresError> {
        let container = self.held.as_ref().map(|held| Container { docker: &self.docker, project: &held.project, name: NAME });
        let endpoints = Endpoints { server: self.ports.server, password: &self.password, container, .. };
        let limits = [("statement_timeout", STATEMENT_TIMEOUT), ("lock_timeout", lock_timeout.min(STATEMENT_TIMEOUT))].map(|(name, limit)| (name, format!("{}ms", milliseconds(limit))));
        let options = endpoints.login(&self.database, &self.password, &self.database)?.statement_cache_capacity(0).options(limits);
        let describing = endpoints.opened((self.ports.server, options), (&self.database, &self.database), async |connection| {
            let mut descriptions = Vec::with_capacity(statements.len());
            for (name, sql) in statements {
                let described = describe(connection, &name, AssertSqlSafe(sql.as_str())).await?;
                descriptions.push((sql, described));
            }
            Ok(descriptions)
        });
        describing.await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(held) = self.held.take() {
            let docker = self.docker.clone();
            drop(self.runtime.spawn(async move {
                release(&docker, &held).await.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "could not release the abandoned fixture"));
            }));
        }
    }
}

// --- [SERVERS]

const CONCURRENCY: NonZero<usize> = NonZero::new(4).unwrap();

const fn server<'server>(docker: &'server Docker, project: &'server Project, ports: Ports, password: &'server SecretString) -> Server<'server> {
    let endpoints = Endpoints { server: ports.server, pooler: Some(ports.pooler), password, container: Some(Container { docker, project, name: NAME }), .. };
    Server { endpoints, owner: NAME, concurrency: CONCURRENCY, .. }
}

async fn start(docker: &Docker, project: &Project, configuration: &Configuration<'_>) -> Result<(Ports, SecretString), PostgresError> {
    let mut observed = docker.observe_project(project, CONCURRENCY).await?;
    observed.retain_others = true;
    let names = [project.container_name(NAME), containers::pooler(project, NAME)];
    let held = observed.containers.iter().find(|held| name_of(held) == Some(&names[0]));
    let environment = held.and_then(|held| held.config.as_ref()?.env.as_ref()).into_iter().flatten().filter_map(|setting| setting.split_once('='));
    let password = { environment }.find_map(|(variable, value)| (variable == PASSWORD).then(|| SecretString::from(value))).unwrap_or_else(draw);
    let plan = Plan::new(project, &[], &[containers::specs((project, NAME, &password), configuration, None)], &observed)?;
    docker.apply_plan(project, plan, CONCURRENCY).await?;
    let published = async |name: &str, inside: NonZero<u16>| {
        let started = docker.container(name).await?;
        let ports = started.as_ref().and_then(|started| started.network_settings.as_ref()?.ports.as_ref());
        let port = bindings(ports).find_map(|(target, _, port)| port.filter(|_| target == format!("{inside}/tcp")));
        port.ok_or_else(|| DockerError::Missing { subject: format!("published port {inside} of container {name}") })
    };
    let [server, pooler] = &names;
    Ok((Ports { server: published(server, server::PORT).await?, pooler: published(pooler, pgbouncer::PORT).await? }, password))
}

async fn provision(server: &Server<'_>, declared: &FixtureDatabase<'_>, name: &str, [writer, reader]: [&SecretString; 2]) -> Result<(), PostgresError> {
    let FixtureDatabase { extensions, settings, schema, reserved_connections, temp_file_percent, .. } = *declared;
    let (roles, owner) = (RoleNames::derived(name), draw());
    let credentials = iter::zip([&roles.writer, &roles.reader, &roles.owner], [writer, reader, &owner]).map(|(role, password)| (role.clone(), password)).collect();
    let database = DatabaseSpec { name, roles: &roles, extensions, settings, schema: schema.map(Into::into), replicas: 1, reserved_connections, temp_file_percent, .. };
    let spec = ServerSpec { databases: &[database], logins: &[], recorded: const { &BTreeMap::new() } };
    server.reconcile(&spec, &credentials).await.map(drop)
}

async fn maintained<T>(server: &Server<'_>, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, sqlx::Error>) -> Result<T, PostgresError> {
    server.endpoints.with_session(server.endpoints.database, async |connection| Ok(run(connection).await?)).await
}

async fn copy(server: &Server<'_>, declared: &FixtureDatabase<'_>, template: &str, Fixture { database, password, reader_password, .. }: &Fixture) -> Result<(), PostgresError> {
    let (roles, templated, unused) = (RoleNames::derived(database), RoleNames::derived(template), draw());
    let logins = [(&roles.writer, password), (&roles.reader, reader_password), (&roles.owner, &unused)].map(|(role, password)| login("CREATE", role, password, server.owner));
    let owner = if declared.schema.is_some() { &roles.owner } else { &roles.writer };
    let create = format!("CREATE DATABASE {} OWNER {} TEMPLATE {}", identifier(database), identifier(owner), identifier(template));
    let created = maintained(server, async |connection| {
        execute(connection, logins.join("; ")).await?;
        execute(connection, create).await
    });
    created.await?;
    let initialize = async |connection: &mut PgConnection| {
        let mut transaction = connection.begin().await?;
        server.reconcile_privileges(&mut transaction, &roles, Reach::Managed(&templated.iter().collect::<Vec<_>>())).await?;
        database_settings::apply(&mut transaction, database, declared.settings).await?;
        Ok(transaction.commit().await?)
    };
    server.endpoints.with_session(database, initialize).await
}

async fn release(docker: &Docker, Allocation { project, clone }: &Allocation) -> Result<(), PostgresError> {
    match clone {
        Some((database, ports, administrator)) => server(docker, project, *ports, administrator).drop_database(database, &RoleNames::derived(database)).await,
        None => {
            docker.stop_and_remove(&containers::pooler(project, NAME)).await?;
            docker.stop_and_remove(&project.container_name(NAME)).await?;
            let network = project.network().name;
            let held = docker.network(&network).await?.map(|_| docker.api().remove_network(&network));
            Ok(OptionFuture::from(held).await.transpose().map(drop).map_err(DockerError::from)?)
        }
    }
}
