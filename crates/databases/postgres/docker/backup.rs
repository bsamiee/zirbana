use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use futures::future::{join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::sleep;
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError};

use super::Container;
use super::containers::upload;
use super::programs::{Disposable, Session, WORKING_DIRECTORY};
use crate::backup::{Inventory, Snapshot, VerifiedRestore};
use crate::configuration;
use crate::connection::{Server, execute, execute_formatted, identifier, literal};
use crate::errors::PostgresError;
use crate::installation::MAX_IDENTIFIER_LENGTH;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/tmp/postgres-snapshot";
const MANIFEST: &str = "/tmp/postgres-snapshot/manifest.json";

const CRON_DATABASE: &str = "contrib_regression";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
struct Manifest {
    bytes: u64,
    replica: Replica,
    inventory: Inventory,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Replica {
    pub(super) roles: BTreeMap<String, Role>,
    pub(super) create: String,
    pub(super) prepare: Vec<String>,
    comment: Option<String>,
    schemas: Vec<u32>,
    access: Vec<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Role {
    comment: Option<String>,
    create: String,
    finish: Vec<String>,
}

impl Replica {
    pub(super) async fn read(connection: &mut PgConnection) -> Result<Self, PostgresError> {
        let Json(replica) = sqlx::query_scalar(include_str!("../backup/replica.sql")).fetch_one(connection).await?;
        Ok(replica)
    }

    pub(super) fn create_roles(&self, held: &BTreeSet<String>) -> String {
        let missing = self.roles.iter().filter(|(name, _)| !held.contains(*name)).map(|(_, role)| role);
        missing.clone().map(|role| &role.create).chain(missing.flat_map(|role| &role.finish)).map(|statement| format!("{statement};\n")).join("")
    }

    pub(super) async fn create<'session>(&self, administrator: Session<'session>, target: &'session str, held: &BTreeSet<String>) -> Result<Session<'session>, PostgresError> {
        let created = format!("{}SELECT format({}, :'target') \\gexec\n", self.create_roles(held), literal(&self.create));
        administrator.psql(created.as_bytes(), &["-v", &format!("target={target}")]).await?;
        Ok(Session { database: target, ..administrator })
    }

    pub(super) fn preparation(&self) -> String { self.prepare.iter().chain(&self.access).join(";\n") }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl Server<'_> {
    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        #[derive(Deserialize)]
        struct Held {
            identity: String,
            captured: Timestamp,
            system: u64,
            bytes: u64,
        }
        let container = self.container()?;
        let docker = container.docker;
        let id = container.image().await?;
        let digests = docker.image(&id, None).await?.ok_or_else(|| DockerError::Missing { subject: format!("image {id}") })?.digests;
        let options = self.endpoints.options(database)?.options([("event_triggers", "off"), ("idle_in_transaction_session_timeout", "0"), ("search_path", "")]);
        let capturing = self.with_client(async |administrator| {
            let session = Session { database, ..administrator };
            let captured = self.endpoints.opened(options, async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                let held = sqlx::query_scalar::<_, Json<Held>>(
                    "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(),
                        'system', (pg_control_system()).system_identifier, 'bytes', pg_database_size(current_database()))",
                );
                let Json(Held { identity, captured, system, bytes }) = held.fetch_one(&mut *transaction).await?;
                self.system.filter(|&expected| expected != system).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: system }))?;
                let settings = configuration::stated(&mut transaction).await?;
                let replica = Replica::read(&mut transaction).await?;
                let Json(inventory) = sqlx::query_scalar::<_, Json<Inventory>>(include_str!("../backup/inventory.sql")).fetch_one(&mut *transaction).await?;
                let (jobs, shared) = (format!("--jobs={}", self.concurrency), format!("SET TRANSACTION SNAPSHOT {}", literal(&identity)));
                let arguments = ["--format=directory", &jobs, "--compress=zstd", "--no-sync", "--statistics", "--snapshot", &identity, "--file", DIRECTORY];
                let (relations, dumped) = tokio::join!(session.count_rows(1, &shared), session.run("pg_dump", &arguments, None));
                dumped?;
                let snapshot = Snapshot { database: database.to_owned(), captured, system, image: digests.into_iter().next().unwrap_or(id), settings };
                Ok((snapshot, Manifest { bytes, replica, inventory: Inventory { relations: relations?, ..inventory } }))
            });
            let (snapshot, manifest) = captured.await?;
            let content = serde_json::to_vec(&manifest).map_err(std::io::Error::from)?;
            docker.upload(session.container, &[upload(MANIFEST, content)]).await?;
            docker.download_archive(session.container, DIRECTORY, archive).await?;
            Ok(snapshot)
        });
        capturing.await
    }
}

impl Session<'_> {
    async fn count_rows(self, sessions: usize, snapshot: &str) -> Result<BTreeMap<String, u64>, PostgresError> {
        let counting = (0..sessions).map(async |session| {
            let variables = format!("\\set sessions {sessions}\n\\set session {session}\n\\set snapshot {}\n", literal(snapshot));
            self.read_lines::<Vec<(String, u64)>>(&[variables.as_bytes(), include_bytes!("../backup/relations.sql")].concat()).await
        });
        let counted = join_all(counting).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(counted.into_iter().flatten().flatten().into_grouping_map().sum().into_iter().collect())
    }
}

// --- [RECOVERY]

impl Server<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        let container = self.container()?;
        let provisional = format!("recovering {target}");
        let recovering = async |connection: &mut PgConnection| {
            let reserving = sqlx::query_as::<_, (bool, bool)>("SELECT NOT pg_try_advisory_lock(hashtextextended($1, 0)), EXISTS (SELECT FROM pg_database WHERE datname = $2)");
            let (is_recovering, exists) = reserving.bind(&provisional).bind(target).fetch_one(&mut *connection).await?;
            let refusals = [
                (provisional.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a shorter name, at most {} bytes", MAX_IDENTIFIER_LENGTH + target.len() - provisional.len())),
                is_recovering.then(|| "is being recovered by another session".to_owned()),
                exists.then(|| "already exists".to_owned()),
            ];
            accept(target, refusals)?;
            discard(&mut *connection, &provisional).await?;
            let restoring = async |administrator: Session<'_>| {
                let manifest = administrator.receive(&container.project.namespace, archive).await?;
                let held = manifest.admit(&mut *connection, target, container).await?;
                execute(&mut *connection, manifest.replica.create_roles(&held)).await?;
                let filled = self.fill(&mut *connection, administrator, &manifest, target, &provisional).await;
                let discarding = async {
                    discard(&mut *connection, &provisional).await?;
                    let created = manifest.replica.roles.keys().filter(|name| !held.contains(*name)).map(|name| format!("DROP ROLE {}", identifier(name)));
                    Ok(execute(&mut *connection, created.collect_vec().join("; ")).await?)
                };
                match filled {
                    Err(source) => PostgresError::cleaned(Err(source), discarding.await),
                    verified => verified,
                }
            };
            self.with_client(restoring).await
        };
        self.endpoints.with_session(self.endpoints.database, recovering).await
    }

    async fn fill(&self, connection: &mut PgConnection, administrator: Session<'_>, manifest: &Manifest, target: &str, provisional: &str) -> Result<VerifiedRestore, PostgresError> {
        let Replica { create, comment, .. } = &manifest.replica;
        execute_formatted(&mut *connection, sqlx::query_scalar("SELECT format($1, $2)").bind(create).bind(provisional)).await?;
        let filled = manifest.required_name().unwrap_or(provisional);
        let [created, held, named] = [provisional, filled, target].map(identifier);
        let marked = manifest.required_name().map_or_default(|_| format!("COMMENT ON DATABASE {created} IS {}; ALTER DATABASE {created} RENAME TO {held}", literal(provisional)));
        execute(&mut *connection, marked).await?;
        let verified = manifest.restore(Session { database: filled, ..administrator }, self.concurrency.get()).await?;
        let comment = comment.as_deref().map_or_else(|| "NULL".to_owned(), literal);
        self.rename(connection, &[filled], format!("ALTER DATABASE {held} RENAME TO {named}; COMMENT ON DATABASE {named} IS {comment}")).await.map(|()| verified)
    }

    pub async fn switch(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
        let exchanging = async |connection: &mut PgConnection| {
            let held = sqlx::query_as::<_, (Vec<String>, Vec<String>)>(
                "SELECT ARRAY(SELECT datname::text FROM pg_database WHERE datname = ANY($1) ORDER BY datname), ARRAY(
                    SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $2
                    UNION ALL SELECT 'prepared transaction ' || gid FROM pg_prepared_xacts WHERE database = $2
                    UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $2) ORDER BY 1)",
            );
            let (databases, attached) = held.bind([recovered, serving, retained]).bind(serving).fetch_one(&mut *connection).await?;
            let refusals = [
                (!databases.iter().eq([recovered, serving].iter().sorted()))
                    .then(|| format!("needs `{recovered}` to exist and `{retained}` to be free, where the server holds {}", databases.iter().format(", "))),
                (retained.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a name of at most {MAX_IDENTIFIER_LENGTH} bytes in place of `{retained}`")),
                (!attached.is_empty()).then(|| format!("still has {}, which would stay with the retired database", attached.iter().format(", "))),
            ];
            accept(serving, refusals)?;
            let exchanged = format!("ALTER DATABASE {0} RENAME TO {1}; ALTER DATABASE {2} RENAME TO {0}", identifier(serving), identifier(retained), identifier(recovered));
            self.rename(connection, &[serving, recovered], exchanged).await
        };
        self.endpoints.with_session(self.endpoints.database, exchanging).await
    }

    async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
        let named = sqlx::query_scalar::<_, Vec<String>>("SELECT ARRAY(SELECT concat_ws(' ', oid, datname) FROM pg_database WHERE datname = ANY($1))");
        let former = named.bind(databases).fetch_one(&mut *connection).await?;
        let renaming = async |session: &mut PgConnection| {
            let ending = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE concat_ws(' ', datid, datname) = ANY($1) AND backend_type IS DISTINCT FROM 'autovacuum worker'";
            let vacating = async {
                loop {
                    match sqlx::query(ending).bind(&former).execute(&mut *session).await {
                        Ok(_) => sleep(Duration::from_millis(50)).await,
                        Err(stopped) => break PostgresError::from(stopped),
                    }
                }
            };
            let mut renamed = pin!(execute(connection, statement));
            tokio::select! {
                biased;
                outcome = &mut renamed => Ok(outcome?),
                stopped = vacating => renamed.await.map_err(|refused| PostgresError::independent(nev![refused.into(), stopped])),
            }
        };
        self.endpoints.with_session(self.endpoints.database, renaming).await
    }
}

fn accept(database: &str, refusals: [Option<String>; 3]) -> Result<(), PostgresError> {
    let refusals = refusals.into_iter().flatten().join(", ");
    refusals.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), refusals))
}

async fn discard(connection: &mut PgConnection, provisional: &str) -> Result<(), sqlx::Error> {
    let left = "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE datname = $1 OR datname = $2 AND shobj_description(oid, 'pg_database') = $1";
    execute_formatted(connection, sqlx::query_scalar(left).bind(provisional).bind(CRON_DATABASE)).await
}

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, snapshot: &Snapshot, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    const JOBS: usize = 4;
    let rehearsing = async |administrator: Session<'_>| {
        let manifest = administrator.receive(namespace, archive).await?;
        let restored = manifest.restore(manifest.replica.create(administrator, &snapshot.database, &BTreeSet::new()).await?, JOBS).await?;
        let (database, jobs) = (identifier(&snapshot.database), format!("--jobs={JOBS}"));
        administrator.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await?;
        Ok(restored)
    };
    Disposable { image, settings: &snapshot.settings, in_memory: false }.with_server(docker, namespace, rehearsing).await
}

impl Session<'_> {
    async fn receive(self, namespace: &Namespace, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<Manifest, PostgresError> {
        self.docker.upload_archive(self.container, WORKING_DIRECTORY, archive).await?;
        let manifest = self.docker.read_file(namespace, self.container, MANIFEST, Limits { bytes: usize::MAX, .. }).await?.ok_or_else(|| PostgresError::refused("archive", "holds no manifest"))?;
        PostgresError::decode("archive manifest", &manifest)
    }
}

impl Manifest {
    fn required_name(&self) -> Option<&'static str> { self.inventory.extensions.contains_key("pg_cron").then_some(CRON_DATABASE) }

    async fn admit(&self, connection: &mut PgConnection, target: &str, container: Container<'_>) -> Result<BTreeSet<String>, PostgresError> {
        let held = sqlx::query_as::<_, (Option<String>, Json<BTreeMap<String, Option<String>>>, i64)>(
            "SELECT (SELECT coalesce('`' || shobj_description(oid, 'pg_database') || '`', 'another owner') FROM pg_database WHERE datname = $1),
                (SELECT coalesce(jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')), '{}') FROM pg_roles WHERE rolname = ANY($2)),
                pg_size_bytes(current_setting('max_wal_size'))",
        );
        let recorded = &self.replica.roles;
        let (held, free) = join(held.bind(self.required_name()).bind(recorded.keys().collect_vec()).fetch_one(connection), container.free_bytes()).await;
        let ((holder, Json(roles), wal), free) = (held?, free?);
        let foreign = roles.iter().filter(|(name, comment)| recorded.get(*name).is_some_and(|role| role.comment != **comment)).map(|(name, _)| name).join(", ");
        let needed = self.bytes.saturating_add(wal.cast_unsigned());
        let refusals = [
            holder.map(|holder| format!("needs the name `{CRON_DATABASE}` while it is restored, which {holder} holds")),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            free.filter(|&free| free < needed).map(|free| format!("needs {} free, where the server has {}", ByteSize(needed), ByteSize(free))),
        ];
        accept(target, refusals)?;
        Ok(roles.into_keys().collect())
    }

    async fn restore(&self, session: Session<'_>, jobs: usize) -> Result<VerifiedRestore, PostgresError> {
        session.psql(self.replica.preparation().as_bytes(), &[]).await?;
        let listed = String::from_utf8_lossy_owned(session.run("pg_restore", &["--list", DIRECTORY], None).await?);
        let is_missing = |entry: &&str| !self.replica.schemas.iter().any(|oid| entry.contains(&format!("; 2615 {oid} SCHEMA ")));
        let is_view = |entry: &&str| entry.splitn(4, ' ').nth(3).is_some_and(|object| object.starts_with("MATERIALIZED VIEW DATA "));
        let (views, objects) = listed.lines().filter(is_missing).partition::<Vec<_>, _>(is_view);
        let parallel = format!("--jobs={jobs}");
        let load = async |entries: Vec<&str>, on_error: &[&str]| {
            let arguments = [&["--dbname=", "--use-list=/dev/stdin", &parallel, "--no-subscriptions", "--no-tablespaces", "--statistics", DIRECTORY], on_error].concat();
            session.run("pg_restore", &arguments, Some(entries.join("\n").as_bytes())).await
        };
        load(objects, &["--exit-on-error"]).await?;
        match load(views, &[]).await {
            Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => {}
            refreshed => drop(refreshed?),
        }
        let query = concat!("SET search_path = '';\n", include_str!("../backup/inventory.sql"));
        let (catalog, relations) = join(session.read::<Inventory>(query.as_bytes()), session.count_rows(jobs, "")).await;
        self.inventory.verify(&Inventory { relations: relations?, ..catalog? })
    }
}
