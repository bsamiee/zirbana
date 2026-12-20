use core::mem::DropGuard;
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
use serde::Deserialize;
use tokio::{runtime, time};
use zirbana_docker::archive::written;
use zirbana_docker::endpoint::{Docker, Reach};
use zirbana_docker::error::DockerError;
use zirbana_docker::project::{Project, labels, network};
use zirbana_docker::rollout::discarded;
use zirbana_document::catalog::postgres::{EngineRole, PASSWORD, USER, engine_role};
use zirbana_document::catalog::Upload;
use zirbana_document::names::Name;
use zirbana_document::secret::Generated;
use zirbana_shares::error::SharesError;
use zirbana_shares::postgres::structure::{SchemaPlan, SchemaRisk};
use zirbana_shares::postgres::MAINTENANCE;
use zirbana_state::record::draw;

use crate::error::DriverError;
use crate::services::postgres;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Namespaces {
    names: BTreeSet<String>,
    edges: Vec<Dependency>,
    reserved: bool,
    unsupported: Vec<String>,
}

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
struct Dependency {
    dependent: String,
    prerequisite: String,
    object: String,
    column: Option<String>,
    view: Option<String>,
    through: Option<String>,
}

struct Connection<'server> {
    host: &'server str,
    database: &'server str,
    user: &'server str,
    password: &'server SecretString,
    options: &'server [(&'server str, &'server str)],
}

impl Connection<'_> {
    async fn execute<'arg>(
        &self,
        docker: &Docker,
        helper: &str,
        words: impl IntoIterator<Item = &'arg str>,
        additional: Option<String>,
    ) -> Result<Vec<u8>, DriverError> {
        let options = self.options.iter().format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
        let authentication = format!("PGPASSWORD={}", self.password.expose_secret());
        let environment = [authentication, format!("PGOPTIONS=-c client_encoding=UTF8 {options}")];
        let config = ExecConfig { cmd: Some(words.into_iter().map(str::to_owned).collect()), env: Some(environment.into_iter().chain(additional).collect()), ..ExecConfig::default() };
        Ok(docker.output(helper, config).await?)
    }

    async fn namespaces(&self, docker: &Docker, helper: &str) -> Result<Namespaces, DriverError> {
        let bytes = self.psql(docker, helper, "-c", include_str!("namespaces.sql")).await?;
        zirbana_document::wire::read(&bytes).map_err(|failure| io::Error::other(failure).into())
    }

    async fn psql(&self, docker: &Docker, helper: &str, mode: &str, text: &str) -> Result<Vec<u8>, DriverError> {
        let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-h", self.host, "-d", self.database, "-U", self.user, mode, text];
        self.execute(docker, helper, words, None).await
    }

    async fn pgschema(
        &self,
        docker: &Docker,
        helper: &str,
        (operation, schema): (&str, &str),
        options: &[&str],
        plan_password: Option<&SecretString>,
    ) -> Result<Vec<u8>, DriverError> {
        let native = ["pgschema", operation, "--host", self.host, "--db", self.database, "--user", self.user, "--sslmode", "disable", "--schema", schema];
        self.execute(docker, helper, native.into_iter().chain(options.iter().copied()), plan_password.map(|password| format!("PGSCHEMA_PLAN_PASSWORD={}", password.expose_secret()))).await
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
    allow: &[String],
) -> Result<Vec<SchemaPlan>, DriverError> {
    let approved = allow.iter().map(|kind| kind.parse::<SchemaRisk>()).collect::<Result<Vec<_>, _>>().map_err(io::Error::other)?;
    let secret = draw(Generated::Password, &mut UnwrapErr(SysRng));
    let actor = engine_role(database, EngineRole::Migrator);
    let target = Connection { host: instance.as_ref(), database, user: "postgres", password: administrator, options: MAINTENANCE };
    let shadow = Connection { host: "127.0.0.1", password: &secret, ..target };
    let settings = MAINTENANCE.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
    let definition = Connection { user: &actor, options: &settings, ..shadow };
    with_helper(docker, project, instance, HelperMode::Shadow { password: &secret, database }, HELPER_LIMIT, async |helper| {
        let prior = target.namespaces(docker, helper).await?;
        let role = format!("\"{}\"", actor.replace('"', "\"\""));
        let database_name = format!("\"{}\"", database.replace('"', "\"\""));
        let actor_ddl = format!(
            "CREATE ROLE {role} LOGIN PASSWORD '{}'; ALTER DATABASE {database_name} OWNER TO {role}; \
             ALTER DEFAULT PRIVILEGES FOR ROLE {role} REVOKE EXECUTE ON ROUTINES FROM PUBLIC;",
            secret.expose_secret().replace('\'', "''"),
        );
        shadow.psql(docker, helper, "-c", &actor_ddl).await?;
        let mut catalog = target.psql(docker, helper, "-c", include_str!("extensions.sql")).await?;
        catalog.extend(target.psql(docker, helper, "-c", SESSION_SETTINGS).await?);
        if !catalog.is_empty() {
            written(docker, helper, "/tmp/catalog.sql", USER, &catalog).await?;
            shadow.psql(docker, helper, "-f", "/tmp/catalog.sql").await?;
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
        written(docker, helper, "/tmp/definition.sql", USER, &sql).await?;
        definition.psql(docker, helper, "-f", "/tmp/definition.sql").await?;
        let desired = shadow.namespaces(docker, helper).await?;
        match (desired.reserved, desired.unsupported.is_empty()) {
            (true, _) => return Err(io::Error::other(format!("database {database} declares the engine-owned zirbana schema")).into()),
            (false, false) => return Err(io::Error::other(format!("database {database} declares unsupported {}", desired.unsupported.join(", "))).into()),
            (false, true) => {}
        }

        written(docker, helper, "/tmp/pgschema.toml", USER, CONFIG).await?;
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
            let native = target.pgschema(docker, helper, ("plan", name), &options, Some(shadow.password)).await?;
            if let Some(plan) = SchemaPlan::decode(name.clone(), native).map_err(io::Error::other)? {
                prepared.insert(name.as_str(), plan);
            }
        }
        let denied = prepared.values().flat_map(SchemaPlan::hazards).filter(|risk| !approved.contains(&risk.kind)).cloned().collect();
        match NEVec::try_from_vec(denied) {
            Some(hazards) => return Err(SharesError::SchemaHazards { database: database.to_owned(), hazards }.into()),
            None => (),
        }
        let desired = desired.edges.into_iter().collect::<BTreeSet<_>>();
        let prior = prior.edges.into_iter().collect::<BTreeSet<_>>();
        let edges = desired
            .difference(&prior)
            .filter(|edge| edge.through.is_none() && prepared.contains_key(edge.dependent.as_str()) && prepared.contains_key(edge.prerequisite.as_str()))
            .map(|edge| (edge.prerequisite.as_str(), edge.dependent.as_str()))
            .collect::<Vec<_>>();
        let removed = prepared.iter().map(|(&schema, plan)| (schema, plan.removals().collect::<BTreeSet<_>>())).collect::<BTreeMap<_, _>>();
        let removals = prior
            .iter()
            .filter_map(|edge| {
                let paths = removed.get(edge.prerequisite.as_str())?;
                let object = paths.get(edge.object.as_str());
                let name = object.or_else(|| edge.column.as_deref().and_then(|column| paths.get(column)))?;
                let retained = desired.iter().any(|wanted| {
                    edge.dependent == wanted.dependent
                        && match &edge.through {
                            Some(through) => wanted.through.is_none() && edge.view == wanted.view && through == &wanted.object,
                            None => edge.prerequisite == wanted.prerequisite && edge.object == wanted.object && (object.is_some() || edge.column == wanted.column),
                        }
                });
                Some(match retained || !prepared.contains_key(edge.dependent.as_str()) {
                    true => Err(io::Error::other(format!("database {database} cannot remove {name} while schema {} depends on it", edge.dependent))),
                    false => Ok((edge.dependent.as_str(), edge.prerequisite.as_str())),
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        ordered(database, prepared, edges.into_iter().chain(removals))
    })
    .await
}

pub(crate) async fn apply(docker: &Docker, project: &Project, instance: &Name, database: &str, password: &SecretString, plans: &[SchemaPlan]) -> Result<(), DriverError> {
    if plans.is_empty() {
        return Ok(());
    }
    let role = engine_role(database, EngineRole::Migrator);
    let target = Connection { host: instance.as_ref(), database, user: &role, password, options: MAINTENANCE };
    with_helper(docker, project, instance, HelperMode::Client, HELPER_LIMIT, async |helper| {
        written(docker, helper, "/tmp/pgschema.toml", USER, CONFIG).await?;
        for plan in plans {
            written(docker, helper, "/tmp/plan.json", USER, plan.native()).await?;
            target.pgschema(docker, helper, ("apply", &plan.schema), &["--plan", "/tmp/plan.json", "--auto-approve"], None).await?;
        }
        Ok(())
    })
    .await
}

fn ordered<'schema>(database: &str, mut plans: BTreeMap<&'schema str, SchemaPlan>, edges: impl IntoIterator<Item = (&'schema str, &'schema str)>) -> Result<Vec<SchemaPlan>, DriverError> {
    let mut incoming = plans.keys().map(|&name| (name, BTreeSet::new())).collect::<BTreeMap<_, _>>();
    let mut outward = BTreeMap::<_, BTreeSet<_>>::new();
    for (prerequisite, dependent) in edges {
        incoming.entry(dependent).or_default().insert(prerequisite);
        outward.entry(prerequisite).or_default().insert(dependent);
    }
    let mut available = incoming.iter().filter_map(|(&name, prerequisites)| prerequisites.is_empty().then_some(name)).collect::<BTreeSet<_>>();
    let mut ordered = Vec::with_capacity(plans.len());
    while let Some(schema) = available.pop_first() {
        ordered.extend(plans.remove(schema));
        for dependent in outward.remove(schema).into_iter().flatten() {
            let prerequisites = incoming.entry(dependent).or_default();
            prerequisites.remove(schema);
            if prerequisites.is_empty() {
                available.insert(dependent);
            }
        }
    }
    match plans.is_empty() {
        true => Ok(ordered),
        false => Err(io::Error::other(format!("database {database} changes mutually dependent schemas: {}", plans.keys().join(", "))).into()),
    }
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
    run: impl AsyncFnOnce(&str) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let container = zirbana_docker::project::unit(project, instance, None).map_err(|refusal| zirbana_plan::error::PlanError::Refused(NEVec::new(refusal)))?;
    let target = docker.inspect_container(&container, None).await?;
    let image = target.image.ok_or_else(|| io::Error::other(format!("missing PostgreSQL image for {container}")))?;
    let endpoint = network(project).name;
    match mode {
        HelperMode::Shadow { password, database } => {
            let command = target.config.and_then(|config| config.cmd).ok_or_else(|| io::Error::other(format!("missing PostgreSQL server command for {container}")))?;
            let uploads = match command.contains(&postgres::argument()) {
                true => {
                    let config = zirbana_docker::archive::read(docker, &container, postgres::CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing PostgreSQL configuration for {container}")))?;
                    vec![postgres::upload(config), postgres::access()]
                }
                false => Vec::new(),
            };
            helper(docker, server(image, endpoint, password, database, lifespan, command), &uploads, true, lifespan, run).await
        }
        HelperMode::Client => {
            let mut body = helper_body(image, endpoint);
            body.cmd = Some(vec!["sleep".to_owned(), lifespan.as_secs_f64().to_string()]);
            helper(docker, body, &[], false, lifespan, run).await
        }
    }
}

pub(super) async fn with_restoration<T>(docker: &Docker, image: &str, password: &SecretString, lifespan: Duration, run: impl AsyncFnOnce(&str) -> Result<T, DriverError>) -> Result<T, DriverError> {
    let body = server(image.to_owned(), "none".to_owned(), password, "postgres", lifespan, vec!["postgres".to_owned()]);
    helper(docker, body, &[], true, lifespan, run).await
}

fn server(image: String, network: String, password: &SecretString, database: &str, lifespan: Duration, command: Vec<String>) -> ContainerCreateBody {
    let host = format!("listen_addresses={}", std::net::Ipv4Addr::LOCALHOST);
    ContainerCreateBody {
        entrypoint: Some(vec!["timeout".to_owned(), "--signal=TERM".to_owned(), lifespan.as_secs_f64().to_string(), "docker-entrypoint.sh".to_owned()]),
        cmd: Some(command.into_iter().chain(["-c", &host, "-c", "archive_mode=off"].map(str::to_owned)).collect()),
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
    lifespan: Duration,
    run: impl AsyncFnOnce(&str) -> Result<T, DriverError>,
) -> Result<T, DriverError> {
    let docker = &docker.clone().with_request_timeout(lifespan);
    let id = docker.create_container(None, body).await?.id;
    let helper = DropGuard::new(id, |id| discard_abandoned(docker, id));
    let started = time::timeout(lifespan, async {
        let id = helper.as_str();
        futures::future::OptionFuture::from((!uploads.is_empty()).then(|| zirbana_docker::rollout::upload(docker, id, uploads))).await.transpose()?;
        docker.start_container(id, None).await?;
        futures::future::OptionFuture::from(postgres.then(|| wait_for_server(docker, id))).await.transpose()?;
        run(id).await
    })
    .await;
    let outcome = started.map_err(|elapsed| DriverError::from(io::Error::new(io::ErrorKind::TimedOut, elapsed))).flatten();
    let removed = discarded(docker, &helper).await;
    drop(removed.is_ok().then(|| DropGuard::dismiss(helper)));
    match (outcome, removed) {
        (Ok(value), Ok(())) => Ok(value),
        (Ok(_), Err(failure)) => Err(failure.into()),
        (Err(failure), removed) => {
            if let Err(source) = removed {
                tracing::error!(%source, "could not remove the PostgreSQL schema helper");
            }
            Err(failure)
        }
    }
}

fn discard_abandoned(docker: &Docker, id: String) {
    let report = |source: io::Error| tracing::error!(%source, "could not remove the PostgreSQL helper");
    match docker.reach() {
        Reach::Machine(_) => {
            if let Ok(runtime) = runtime::Handle::try_current() {
                let docker = docker.clone();
                drop(runtime.spawn(async move { discarded(&docker, &id).await.map_err(io::Error::other).unwrap_or_else(report) }));
            }
        }
        Reach::Socket(_) | Reach::Guest { .. } => {
            let outcome = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || runtime::Builder::new_current_thread().enable_all().build()?.block_on(async { discarded(docker, &id).await.map_err(io::Error::other) }))
                    .and_then(|thread| thread.join().map_err(|_| io::Error::other("PostgreSQL helper cleanup stopped")))
            });
            outcome.flatten().unwrap_or_else(report);
        }
    }
}

async fn wait_for_server(docker: &Docker, id: &str) -> Result<(), DriverError> {
    let cmd = ["pg_isready", "-h", "127.0.0.1", "-U", "postgres"].map(str::to_owned).into();
    let config = ExecConfig { cmd: Some(cmd), ..ExecConfig::default() };
    let mut delays = ExponentialBuilder::default().without_max_times().build();
    loop {
        match docker.output(id, config.clone()).await {
            Ok(_) => break Ok(()),
            Err(DockerError::Exited { status: 1 | 2, .. }) if let Some(delay) = delays.next() => time::sleep(delay).await,
            Err(failed) => break Err(failed.into()),
        }
    }
}
