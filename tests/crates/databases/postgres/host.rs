use core::{error::Error, mem, ops::Deref, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{path::PathBuf, sync::Arc};

use sqlx::{Connection, PgConnection};
use zirbana_docker_tests::{Call, intercepted};
use zirbana_faults::{Failpoint, wire};
use zirbana_postgres::databases::{Acquisition, Contents, Prepared};
use zirbana_postgres::docker::{Container, Instance};
use zirbana_postgres::hazards::{Hazard, HazardKind, InvalidRenames, Renamed, Renames};
use zirbana_postgres::installation::{QualifiedName, RoleNames};
use zirbana_postgres::partitions::Partitioning;
use zirbana_postgres::schema::catalog::{Id, Kind};
use zirbana_postgres::schema::execution::{Limits, Progress, Proposal, Review};
use zirbana_postgres::schema::{Declaration, Desired};
use zirbana_postgres::{DatabaseSpec, Hosting, PostgresError, Server, ServerPlan, ServerSpec};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer, sqlstate};

// --- [MODULES] -------------------------------------------------------------------------

mod archiving;
mod changes;
mod copies;
mod declared;
mod execution;
mod installation;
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

    const fn contents(&self) -> Contents<'_> { Contents { extensions: &self.extensions, settings: &self.settings, .. } }

    const fn declared<'spec>(&'spec self, folder: &'spec Folder) -> Contents<'spec> {
        Contents { schema: Some(Desired::Declared { declaration: folder.declaration(), evaluation: self.database.server.evaluation() }), ..self.contents() }
    }

    const fn acquiring<'spec>(&'spec self, acquisition: Acquisition<'spec>) -> DatabaseSpec<'spec> { DatabaseSpec { name: self.database.name.as_str(), roles: &self.roles, acquisition, .. } }

    const fn creating<'spec>(&'spec self, contents: Contents<'spec>) -> DatabaseSpec<'spec> { self.acquiring(Acquisition::Create(contents)) }

    const fn spec(&self) -> DatabaseSpec<'_> { self.creating(self.contents()) }

    const fn with<'spec>(&'spec self, folder: &'spec Folder) -> DatabaseSpec<'spec> { self.creating(self.declared(folder)) }

    const fn adopting(&self) -> DatabaseSpec<'_> { self.acquiring(Acquisition::Adopt(self.contents())) }

    fn reading<'spec>(&'spec self, host: &'spec Self) -> DatabaseSpec<'spec> { DatabaseSpec { name: &host.name, ..self.acquiring(Acquisition::Read) } }

    fn server_spec<'spec>(&'spec self, database: DatabaseSpec<'spec>) -> ServerSpec<'spec> {
        ServerSpec { databases: vec![database], credentials: self.roles.iter().map(|role| (role, self.database.server.password)).collect(), .. }
    }

    fn recorded(&self) -> [(String, RoleNames); 1] { [(self.name.clone(), self.roles.clone())] }

    // --- [OPERATIONS]

    fn server(&self) -> Server<'_> {
        let server = *self.database.server.server(self.owner);
        let Some(user) = self.administrator.as_deref() else { return server };
        let database = if self.roles.owner == user { self.name.as_str() } else { server.administrator.database };
        Server { administrator: zirbana_postgres::Connection { user, database, ..server.administrator }, hosting: Hosting::Managed, container: None, ..server }
    }

    async fn reconcile(&self, database: DatabaseSpec<'_>) -> Result<(), PostgresError> { self.server().reconcile(&self.server_spec(database)).await }

    async fn left(&self, database: DatabaseSpec<'_>) -> Result<Option<String>, PostgresError> { left(&self.server(), &self.server_spec(database)).await }

    async fn proposed(&self, database: DatabaseSpec<'_>) -> Result<Option<Proposal>, PostgresError> {
        Ok(planned(&self.server(), &self.server_spec(database)).await?.databases.values().find_map(|database| database.schema.as_deref().cloned()))
    }

    async fn apply(&self, plan: &ServerPlan<'_>, report: impl Fn(Progress<'_>) + Sync) -> Result<(), PostgresError> {
        let failures = self.server().apply_with(plan, async |_: &str, prepared: Result<Prepared<'_>, PostgresError>| prepared?.change_schema(&report).await).await;
        failures.into_values().next().map_or(Ok(()), Err)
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
        match self.enter(role).await? {
            Some(session) => session.close().await.map(|()| true),
            None => Ok(false),
        }
    }

    async fn enter(&self, role: &str) -> Result<Option<PgConnection>, sqlx::Error> {
        match self.login(role).await {
            Ok(session) => Ok(Some(session)),
            refused => match sqlstate(refused)?.as_deref() {
                Some("28000" | "28P01" | "42501" | "53300") => Ok(None),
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

fn id(kind: Kind, path: &str) -> Id { Id { kind, path: path.to_owned() } }

pub(super) fn hazards(named: &[(HazardKind, &str)]) -> BTreeSet<Hazard> { named.iter().map(|&(kind, path)| Hazard { kind, path: path.to_owned() }).collect() }

pub(super) fn renames(entries: &[(&str, Renamed)]) -> Result<Renames, InvalidRenames> {
    entries.iter().map(|(former, renamed)| ((*former).to_owned(), renamed.clone())).collect::<BTreeMap<_, _>>().try_into()
}

pub(super) fn same(to: &str) -> Renamed { Renamed::Same(to.to_owned()) }

fn converted(to: &str, up: &str, down: &str) -> Renamed { Renamed::Converted { to: to.to_owned(), up: up.to_owned(), down: down.to_owned() } }

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn planned<'spec>(server: &Server<'_>, spec: &'spec ServerSpec<'spec>) -> Result<ServerPlan<'spec>, PostgresError> {
    let mut plan = server.plan(spec).await?;
    plan.databases.retain(|_, database| !database.is_empty());
    mem::take(&mut plan.refused).into_values().next().map_or(Ok(plan), Err)
}

async fn left(server: &Server<'_>, spec: &ServerSpec<'_>) -> Result<Option<String>, PostgresError> {
    let plan = planned(server, spec).await?;
    Ok((!plan.is_empty()).then(|| format!("{:?}, {:?}", plan.roles, plan.databases)))
}

fn unapproved<T>(answer: Result<T, PostgresError>) -> Result<BTreeSet<Hazard>, PostgresError> {
    match answer {
        Ok(_) => Ok(BTreeSet::new()),
        Err(PostgresError::Hazards { hazards, .. }) => Ok(hazards.into_iter().collect()),
        Err(other) => Err(other),
    }
}

// --- [INTERRUPTIONS]

async fn interrupted<T>(server: &Instance<'_>, point: &Arc<Failpoint>, change: impl AsyncFnOnce(Instance<'_>) -> Result<T, PostgresError>) -> Result<Option<Result<T, PostgresError>>, Box<dyn Error>> {
    let container = server.container();
    let (docker, _commands) = intercepted(container.docker, point, Call::is_write)?;
    let (port, _answers) = wire::postgres(format!("127.0.0.1:{}", server.administrator.port), point).await?;
    let cut = Server { administrator: zirbana_postgres::Connection { port: port.try_into()?, ..server.administrator }, ..**server };
    Ok(point.run(Box::pin(change(Container { docker: &docker, ..container }.server(cut)))).await)
}
