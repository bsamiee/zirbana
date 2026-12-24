use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ExecConfig};
use futures::future::OptionFuture;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use secrecy::SecretString;
use zirbana_docker::containers::files::File;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project};
use zirbana_registry::PinnedImage;

use self::containers::{CONFIG, LIMITS, READY, SETTINGS_FILE, USER};
use self::helpers::query;
use crate::configuration::{SettingChanges, memory_settings};
use crate::connection::Endpoints;
use crate::databases::{ChangeTarget, DatabaseChange, DatabaseRefusal, ServerPlan, ServerSpec, failures};
use crate::errors::PostgresError;
use crate::pgbouncer;
use crate::schema::Comparison;
use crate::server::LiveState;
use crate::statistics::ServerSample;

// --- [MODULES] -------------------------------------------------------------------------

mod backup;
mod containers;
mod fixtures;
mod helpers;
mod schema;

pub use self::backup::rehearse;
pub use self::containers::{POOLER_PORT, SERVER_PORT, readiness};
pub use self::fixtures::{Fixture, FixtureDatabase, Isolation};

// --- [VALUES] --------------------------------------------------------------------------

const FILE_LIMIT: usize = 16 << 20;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ports {
    pub server: NonZero<u16>,
    pub pooler: NonZero<u16>,
}

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub docker: &'server Docker,
    pub project: &'server Project,
    pub name: &'server str,
    pub ports: Ports,
    pub password: &'server SecretString,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str] = &[],
    pub system: Option<u64> = None,
    pub concurrency: NonZero<usize>,
}

#[derive(Debug, Clone, Copy)]
pub struct Configuration<'server> {
    pub image: &'server PinnedImage,
    pub settings: &'server BTreeMap<String, String> = const { &BTreeMap::new() },
    pub memory: Option<NonZero<u64>> = None,
}

impl Configuration<'_> {
    fn planned(&self) -> Option<u64> { self.memory.map(|bytes| (bytes.ilog2().saturating_sub(3), bytes.get())).map(|(step, bytes)| bytes >> step << step) }

    #[must_use]
    pub fn parameters(&self) -> BTreeMap<String, String> {
        let planned = self.planned().map(memory_settings).into_iter().flatten().map(|(name, value)| (name.to_owned(), value));
        planned.chain(self.settings.iter().map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))).collect()
    }
}

#[derive(Debug)]
pub enum Pending {
    Restart { container: String },
    Reload(Reload),
}

#[derive(Debug)]
pub struct Reload {
    name: String,
    id: String,
    contents: Vec<u8>,
    ports: Ports,
    password: SecretString,
    reconnects: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
pub struct Identity {
    pub system: u64,
    pub oid: u32,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONTAINERS]

impl Server<'_> {
    #[must_use]
    pub fn containers(&self, configuration: &Configuration<'_>) -> NEVec<ContainerSpec> { containers::specs((self.project, self.name, self.password), configuration, Some(self.ports)) }

    fn container(&self) -> String { self.project.container_name(self.name) }

    pub async fn run(&self, configuration: &Configuration<'_>) -> Result<(), PostgresError> {
        self.docker.recover_replacements(self.project, None).await?;
        let mut observed = self.docker.observe_project(self.project, self.concurrency).await?;
        observed.retain_others = true;
        let containers = self.containers(configuration);
        let reload = match self.pending(containers.first(), configuration, &observed).await? {
            Some(Pending::Restart { container }) => {
                observed.pending_restart.insert(container);
                None
            }
            Some(Pending::Reload(reload)) => Some(reload),
            None => None,
        };
        let plan = Plan::new(self.project, &[], &[containers], &observed)?;
        let images = plan.images([configuration.image]).map_err(DockerError::from)?;
        self.docker.apply_plan(self.project, plan, images, &BTreeSet::new(), self.concurrency).await?;
        OptionFuture::from(reload.map(|reload| reload.apply(self.docker))).await.transpose().map(drop)
    }

    pub async fn stop(&self) -> Result<(), PostgresError> {
        let pooler = self.docker.stop(&containers::pooler(self.project, self.name)).await;
        PostgresError::cleaned(self.docker.stop(&self.container()).await.map_err(PostgresError::from), pooler.map_err(PostgresError::from))
    }
}

// --- [SETTINGS]

impl Server<'_> {
    pub async fn setting_changes(&self, configuration: &Configuration<'_>) -> Result<SettingChanges, PostgresError> {
        let desired = configuration.parameters();
        self.administer(async |server| server.endpoints.with_session(server.endpoints.database, async |connection| SETTINGS_FILE.plan(connection, &desired, self.system).await).await).await
    }

    pub async fn pending(&self, spec: &ContainerSpec, configuration: &Configuration<'_>, observed: &Observation) -> Result<Option<Pending>, PostgresError> {
        let live = |held: &&ContainerInspectResponse| name_of(held) == Some(&spec.name) && is_running(held) && self.project.owns(labels(held));
        let held = observed.containers.iter().find(live).filter(|held| self.system.is_some() || spec.differences(held).is_ok_and(|differences| differences.is_empty()));
        let Some(held) = held else { return Ok(None) };
        let id = id_of(held)?.to_owned();
        let changes = self.setting_changes(configuration).await?;
        if !changes.restart.is_empty() {
            return Ok(Some(Pending::Restart { container: id }));
        }
        Ok((!changes.loaded || !changes.reload.is_empty()).then(|| {
            Pending::Reload(Reload {
                name: spec.name.clone(),
                id,
                contents: SETTINGS_FILE.render(containers::INHERITED, &configuration.parameters()),
                ports: self.ports,
                password: self.password.clone(),
                reconnects: !changes.reconnect.is_empty(),
            })
        }))
    }
}

impl Reload {
    pub async fn apply(self, docker: &Docker) -> Result<(), PostgresError> {
        let missing = |what: &str| DockerError::Missing { subject: format!("{what} of container {}", self.name) };
        let current = docker.container(&self.name).await?.and_then(|active| active.id).ok_or_else(|| missing("ID"))?;
        let previous = docker.read_file(&current, CONFIG, FILE_LIMIT).await?.ok_or_else(|| missing(CONFIG))?;
        if current != self.id {
            return self.reconnect(docker).await;
        }
        let load = async |contents: &[u8]| {
            docker.replace_file(&current, File { path: CONFIG, uid: USER, gid: USER, content: contents, .. }).await?;
            self.session(docker, async |connection| SETTINGS_FILE.reload(connection, READY).await).await
        };
        let applied = async {
            load(&self.contents).await?;
            self.reconnect(docker).await
        };
        match applied.await {
            Err(source) if previous != self.contents => PostgresError::cleaned(Err(source), load(&previous).await),
            settled => settled,
        }
    }

    async fn session<T>(&self, docker: &Docker, run: impl AsyncFnOnce(&mut sqlx::PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = docker.with_loopback(self.ports.server, async |server| {
            let endpoints = Endpoints { server, password: &self.password, .. };
            Ok::<_, DockerError>(endpoints.with_session(endpoints.database, run).await)
        });
        session.await?
    }

    async fn reconnect(&self, docker: &Docker) -> Result<(), PostgresError> {
        let draining =
            self.reconnects.then(|| docker.with_loopback(self.ports.pooler, async |pooler| Ok::<_, DockerError>(pgbouncer::reconnect(pooler, &self.password, None, pgbouncer::DRAIN).await)));
        OptionFuture::from(draining).await.transpose()?.transpose().map(drop)
    }
}

// --- [ADMINISTRATION]

impl Server<'_> {
    pub async fn administer<T, E: From<PostgresError>>(&self, run: impl AsyncFnOnce(crate::Server<'_>) -> Result<T, E>) -> Result<T, E> {
        let Self { docker, ports, password, owner, reserved_schemas, concurrency, .. } = *self;
        let connected = docker.with_loopback(ports.server, async |server| {
            let administered = async |pooler| {
                let endpoints = Endpoints { server, pooler: Some(pooler), password, .. };
                Ok::<_, DockerError>(run(crate::Server { endpoints, owner, reserved_schemas, concurrency, .. }).await)
            };
            docker.with_loopback(ports.pooler, administered).await
        });
        connected.await.map_err(PostgresError::from)?
    }

    pub async fn observe(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<LiveState, NEVec<PostgresError>> {
        let measured = async |container: String, command: &str| {
            let config = ExecConfig { cmd: Some(["sh", "-c", command].map(str::to_owned).into()), ..ExecConfig::default() };
            Ok::<_, PostgresError>(String::from_utf8_lossy(&self.docker.output(&container, config).await?).trim().parse::<u64>().ok())
        };
        let (open_files, free_bytes) =
            tokio::join!(measured(containers::pooler(self.project, self.name), "ulimit -Hn"), measured(self.container(), r#"set -- $(stat -f -c '%a %S' "$PGDATA"); echo $(($1 * $2))"#),);
        let (open_files, free_bytes) = (open_files?.unwrap_or(u64::MAX), free_bytes?);
        let live = self.administer(async |server| server.observe(spec, credentials).await).await?;
        Ok(LiveState { open_files: Some(open_files), free_bytes, ..live })
    }

    pub async fn plan(&self, spec: &ServerSpec<'_>, observed: &LiveState) -> Result<(ServerPlan, BTreeMap<String, PostgresError>), NEVec<DatabaseRefusal>> {
        let mut planned = spec.plan(observed, self.concurrency)?;
        let changing = planned
            .changes
            .iter()
            .filter_map(|change| match change {
                DatabaseChange::GrantPrivileges { database, .. }
                | DatabaseChange::AlterOwner { database, .. }
                | DatabaseChange::UpdateExtensions { database, .. }
                | DatabaseChange::Configure { database, .. } => Some(database.clone()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let comparing = stream::iter(core::mem::take(&mut planned.changes)).map(|change| self.compared(observed, &changing, change)).buffered(self.concurrency.get()).collect::<Vec<_>>();
        let (changes, failures): (Vec<_>, Vec<_>) = comparing.await.into_iter().partition_result();
        let failures = failures.into_iter().map(|failure| *failure).collect::<BTreeMap<_, _>>();
        let planned = ServerPlan { changes: changes.into_iter().flatten().collect(), ..planned };
        Ok((planned.without(spec, |database| failures.contains_key(database)), failures))
    }

    async fn compared(&self, observed: &LiveState, changing: &BTreeSet<String>, change: DatabaseChange) -> Result<Option<DatabaseChange>, Box<(String, PostgresError)>> {
        let DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest, lock_timeout } = change else { return Ok(Some(change)) };
        let Some(found) = observed.databases.get(&database).filter(|_| !changing.contains(&database)) else {
            return Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Deferred { files, allowed_hazards }, digest, lock_timeout }));
        };
        match Box::pin(self.schema_changes((&database, &roles.owner), &files, &allowed_hazards)).await {
            Ok(changes) if changes.is_empty() && found.schema.digest() == Some(&digest) => Ok(None),
            Ok(changes) => Ok(Some(DatabaseChange::ApplySchema { database, roles, schema: Comparison::Planned(changes), digest, lock_timeout })),
            Err(source) => Err(Box::new((database, source))),
        }
    }

    pub async fn apply<'credentials, E: From<PostgresError>>(
        &self,
        plan: &ServerPlan,
        credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync),
        before_schemas: impl AsyncFnOnce(&crate::Server<'_>, &(dyn Fn(ChangeTarget<'_>) -> bool + Sync)) -> Vec<E>,
    ) -> (BTreeSet<String>, Vec<E>) {
        let applied = self.administer(async |server| {
            let applied = server.apply(&plan.changes, credential).await;
            let is_ready = |target: ChangeTarget<'_>| applied.get(&target).is_none_or(|outcome| outcome.failure.is_none());
            let mut failed = before_schemas(&server, &is_ready).await;
            let schemas = plan.changes.iter().filter(|change| matches!(change, DatabaseChange::ApplySchema { .. }) && is_ready(change.target()));
            let schemas = stream::iter(schemas).map(|change| self.apply_schema(&server, change, credential)).buffered(self.concurrency.get()).collect::<Vec<_>>().await;
            let pooled = OptionFuture::from(plan.pooler_limits.as_ref().map(async |limits| {
                let (path, content) = (LIMITS, limits.to_string().into_bytes());
                self.docker.replace_file(&containers::pooler(self.project, self.name), File { path, uid: USER, gid: USER, content: &content, .. }).await?;
                OptionFuture::from(server.endpoints.pooler.map(|port| pgbouncer::reload(port, self.password, limits))).await.transpose().map(drop)
            }))
            .await;
            let created = applied.values().flat_map(|outcome| &outcome.completed).filter_map(|change| match change {
                DatabaseChange::CreateDatabase { database, .. } => Some(database.clone()),
                _ => None,
            });
            let created = created.collect();
            failed.extend(failures(applied).chain(schemas.into_iter().chain(pooled).filter_map(Result::err)).map(E::from));
            Ok::<_, PostgresError>((created, failed))
        });
        applied.await.unwrap_or_else(|error| (BTreeSet::new(), vec![error.into()]))
    }

    pub async fn reconcile(&self, spec: &ServerSpec<'_>, credentials: &BTreeMap<String, &SecretString>) -> Result<BTreeSet<String>, PostgresError> {
        let observed = self.observe(spec, credentials).await.map_err(PostgresError::independent)?;
        let planned = self.plan(spec, &observed).await;
        let (plan, refused) = planned.map_err(|refusals| PostgresError::independent(refusals.into_nonempty_iter().map(PostgresError::from).collect()))?;
        let (created, failed) = self.apply(&plan, &|role| credentials.get(role).copied(), async |_, _| Vec::<PostgresError>::new()).await;
        NEVec::try_from_vec(refused.into_values().chain(failed).collect()).map_or(Ok(created), |failures| Err(PostgresError::independent(failures)))
    }
}

// --- [OBSERVATION]

pub async fn sample(docker: &Docker, container: &str) -> Result<ServerSample, PostgresError> { ServerSample::from_json(&query(docker, container, "postgres", ServerSample::QUERY).await?) }

pub async fn identity(docker: &Docker, container: &str, database: &str) -> Result<Identity, PostgresError> {
    let answer =
        query(docker, container, database, "SELECT json_build_object('system', (pg_control_system()).system_identifier, 'oid', oid::bigint) FROM pg_database WHERE datname = current_database()");
    PostgresError::decode("psql", &answer.await?)
}
