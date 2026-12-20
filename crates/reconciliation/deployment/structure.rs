use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::PathBuf;

use backon::{BackoffBuilder, ExponentialBuilder};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use tokio::time;
use zirbana_docker::archive::written;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::DockerError;
use zirbana_docker::project::{Project, labels, network};
use zirbana_docker::command::{ExecLimits, Temporary};
use zirbana_document::catalog::postgres::{EngineRole, PASSWORD, PORT, SchemaRisk, USER, engine_role};
use zirbana_document::catalog::Upload;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_shares::postgres::structure::{Catalog, SchemaPlan};
use zirbana_shares::postgres::MAINTENANCE;
use zirbana_state::record::draw;

use crate::DriverError;
use crate::services::postgres;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Helper<'run> {
    docker: &'run Docker,
    pub(super) id: &'run str,
    until: time::Instant,
}

impl Helper<'_> {
    pub(super) const fn postgres<'client>(&'client self, host: &'client str, database: &'client str, password: &'client SecretString) -> Client<'client> {
        Client { helper: *self, host, database, user: "postgres", password, options: MAINTENANCE }
    }
}

pub(super) struct Client<'server> {
    helper: Helper<'server>,
    host: &'server str,
    database: &'server str,
    user: &'server str,
    password: &'server SecretString,
    options: &'server [(&'server str, &'server str)],
}

impl Client<'_> {
    async fn execute<'arg>(
        &self,
        program: &'arg str,
        arguments: impl IntoIterator<Item = &'arg str>,
        stdin: Option<&[u8]>,
        additional: Option<String>,
    ) -> Result<Vec<u8>, DriverError> {
        let options = self.options.iter().format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
        let environment = [
            format!("PGHOST={}", self.host),
            format!("PGPORT={PORT}"),
            format!("PGDATABASE={}", self.database),
            format!("PGUSER={}", self.user),
            format!("PGPASSWORD={}", self.password.expose_secret()),
            format!("PGOPTIONS=-c client_encoding=UTF8 {options}"),
        ];
        let cmd = core::iter::once(program).chain(arguments).map(str::to_owned).collect();
        let config = ExecConfig { cmd: Some(cmd), env: Some(environment.into_iter().chain(additional).collect()), ..ExecConfig::default() };
        let Helper { docker, id, until } = self.helper;
        let limits = ExecLimits { within: until.saturating_duration_since(time::Instant::now()), .. };
        Ok(docker.capture(id, config, stdin, limits).await?.success(id, program.to_owned())?)
    }

    pub(super) async fn run(&self, program: &str, arguments: &[&str]) -> Result<Vec<u8>, DriverError> {
        self.execute(program, arguments.iter().copied(), None, None).await
    }

    pub(super) async fn psql(&self, sql: &[u8], options: &[&str]) -> Result<Vec<u8>, DriverError> {
        let args = ["-XqAt", "-v", "ON_ERROR_STOP=1"].into_iter().chain(options.iter().copied());
        self.execute("psql", args, Some(sql), None).await
    }

    async fn namespaces(&self) -> Result<Catalog, DriverError> {
        let bytes = self.psql(include_bytes!("namespaces.sql"), &[]).await?;
        zirbana_document::wire::read(&bytes).map_err(|failure| io::Error::other(failure).into())
    }

    async fn pgschema(&self, operation: &str, schema: &str, options: &[&str], plan_password: Option<&SecretString>) -> Result<Vec<u8>, DriverError> {
        let args = [operation, "--host", self.host, "--db", self.database, "--user", self.user, "--sslmode", "disable", "--schema", schema];
        let environment = plan_password.map(|password| format!("PGSCHEMA_PLAN_PASSWORD={}", password.expose_secret()));
        self.execute("pgschema", args.into_iter().chain(options.iter().copied()), None, environment).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn prepare(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    database: &str,
    administrator: &SecretString,
    files: &[(PathBuf, Vec<u8>)],
    allow: &BTreeSet<SchemaRisk>,
) -> Result<Vec<SchemaPlan>, DriverError> {
    let secret = draw(Generated::Password, &mut UnwrapErr(SysRng));
    let actor = engine_role(database, EngineRole::Migrator);
    let settings = MAINTENANCE.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
    with_helper(docker, project, instance, HelperMode::Shadow { password: &secret, database }, HELPER_LIMIT, async |helper| {
        let target = helper.postgres(instance.as_ref(), database, administrator);
        let shadow = helper.postgres("127.0.0.1", database, &secret);
        let definition = Client { user: &actor, options: &settings, ..shadow };
        let prior = target.namespaces().await?;
        let role = format!("\"{}\"", actor.replace('"', "\"\""));
        let database_name = format!("\"{}\"", database.replace('"', "\"\""));
        let actor_ddl = format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{}'; ALTER DATABASE {database_name} OWNER TO {role}; \
             ALTER DEFAULT PRIVILEGES FOR ROLE {role} REVOKE EXECUTE ON ROUTINES FROM PUBLIC;",
            secret.expose_secret().replace('\'', "''"),
        );
        shadow.psql(actor_ddl.as_bytes(), &[]).await?;
        let mut catalog = target.psql(include_bytes!("extensions.sql"), &[]).await?;
        catalog.extend(target.psql(SESSION_SETTINGS.as_bytes(), &[]).await?);
        if !catalog.is_empty() {
            shadow.psql(&catalog, &[]).await?;
        }
        let fence = draw(Generated::Password, &mut UnwrapErr(SysRng));
        let fence = fence.expose_secret();
        let mut sql = Vec::new();
        writeln!(sql, "\\restrict {fence}\nBEGIN;")?;
        for (file, bytes) in files {
            let text = core::str::from_utf8(bytes).map_err(|failed| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {failed}", file.display())))?;
            writeln!(sql, "{text}")?;
        }
        writeln!(sql, "COMMIT;\n\\unrestrict {fence}")?;
        definition.psql(&sql, &[]).await?;
        let desired = shadow.namespaces().await?;
        match (desired.reserved, desired.unsupported.is_empty()) {
            (true, _) => return Err(io::Error::other(format!("database {database} declares the engine-owned zirbana schema")).into()),
            (false, false) => return Err(io::Error::other(format!("database {database} declares unsupported {}", desired.unsupported.join(", "))).into()),
            (false, true) => {}
        }

        written(docker, helper.id, "/tmp/pgschema.toml", USER, CONFIG).await?;
        let mut prepared = BTreeMap::new();
        for name in prior.names.union(&desired.names) {
            let options = [
                "--plan-db-state",
                "--plan-host",
                shadow.host,
                "--plan-db",
                shadow.database,
                "--plan-user",
                shadow.user,
                "--plan-sslmode",
                "disable",
                "--output-json",
                "stdout",
                "--no-color",
            ];
            let native = target.pgschema("plan", name, &options, Some(shadow.password)).await?;
            if let Some(plan) = SchemaPlan::decode(name.clone(), native).map_err(io::Error::other)? {
                prepared.insert(name.as_str(), plan);
            }
        }
        Ok(prior.order(&desired, database, prepared, allow)?)
    })
    .await
}

pub(crate) async fn apply(docker: &Docker, project: &Project, instance: &Name, database: &str, password: &SecretString, plans: &[SchemaPlan]) -> Result<(), DriverError> {
    let mut executable = plans.iter().filter(|plan| plan.executable()).peekable();
    if executable.peek().is_none() {
        return Ok(());
    }
    let role = engine_role(database, EngineRole::Migrator);
    with_helper(docker, project, instance, HelperMode::Client, HELPER_LIMIT, async |helper| {
        written(docker, helper.id, "/tmp/pgschema.toml", USER, CONFIG).await?;
        let target = Client { user: &role, ..helper.postgres(instance.as_ref(), database, password) };
        for (index, plan) in executable.clone().enumerate() {
            let applied = async {
                written(docker, helper.id, "/tmp/plan.json", USER, plan.native()).await?;
                target.pgschema("apply", &plan.schema, &["--plan", "/tmp/plan.json", "--auto-approve"], None).await?;
                Ok(())
            }.await;
            applied.map_err(|source| DriverError::SchemaApply {
                database: database.to_owned(),
                schema: plan.schema.clone(),
                completed: executable.clone().take(index).map(|prior| prior.schema.clone()).collect(),
                source: Box::new(source),
            })?;
        }
        Ok(())
    })
    .await
}

const SESSION_SETTINGS: &str = "
WITH settings AS (
    SELECT CASE WHEN s.setrole = 0 THEN format('ALTER DATABASE %I', d.datname)
                WHEN s.setdatabase = 0 THEN format('ALTER ROLE %I', pg_get_userbyid(d.datdba))
                ELSE format('ALTER ROLE %I IN DATABASE %I', pg_get_userbyid(d.datdba), d.datname)
           END AS target,
           s.setrole, s.setdatabase, split_part(value, '=', 1) AS name, substring(value FROM strpos(value, '=') + 1) AS value
    FROM pg_database d
    JOIN pg_db_role_setting s ON s.setdatabase IN (0, d.oid) AND s.setrole IN (0, d.datdba)
    CROSS JOIN LATERAL unnest(s.setconfig) AS config(value)
    WHERE d.datname = current_database()
)
SELECT CASE WHEN g.context IN ('backend', 'superuser-backend') THEN format('%s SET %I TO %L;', s.target, s.name, s.value)
            ELSE format('DO %L;', format('BEGIN PERFORM pg_catalog.set_config(%L, %L, true); %s SET %I FROM CURRENT; END;', s.name, s.value, s.target, s.name))
       END
FROM settings s LEFT JOIN pg_settings g ON g.name = s.name
ORDER BY s.name, s.setrole, s.setdatabase";

const CONFIG: &[u8] = b"[ignore]\nschemas = [\"zirbana\"]\nprivileges = [\"*\"]\ndefault_privileges = [\"*\"]\n";

pub(super) const HELPER_LIMIT: Duration = Duration::from_mins(5);

pub(super) enum HelperMode<'request> {
    Shadow { password: &'request SecretString, database: &'request str },
    Client,
}

pub(super) async fn with_helper<T>(
    docker: &Docker,
    project: &Project,
    instance: &Name,
    mode: HelperMode<'_>,
    lifespan: Duration,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let until = time::Instant::now() + lifespan;
    let container = zirbana_docker::project::unit(project, instance, None).map_err(|refusal| zirbana_plan::PlanError::Refused(NEVec::new(refusal)))?;
    let target = docker.inspect_container(&container, None).await?;
    let image = target.image.ok_or_else(|| io::Error::other(format!("missing PostgreSQL image for {container}")))?;
    let endpoint = network(project).name;
    match mode {
        HelperMode::Shadow { password, database } => {
            let command = target.config.and_then(|config| config.cmd).ok_or_else(|| io::Error::other(format!("missing PostgreSQL server command for {container}")))?;
            let uploads = if command.contains(&postgres::argument()) {
                let config = zirbana_docker::archive::read(docker, &container, postgres::CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing PostgreSQL configuration for {container}")))?;
                vec![postgres::upload(config), postgres::access()]
            } else { Vec::new() };
            helper(docker, server(image, endpoint, password, database, lifespan, command), &uploads, true, until, run).await
        }
        HelperMode::Client => {
            let mut body = helper_body(image, endpoint);
            body.cmd = Some(vec!["sleep".to_owned(), lifespan.as_secs_f64().to_string()]);
            helper(docker, body, &[], false, until, run).await
        }
    }
}

pub(super) async fn with_restoration<T>(docker: &Docker, image: &str, password: &SecretString, lifespan: Duration, run: impl AsyncFnOnce(Helper<'_>) -> Result<T, DriverError>) -> Result<T, DriverError> {
    let body = server(image.to_owned(), "none".to_owned(), password, "postgres", lifespan, vec!["postgres".to_owned()]);
    helper(docker, body, &[], true, time::Instant::now() + lifespan, run).await
}

fn server(image: String, network: String, password: &SecretString, database: &str, lifespan: Duration, command: Vec<String>) -> ContainerCreateBody {
    let host = format!("listen_addresses={}", core::net::Ipv4Addr::LOCALHOST);
    ContainerCreateBody {
        entrypoint: Some(vec!["timeout".to_owned(), "--signal=TERM".to_owned(), lifespan.as_secs_f64().to_string(), "docker-entrypoint.sh".to_owned()]),
        cmd: Some(command.into_iter().chain(["-c", &host, "-c", "archive_mode=off", "-c", "ssl=off"].map(str::to_owned)).collect()),
        env: Some(vec![format!("{PASSWORD}={}", password.expose_secret()), format!("POSTGRES_DB={database}")]),
        ..helper_body(image, network)
    }
}

fn helper_body(image: String, network: String) -> ContainerCreateBody {
    ContainerCreateBody {
        image: Some(image),
        working_dir: Some("/tmp".to_owned()),
        labels: Some(labels(&Project::Helper)),
        host_config: Some(HostConfig { network_mode: Some(network), auto_remove: Some(true), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    }
}

async fn helper<T>(
    docker: &Docker,
    body: ContainerCreateBody,
    uploads: &[Upload],
    postgres: bool,
    until: time::Instant,
    run: impl AsyncFnOnce(Helper<'_>) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let timed_out = |elapsed| DriverError::from(io::Error::new(io::ErrorKind::TimedOut, elapsed));
    let container = time::timeout_at(until, Temporary::create(docker, body, None)).await.map_err(timed_out)??;
    let id = container.id();
    let started = time::timeout_at(until, async {
        futures::future::OptionFuture::from((!uploads.is_empty()).then(|| zirbana_docker::rollout::upload(docker, id, uploads))).await.transpose()?;
        docker.start_container(id, None).await?;
        futures::future::OptionFuture::from(postgres.then(|| wait_for_server(docker, id))).await.transpose()?;
        run(Helper { docker, id, until }).await
    })
    .await;
    match (started.map_err(timed_out).flatten(), container.close().await) {
        (outcome, Ok(())) => outcome,
        (Ok(_), Err(failure)) => Err(failure.into()),
        (Err(source), Err(cleanup)) => Err(DriverError::HelperCleanup { source: Box::new(source), cleanup: Box::new(cleanup) }),
    }
}

async fn wait_for_server(docker: &Docker, id: &str) -> Result<(), DriverError> {
    let cmd = ["pg_isready", "-h", "127.0.0.1", "-U", "postgres"].map(str::to_owned).into();
    let config = ExecConfig { cmd: Some(cmd), ..ExecConfig::default() };
    let mut delays = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(Duration::from_secs(1)).with_jitter().without_max_times().build();
    loop {
        match docker.output(id, config.clone()).await {
            Ok(_) => break Ok(()),
            Err(DockerError::Exited { status: 1 | 2, .. }) if let Some(delay) = delays.next() => time::sleep(delay).await,
            Err(failed) => break Err(failed.into()),
        }
    }
}
