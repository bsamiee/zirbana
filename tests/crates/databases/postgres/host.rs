use core::{error::Error, mem, num::NonZero, ops::Deref, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{path::PathBuf, sync::Arc};

use futures::future::OptionFuture;
use sqlx::Connection;
use zirbana_docker::{Docker, Host, ProjectClient};
use zirbana_docker_tests::Proxy;
use zirbana_faults::{Failpoint, wire};
use zirbana_postgres::databases::{Acquisition, Applied};
use zirbana_postgres::docker::{Container, Instance};
use zirbana_postgres::hazards::{Hazard, Renames};
use zirbana_postgres::installation::{QualifiedName, RoleNames};
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::execution::{Approved, Limits, Progress, Review};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Hosting, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, sqlstate};

use crate::fixtures::database_spec;

// --- [MODULES] -------------------------------------------------------------------------

mod archiving;
mod changes;
mod copies;
mod declared;
mod execution;
mod extensions;
mod installation;
mod logins;
mod maintenance;
mod pgbouncer;
mod point_in_time;
mod recovery;
mod replication;
mod roles;
mod sanitizing;
mod settings;
mod standbys;
mod statements;
mod versions;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [APPS]

#[derive(Clone, Copy)]
enum Administrator {
    Superuser,
    Supplied,
}

struct App {
    database: Database,
    owner: &'static str,
    administrator: Option<String>,
    roles: RoleNames,
    extensions: BTreeMap<String, Option<String>>,
    settings: BTreeMap<String, String>,
}

impl Deref for App {
    type Target = Database;

    fn deref(&self) -> &Database { &self.database }
}

impl App {
    fn new(owner: &'static str) -> Result<Self, Box<dyn Error>> { Ok(Self::on(&SharedServer::of_this_run()?, owner)) }

    fn on(server: &SharedServer, owner: &'static str) -> Self {
        let database = server.reserve("app");
        let roles = RoleNames::derived(&database.name);
        Self { database, owner, administrator: None, roles, extensions: BTreeMap::new(), settings: BTreeMap::new() }
    }

    fn beside(&self, owner: &'static str) -> Self { Self::on(&self.database.server, owner) }

    async fn open() -> Result<Self, Box<dyn Error>> {
        let app = Self::new("tests")?;
        app.reconcile(app.spec()).await?;
        Ok(app)
    }

    async fn declaring(folder: &Folder) -> Result<Self, Box<dyn Error>> {
        let app = Self::new("tests")?;
        app.reconcile(app.with(folder)).await?;
        Ok(app)
    }

    async fn administered_by(self, administrator: Administrator) -> Result<Self, sqlx::Error> {
        match administrator {
            Administrator::Superuser => Ok(self),
            Administrator::Supplied => {
                let user = format!("administrator_of_{}", self.name);
                self.database.server.administer(format!("CREATE ROLE {user} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'")).await?;
                Ok(Self { administrator: Some(user), ..self })
            }
        }
    }

    // --- [REQUESTS]

    fn spec(&self) -> DatabaseSpec<'_> { DatabaseSpec { extensions: &self.extensions, settings: &self.settings, ..database_spec(&self.roles) } }

    fn with<'spec>(&'spec self, folder: &'spec Folder) -> DatabaseSpec<'spec> {
        DatabaseSpec { schema: Some(Desired::Declared { declaration: folder.declaration(), evaluation: self.database.server.evaluation() }), ..self.spec() }
    }

    fn adopting(&self) -> DatabaseSpec<'_> { DatabaseSpec { acquisition: Acquisition::Adopt, ..self.spec() } }

    fn reading<'spec>(&'spec self, host: &'spec Self) -> DatabaseSpec<'spec> { DatabaseSpec { name: &host.name, acquisition: Acquisition::Read, ..self.spec() } }

    fn server_spec<'spec>(&'spec self, database: DatabaseSpec<'spec>) -> ServerSpec<'spec> {
        ServerSpec { databases: vec![database], credentials: self.roles.iter().map(|role| (role, self.database.server.password)).collect(), .. }
    }

    fn recorded(&self) -> [(String, RoleNames); 1] { [(self.name.clone(), self.roles.clone())] }

    // --- [OPERATIONS]

    fn server(&self) -> Server<'_> {
        let server = *self.database.server.server(self.owner);
        let supplied = |user| Server { administrator: zirbana_postgres::Connection { user, ..server.administrator }, hosting: Hosting::Managed, container: None, ..server };
        self.administrator.as_deref().map_or(server, supplied)
    }

    async fn reconcile(&self, database: DatabaseSpec<'_>) -> Result<(), PostgresError> { self.server().reconcile(&self.server_spec(database)).await }

    async fn left(&self, database: DatabaseSpec<'_>) -> Result<Option<String>, PostgresError> { left(&self.server(), &self.server_spec(database)).await }

    async fn proposed(&self, database: DatabaseSpec<'_>) -> Result<Option<Approved>, PostgresError> {
        Ok(planned(&self.server(), &self.server_spec(database)).await?.databases.into_values().find_map(|database| database.schema))
    }

    async fn apply(&self, plan: &ServerPlan<'_>, report: impl Fn(Progress<'_>) + Sync) -> Result<(), PostgresError> {
        let Applied::<PostgresError> { poolers, failures } = self.server().apply_with(plan, async |_| Ok(()), |_, progress| report(progress), async |_, applied| applied).await;
        failures.into_values().next().map_or(Ok(()), Err)?;
        self.server().follow(poolers).await
    }

    async fn drop_databases(&self) -> Result<Vec<String>, PostgresError> {
        self.server().drop_databases(&ServerSpec { recorded: &self.recorded(), .. }).await?;
        Ok(self.remaining().await?)
    }

    async fn remaining(&self) -> Result<Vec<String>, sqlx::Error> {
        const REMAINING: &str =
            "SELECT name FROM (SELECT datname::text FROM pg_database UNION ALL SELECT rolname::text FROM pg_roles) objects(name) WHERE starts_with(name, $1) ORDER BY name COLLATE \"C\"";
        sqlx::query_scalar(REMAINING).bind(&self.name).fetch_all(&self.database.server.connect("postgres")).await
    }

    // --- [SESSIONS]

    async fn admits(&self, role: &str) -> Result<bool, sqlx::Error> {
        match self.login(role).await {
            Ok(session) => session.close().await.map(|()| true),
            refused => match sqlstate(refused)?.as_deref() {
                Some("28000" | "28P01" | "42501") => Ok(false),
                other => Err(sqlx::Error::Protocol(format!("{other:?} in place of an answer about the rights of {role}"))),
            },
        }
    }
}

// --- [SCHEMAS]

#[derive(Clone)]
struct Folder {
    files: BTreeMap<PathBuf, Vec<u8>>,
    allowed: BTreeSet<Hazard> = BTreeSet::new(),
    renames: Renames = Renames::new(),
    partitions: BTreeMap<QualifiedName, Partitioning> = BTreeMap::new(),
    needed: BTreeSet<String> = BTreeSet::new(),
    former: BTreeSet<String> = BTreeSet::new(),
    limits: Limits = Limits { lock_timeout: Duration::from_secs(30), .. },
    reviewed: Option<Review> = None,
}

impl Folder {
    fn new(sql: &str) -> Self {
        let files = sql.split_inclusive(";\n").enumerate().map(|(index, text)| (PathBuf::from(format!("{index:02}.sql")), format!("{} -- without a line end", text.trim_end()).into_bytes()));
        Self { files: files.collect(), .. }
    }

    const fn declaration(&self) -> Declaration<'_> {
        let Self { files, allowed, renames, partitions, needed, former, limits, reviewed } = self;
        Declaration { files, allowed_hazards: allowed, renames, partitions, needed_versions: needed, former_versions: former, limits: *limits, reviewed: reviewed.as_ref() }
    }

    fn version(&self) -> BTreeSet<String> { BTreeSet::from([self.declaration().digest()]) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn planned<'spec>(server: &Server<'_>, spec: &'spec ServerSpec<'spec>) -> Result<ServerPlan<'spec>, PostgresError> {
    let mut plan = server.plan(spec, server.observe(spec).await?).await;
    plan.databases.retain(|_, database| !database.is_empty());
    mem::take(&mut plan.refused).into_values().next().map_or(Ok(plan), Err)
}

async fn left(server: &Server<'_>, spec: &ServerSpec<'_>) -> Result<Option<String>, PostgresError> {
    let plan = planned(server, spec).await?;
    Ok((!plan.is_empty()).then(|| format!("{:?}, {:?}, {:?}", plan.roles, plan.databases, plan.logins)))
}

fn unapproved<T>(answer: Result<T, PostgresError>) -> Result<BTreeSet<Hazard>, PostgresError> {
    match answer {
        Ok(_) => Ok(BTreeSet::new()),
        Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.into_iter().collect()),
        Err(other) => Err(other),
    }
}

// --- [INTERRUPTIONS]

fn intercepted(docker: &ProjectClient, point: &Arc<Failpoint>, is_effect: impl Fn(&str, &str) -> bool + Clone + Send + Sync + 'static) -> Result<(ProjectClient, Proxy), Box<dyn Error>> {
    let proxy = Proxy::new(docker.host().local_socket().ok_or("Docker has no local socket")?, point, move |method, uri| is_effect(method.as_str(), uri.path()))?;
    Ok((ProjectClient { docker: Docker::connect(Host::socket(&proxy.socket))?, ..docker.clone() }, proxy))
}

async fn interrupted<T>(server: &Instance<'_>, point: &Arc<Failpoint>, change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let container = server.container();
    let (docker, _commands) = intercepted(container.docker, point, |method, _| method != "GET" && method != "HEAD")?;
    let relayed = async |port: NonZero<u16>| {
        let (port, relay) = wire::postgres(format!("127.0.0.1:{port}"), point).await?;
        Ok::<_, Box<dyn Error>>((NonZero::try_from(port)?, relay))
    };
    let (port, _answers) = relayed(server.administrator.port).await?;
    let pooler = OptionFuture::from(server.hosting.pooler().map(relayed)).await.transpose()?;
    let hosting = Hosting::SelfHosted { pooler: pooler.as_ref().map(|(port, _)| *port) };
    let cut = Server { administrator: zirbana_postgres::Connection { port, ..server.administrator }, hosting, ..**server };
    Ok(point.run(Box::pin(change(Container { docker: &docker, ..container }.server(cut)))).await)
}
