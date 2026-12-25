use core::iter;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, Mount};
use itertools::Itertools;
use rand::distr::{Alphanumeric, SampleString};
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use tokio::time::sleep;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::health::NotReady;
use zirbana_docker::containers::helpers::HelperContainer;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError};

use super::containers::{self, SERVER_PORT, SETTINGS_FILE};
use crate::connection::{ADMINISTRATOR, MAINTENANCE_SETTINGS, literal};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::replica::Replica;
use crate::schema::Comparison;
use crate::schema::changes::{Catalog, Changes, HazardKind, Lock};
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const WORKING_DIRECTORY: &str = "/tmp";

const PROGRAM_SETTINGS: [(&str, &str); MAINTENANCE_SETTINGS.len() + 1] = {
    let mut settings = [("event_triggers", "off"); MAINTENANCE_SETTINGS.len() + 1];
    let (stated, _) = settings.split_at_mut(MAINTENANCE_SETTINGS.len());
    stated.copy_from_slice(MAINTENANCE_SETTINGS);
    settings
};

const REHEARSAL: &str = "SET search_path = '';\nSET check_function_bodies = off;\n";

const OWNER: &[u8] = b"SELECT format('CREATE ROLE %I', :'owner') WHERE NOT EXISTS (SELECT FROM pg_catalog.pg_roles WHERE rolname = :'owner') \\gexec
\\getenv password PGPASSWORD
ALTER ROLE :\"owner\" LOGIN PASSWORD :'password' CONNECTION LIMIT -1;
ALTER DATABASE :\"target\" OWNER TO :\"owner\";";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Helper<'run> {
    pub(super) docker: &'run Docker,
    pub(super) id: &'run str,
}

#[derive(Clone, Copy)]
pub(super) struct Session<'run> {
    pub(super) helper: Helper<'run>,
    pub(super) host: &'run str,
    pub(super) database: &'run str,
    pub(super) user: &'run str,
    pub(super) password: &'run SecretString,
    pub(super) settings: &'run [(&'run str, &'run str)],
}

pub(super) struct Disposable<'request> {
    pub(super) image: String,
    pub(super) network: String,
    pub(super) password: &'request SecretString,
    pub(super) settings: &'request BTreeMap<String, String>,
    pub(super) in_memory: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROGRAMS]

impl<'run> Helper<'run> {
    pub(super) const fn administrator<'session>(self, host: &'session str, database: &'session str, password: &'session SecretString) -> Session<'session>
    where 'run: 'session {
        Session { helper: self, host, database, user: ADMINISTRATOR, password, settings: &PROGRAM_SETTINGS }
    }
}

impl Session<'_> {
    pub(super) async fn run(self, program: &str, arguments: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, PostgresError> {
        let Self { helper: Helper { docker, id }, host, database, user, password, settings } = self;
        let environment = [
            format!("PGHOST={host}"),
            format!("PGPORT={SERVER_PORT}"),
            format!("PGDATABASE={database}"),
            format!("PGUSER={user}"),
            format!("PGPASSWORD={}", password.expose_secret()),
            format!("PGOPTIONS=-c client_encoding=UTF8 {}", options(settings)),
        ];
        let command = iter::once(&program).chain(arguments).map(|&word| word.to_owned()).collect();
        let config = ExecConfig { cmd: Some(command), env: Some(environment.into()), ..ExecConfig::default() };
        Ok(docker.capture(id, config, input, Limits { within: Duration::MAX, .. }).await?.success(id, program.to_owned())?)
    }

    pub(super) async fn psql(self, sql: &[u8], arguments: &[&str]) -> Result<Vec<u8>, PostgresError> { self.run("psql", &[&["-XqAt", "-v", "ON_ERROR_STOP=1"], arguments].concat(), Some(sql)).await }
}

pub(super) fn draw() -> SecretString { Alphanumeric.sample_string(&mut UnwrapErr(SysRng), 32).into() }

fn options(settings: &[(&str, &str)]) -> impl core::fmt::Display { settings.iter().map(|(name, value)| format!("-c {name}={value}")).join(" ") }

pub(super) async fn query(docker: &Docker, container: &str, database: &str, sql: &str) -> Result<Vec<u8>, PostgresError> {
    let command = ["psql", "-XqAt", "-U", ADMINISTRATOR, "-d", database, "-v", "ON_ERROR_STOP=1"].map(str::to_owned).into();
    let environment = vec![format!("PGOPTIONS={} -c session_preload_libraries=", options(&PROGRAM_SETTINGS))];
    let config = ExecConfig { cmd: Some(command), env: Some(environment), ..ExecConfig::default() };
    Ok(docker.capture(container, config, Some(sql.as_bytes()), Limits { .. }).await?.success(container, "psql".to_owned())?)
}

// --- [CONTAINERS]

impl Server<'_> {
    pub(super) async fn with_client<T>(&self, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = self.container()?;
        let network = format!("container:{}", container.unit());
        let client = HelperContainer::start(container.docker, &container.project.namespace, body(container.image().await?, network, None), None).await?;
        let outcome = run(Helper { docker: container.docker, id: client.id() }).await;
        PostgresError::cleaned(outcome, client.close().await.map_err(PostgresError::from))
    }

    pub(crate) async fn compare(
        &self,
        (database, owner): (&str, &str),
        files: &[(PathBuf, Vec<u8>)],
        extensions: &[ExtensionChange],
        allowed: &BTreeSet<HazardKind>,
    ) -> Result<Comparison, PostgresError> {
        let text = |(file, bytes): &(PathBuf, Vec<u8>)| String::from_utf8(bytes.clone()).map_err(|source| PostgresError::refused(format_args!("SQL file `{}`", file.display()), source.utf8_error()));
        let texts = files.iter().map(text).collect::<Result<Vec<_>, _>>()?;
        let (container, password, fence) = (self.container()?, draw(), draw());
        let fence = fence.expose_secret();
        let live = self.catalog(database).await?;
        let (replica, settings) = self.endpoints.with_session(database, async |connection| Ok((Replica::read(&mut *connection).await?, SETTINGS_FILE.stated(connection).await?))).await?;
        let shadow = Disposable { image: container.image().await?, network: container.project.network().name, password: &password, settings: &settings, in_memory: true };
        let limits = MAINTENANCE_SETTINGS.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
        let extended = extensions.iter().map(ExtensionChange::statement).join(";\n");
        let comparing = async |helper: Helper<'_>| {
            let administrator = helper.administrator("127.0.0.1", ADMINISTRATOR, &password);
            let owned = [("owner", owner), ("target", database)].map(|(name, value)| format!("{name}={value}"));
            let owned = owned.each_ref().map(|value| ["-v", value]).concat();
            let created = async |held: &BTreeSet<String>| {
                let scratch = replica.create(administrator, database, held).await?;
                scratch.psql(replica.prepare.join(";\n").as_bytes(), &[]).await?;
                scratch.psql(OWNER, &owned).await.map(|_| scratch)
            };
            let scratch = created(&BTreeSet::new()).await?;
            scratch.psql(extended.as_bytes(), &[]).await?;
            let session = Session { user: owner, settings: &limits, ..scratch };
            let declaration = format!("\\restrict {fence}\nBEGIN;\n{}\nCOMMIT;\n\\unrestrict {fence}\n", texts.join("\n"));
            session.psql(declaration.as_bytes(), &[]).await?;
            let reserved = self.reserved_schemas.iter().format_with(",", |name, out| out(&format_args!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))));
            let query = format!("SET search_path = '';\n{}\n\\bind :reserved \\g\n", Catalog::QUERY.replace("$2", "NULL"));
            let desired = PostgresError::decode::<Catalog>("psql", &scratch.psql(query.as_bytes(), &["-v", &format!("reserved={{{reserved}}}")]).await?)?;
            let changes = live.changes(&desired, database, allowed)?;
            if live.is_empty() || changes.is_empty() {
                return Ok(Comparison { changes, locks: Ok(Vec::new()), desired });
            }
            let rehearsing = async {
                administrator.psql(b"DROP DATABASE :\"target\" WITH (FORCE)", &owned).await?;
                let scratch = created(&replica.roles.keys().cloned().collect()).await?;
                session.psql(format!("{REHEARSAL}{}", live.created(database)?.statements().join(";\n")).as_bytes(), &[]).await?;
                scratch.psql(extended.as_bytes(), &[]).await?;
                changes.rehearse(session).await
            };
            let locks = rehearsing.await.map_err(|failure: PostgresError| Report::new(failure).to_string());
            Ok(Comparison { changes, locks, desired })
        };
        with_disposable(container.docker, &container.project.namespace, shadow, comparing).await
    }
}

impl Changes {
    async fn rehearse(&self, session: Session<'_>) -> Result<Vec<Lock>, PostgresError> {
        const HELD: &str = "SELECT pg_catalog.pg_stat_force_next_flush(), coalesce(jsonb_agg(jsonb_build_object('oid', c.oid, 'name', c.oid::regclass, 'filenode', c.relfilenode)), '[]') AS held
            FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind IN ('r', 'p', 'm', 'v') AND n.nspname <> 'information_schema' AND NOT starts_with(n.nspname, 'pg_') \\gset";
        const LOCKS: &str = include_str!("../schema/locks.sql");
        let alone = |statement: &String| {
            format!(
                "{HELD}\n\\set ON_ERROR_STOP 0\nBEGIN;\n{statement};\n\\if :ERROR\nROLLBACK;\n\\set ON_ERROR_STOP 1\n{statement};\n\\else\n\\set ON_ERROR_STOP 1\n{LOCKS};\nCOMMIT;\n\\endif\n"
            )
        };
        let together = (!self.together.is_empty()).then(|| format!("{HELD}\nBEGIN;\n{};\n{LOCKS};\nCOMMIT;\n", self.together.join(";\n")));
        let script = self.before.iter().map(alone).chain(together).chain(self.online.iter().map(alone)).join("");
        let printed = session.psql(format!("{REHEARSAL}{script}").as_bytes(), &[]).await?;
        let read = printed.split(|&byte| byte == b'\n').filter(|line| !line.is_empty()).map(|line| PostgresError::decode::<Vec<Lock>>("psql", line));
        Ok(read.collect::<Result<Vec<_>, _>>()?.concat())
    }
}

impl Replica {
    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, held: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let missing = || self.roles.iter().filter(|(name, _)| !held.contains(*name)).map(|(_, role)| role);
        let roles = missing().map(|role| &role.create).chain(missing().flat_map(|role| &role.finish)).format_with("", |statement, out| out(&format_args!("{statement};\n")));
        let created = format!("{roles}SELECT format({}, :'target') \\gexec\n", literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }
}

pub(super) async fn with_disposable<T>(
    docker: &Docker,
    namespace: &Namespace,
    Disposable { image, network, password, settings, in_memory }: Disposable<'_>,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    let isolated = ["listen_addresses=127.0.0.1", "archive_mode=off", "ssl=off", "cron.launch_active_jobs=off"];
    let (server, uploads) = containers::server(password, settings, 1 << 30, Some(&isolated));
    let mounts = server.host_config.and_then(|host| host.mounts).filter(|_| in_memory);
    let container = HelperContainer::start(docker, namespace, ContainerCreateBody { env: server.env, ..body(image, network, mounts) }, None).await?;
    let id = container.id();
    let serving = async {
        let command = iter::once("docker-entrypoint.sh".to_owned()).chain(server.cmd.into_iter().flatten()).collect();
        container.run(command, Limits { within: Duration::MAX, bytes: usize::MAX }).await?.success(id, "postgres".to_owned())?;
        Err(DockerError::NotReady { name: id.to_owned(), reason: NotReady::Exited })
    };
    let outcome = async {
        docker.upload(id, &uploads).await?;
        tokio::select! {
            biased;
            ended = serving => ended.map_err(PostgresError::from),
            outcome = async {
                wait_for_server(docker, id).await?;
                run(Helper { docker, id }).await
            } => outcome,
        }
    };
    PostgresError::cleaned(Box::pin(outcome).await, container.close().await.map_err(PostgresError::from))
}

fn body(image: String, network: String, mounts: Option<Vec<Mount>>) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some(WORKING_DIRECTORY.to_owned()),
        host_config: Some(HostConfig { network_mode: Some(network), mounts, shm_size: Some(1 << 30), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

async fn wait_for_server(docker: &Docker, id: &str) -> Result<(), DockerError> {
    let config = ExecConfig { cmd: Some(["pg_isready", "-h", "127.0.0.1", "-U", ADMINISTRATOR].map(str::to_owned).into()), ..ExecConfig::default() };
    let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
    loop {
        match docker.output(id, config.clone()).await {
            Err(DockerError::Exited { status: 1 | 2, .. }) if let Some(delay) = delays.next() => sleep(delay).await,
            answered => break answered.map(drop),
        }
    }
}
