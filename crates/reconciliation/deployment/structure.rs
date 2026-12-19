use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::PathBuf;

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use itertools::Itertools;
use nonempty_collections::NEVec;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use tokio::{runtime, time};
use zirbana_docker::{Docker, DockerError, Project, discarded, labels, network, written};
use zirbana_document::postgres::{EngineRole, PASSWORD, USER, engine_role};
use zirbana_document::{Generated, Name};
use zirbana_shares::postgres::{MAINTENANCE, SchemaPlan};
use zirbana_state::draw;

use crate::DriverError;
use crate::services::postgres;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Deserialize)]
struct Hazard {
    kind: String,
    path: String,
}

#[derive(Deserialize)]
struct Group {
    steps: Vec<Change>,
}

#[derive(Deserialize)]
struct Change {
    #[serde(rename = "type", default)]
    object: String,
    #[serde(default)]
    operation: String,
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct Plan {
    groups: Option<Vec<Group>>,
    hazards: Vec<Hazard>,
}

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
    fn environment(&self) -> Vec<String> {
        let options = self.options.iter().format_with(" ", |(name, value), out| out(&format_args!("-c {name}={value}")));
        vec![format!("PGPASSWORD={}", self.password.expose_secret()), format!("PGOPTIONS=-c client_encoding=UTF8 {options}")]
    }

    async fn namespaces(&self, docker: &Docker, helper: &str) -> Result<Namespaces, DriverError> {
        let bytes = self.psql(docker, helper, "-c", include_str!("namespaces.sql")).await?;
        zirbana_document::read(&bytes).map_err(|failure| io::Error::other(failure).into())
    }

    async fn psql(&self, docker: &Docker, helper: &str, mode: &str, text: &str) -> Result<Vec<u8>, DriverError> {
        let words = ["psql", "-XAt", "-v", "ON_ERROR_STOP=1", "-h", self.host, "-d", self.database, "-U", self.user, mode, text];
        let config = ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(self.environment()), ..ExecConfig::default() };
        Ok(docker.output(helper, config).await?)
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
    let secret = draw(Generated::Password, &mut UnwrapErr(SysRng));
    let actor = engine_role(database, EngineRole::Migrator);
    let target = Connection { host: instance.as_ref(), database, user: "postgres", password: administrator, options: MAINTENANCE };
    let shadow = Connection { host: "127.0.0.1", password: &secret, ..target };
    let settings = MAINTENANCE.iter().copied().filter(|(name, _)| !matches!(*name, "search_path" | "local_preload_libraries")).collect::<Vec<_>>();
    let definition = Connection { user: &actor, options: &settings, ..shadow };
    with_helper(docker, project, instance, Some((&secret, database)), async |helper| {
        let mut retry = time::interval(Duration::from_millis(250));
        loop {
            retry.tick().await;
            let cmd = ["pg_isready", "-h", shadow.host, "-U", shadow.user].map(str::to_owned).into();
            let ready = docker.output(helper, ExecConfig { cmd: Some(cmd), ..ExecConfig::default() }).await;
            match ready {
                Ok(_) => break,
                Err(DockerError::Exited { status: 1 | 2, .. }) => {}
                Err(failed) => return Err(failed.into()),
            }
        }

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
        let mut hazards = Vec::new();
        let mut removes = BTreeMap::<String, BTreeSet<String>>::new();
        for name in prior.names.union(&desired.names) {
            let words = [
                "pgschema",
                "plan",
                "--host",
                target.host,
                "--db",
                target.database,
                "--user",
                target.user,
                "--sslmode",
                "disable",
                "--schema",
                name,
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
            let env = target.environment().into_iter().chain([format!("PGSCHEMA_PLAN_PASSWORD={}", shadow.password.expose_secret())]).collect();
            let config = ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(env), ..ExecConfig::default() };
            let native = docker.output(helper, config).await?;
            let Plan { groups, hazards: risks } = zirbana_document::read(&native).map_err(io::Error::other)?;
            let mut changes = groups.into_iter().flatten().flat_map(|group| group.steps).peekable();
            if changes.peek().is_some() {
                let dependent_drops = changes.filter_map(|change| {
                    (matches!(change.operation.as_str(), "drop" | "recreate") && matches!(change.object.as_str(), "table" | "view" | "materialized_view" | "sequence")).then_some(change.path)
                });
                let column_drops = risks.iter().filter(|risk| risk.kind == "drop-column").map(|risk| risk.path.clone());
                removes.entry(name.clone()).or_default().extend(dependent_drops.chain(column_drops));
                hazards.extend(risks.into_iter().filter(|risk| !allow.contains(&risk.kind)));
                prepared.insert(name.clone(), SchemaPlan { schema: name.clone(), native });
            }
        }
        if !hazards.is_empty() {
            let detailed = hazards.iter().map(|Hazard { kind, path }| format!("{kind} at {path}")).join(", ");
            return Err(io::Error::other(format!("database {database} requires structure.allow for {detailed}")).into());
        }
        let desired = desired.edges.into_iter().collect::<BTreeSet<_>>();
        let prior = prior.edges.into_iter().collect::<BTreeSet<_>>();
        let mut edges = desired
            .difference(&prior)
            .filter(|edge| edge.through.is_none() && prepared.contains_key(&edge.dependent) && prepared.contains_key(&edge.prerequisite))
            .map(|edge| (&edge.dependent, &edge.prerequisite))
            .collect::<Vec<_>>();
        for edge in &prior {
            let Some(paths) = removes.get(&edge.prerequisite) else { continue };
            let object = paths.get(&edge.object);
            if let Some(name) = object.or_else(|| edge.column.as_ref().and_then(|column| paths.get(column))) {
                let retained = desired.iter().any(|wanted| {
                    edge.dependent == wanted.dependent
                        && match &edge.through {
                            Some(through) => wanted.through.is_none() && edge.view == wanted.view && through == &wanted.object,
                            None => edge.prerequisite == wanted.prerequisite && edge.object == wanted.object && (object.is_some() || edge.column == wanted.column),
                        }
                });
                if retained || !prepared.contains_key(&edge.dependent) {
                    return Err(io::Error::other(format!("database {database} cannot remove {name} while schema {} depends on it", edge.dependent)).into());
                }
                edges.push((&edge.prerequisite, &edge.dependent));
            }
        }
        let mut ordered = Vec::with_capacity(prepared.len());
        while !prepared.is_empty() {
            let next = prepared
                .keys()
                .find(|name| !edges.iter().any(|(dependent, prerequisite)| *dependent == *name && prepared.contains_key(*prerequisite)))
                .cloned()
                .ok_or_else(|| io::Error::other(format!("database {database} changes mutually dependent schemas: {}", prepared.keys().join(", "))))?;
            ordered.extend(prepared.remove(&next));
        }
        Ok(ordered)
    })
    .await
}

pub(crate) async fn apply(docker: &Docker, project: &Project, instance: &Name, database: &str, password: &SecretString, plans: &[SchemaPlan]) -> Result<(), DriverError> {
    if plans.is_empty() {
        return Ok(());
    }
    let role = engine_role(database, EngineRole::Migrator);
    let target = Connection { host: instance.as_ref(), database, user: &role, password, options: MAINTENANCE };
    with_helper(docker, project, instance, None, async |helper| {
        written(docker, helper, "/tmp/pgschema.toml", USER, CONFIG).await?;
        for SchemaPlan { schema, native } in plans {
            written(docker, helper, "/tmp/plan.json", USER, native).await?;
            let words =
                ["pgschema", "apply", "--host", target.host, "--db", target.database, "--user", target.user, "--sslmode", "disable", "--schema", schema, "--plan", "/tmp/plan.json", "--auto-approve"];
            let config = ExecConfig { cmd: Some(words.map(str::to_owned).into()), env: Some(target.environment()), ..ExecConfig::default() };
            docker.output(helper, config).await?;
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

async fn with_helper<T>(docker: &Docker, project: &Project, instance: &Name, scratch: Option<(&SecretString, &str)>, run: impl AsyncFnOnce(&str) -> Result<T, DriverError>) -> Result<T, DriverError> {
    let container = zirbana_docker::unit(project, instance, None).map_err(|refusal| zirbana_plan::PlanError::Refused(NEVec::new(refusal)))?;
    let target = docker.inspect_container(&container, None).await?;
    let image = target.image.ok_or_else(|| io::Error::other(format!("missing PostgreSQL image for {container}")))?;
    let mut command = vec!["sh".to_owned(), "-c".to_owned()];
    let env = scratch.map(|(password, database)| vec![format!("{PASSWORD}={}", password.expose_secret()), format!("POSTGRES_DB={database}")]);
    match scratch {
        Some(_) => {
            command.extend(["exec timeout --signal=TERM 300 docker-entrypoint.sh \"$@\"".to_owned(), "postgres".to_owned()]);
            command.extend(target.config.and_then(|config| config.cmd).ok_or_else(|| io::Error::other(format!("missing PostgreSQL server command for {container}")))?);
            command.extend(["-c".to_owned(), "listen_addresses=127.0.0.1".to_owned()]);
        }
        None => command.push("exec sleep 300".to_owned()),
    }
    let server = command.contains(&postgres::argument()).then_some(container);
    let body = ContainerCreateBody {
        image: Some(image),
        cmd: Some(command),
        working_dir: Some("/tmp".to_owned()),
        env,
        labels: Some(labels(&Project::Helper)),
        host_config: Some(HostConfig { network_mode: Some(network(project).name), auto_remove: Some(true), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let id = docker.create_container(None, body).await?.id;
    let mut helper = Helper { docker, id: Some(id.clone()) };
    let outcome = async {
        if let Some(primary) = server {
            let config = zirbana_docker::read(docker, &primary, postgres::CONFIG).await?.ok_or_else(|| io::Error::other(format!("missing PostgreSQL configuration for {primary}")))?;
            zirbana_docker::upload(docker, &id, &[postgres::upload(config), postgres::access()]).await?;
        }
        docker.start_container(&id, None).await?;
        run(&id).await
    }
    .await;
    let removed = discarded(docker, &id).await;
    if removed.is_ok() {
        helper.id = None;
    }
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

struct Helper<'host> {
    docker: &'host Docker,
    id: Option<String>,
}

impl Drop for Helper<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let docker = self.docker;
            let result = std::thread::scope(|scope| {
                std::thread::Builder::new()
                    .spawn_scoped(scope, move || {
                        let runtime = runtime::Builder::new_current_thread().enable_all().build()?;
                        runtime.block_on(async { discarded(docker, &id).await.map_err(io::Error::other) })
                    })
                    .and_then(|thread| thread.join().map_err(|_| io::Error::other("PostgreSQL schema helper cleanup stopped")))?
            });
            if let Err(source) = result {
                tracing::error!(%source, "could not remove the PostgreSQL schema helper");
            }
        }
    }
}
