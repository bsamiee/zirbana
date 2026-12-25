use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use bollard::query_parameters::InspectImageOptions;
use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use serde::{Deserialize, Serialize};
use sqlx::postgres::types::Oid;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::sleep;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError};

use super::containers::{SETTINGS_FILE, upload};
use super::helpers::{Disposable, Helper, Session, WORKING_DIRECTORY, draw, with_disposable};
use super::{Container, FILE_LIMIT};
use crate::backup::{Inventory, Snapshot, VerifiedRestore};
use crate::connection::{ADMINISTRATOR, execute, execute_formatted, identifier, literal};
use crate::errors::PostgresError;
use crate::replica::Replica;
use crate::server::{MAX_IDENTIFIER_LENGTH, Server};

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "postgres-snapshot";
const DATA: &str = "postgres-snapshot/data";
const MANIFEST: &str = "/tmp/postgres-snapshot/manifest.json";

const TARGET_SETTING: &str = "recovery.target";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
struct Manifest {
    bytes: u64,
    replica: Replica,
    inventory: Inventory,
}

#[derive(Clone, Copy)]
struct Recovery<'request> {
    target: &'request str,
    provisional: &'request str,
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
        let digests = docker.api().inspect_image(&id, None::<InspectImageOptions>).await.map_err(DockerError::from)?.repo_digests;
        let options = self.endpoints.options(database)?.options([("event_triggers", "off"), ("idle_in_transaction_session_timeout", "0")]);
        let capturing = self.with_client(async |helper| {
            let session = helper.administrator("127.0.0.1", database, self.endpoints.password);
            session.run("mkdir", &["-m", "700", DIRECTORY], None).await?;
            let captured = self.endpoints.opened(options, async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                let held = sqlx::query_scalar::<_, Json<Held>>(
                    "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(),
                        'system', (pg_control_system()).system_identifier, 'bytes', pg_database_size(current_database()))",
                );
                let Json(Held { identity, captured, system, bytes }) = held.fetch_one(&mut *transaction).await?;
                self.system.filter(|&expected| expected != system).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: system }))?;
                let settings = SETTINGS_FILE.stated(&mut transaction).await?;
                let replica = Replica::read(&mut transaction).await?;
                let (jobs, shared) = (format!("--jobs={}", self.concurrency), format!("SET TRANSACTION SNAPSHOT '{identity}';"));
                let arguments = ["--format=directory", &jobs, "--compress=zstd", "--no-sync", "--statistics", "--snapshot", &identity, "--file", DATA];
                let (inventory, dumped) = tokio::join!(session.inventory(&shared), session.run("pg_dump", &arguments, None));
                dumped?;
                let snapshot = Snapshot { database: database.to_owned(), captured, system, image: digests.into_iter().flatten().next().unwrap_or(id), settings };
                Ok((snapshot, Manifest { bytes, replica, inventory: inventory? }))
            });
            let (snapshot, manifest) = captured.await?;
            let content = serde_json::to_vec(&manifest).map_err(std::io::Error::from)?;
            docker.upload(helper.id, &[upload(MANIFEST, content)]).await?;
            docker.download_archive(helper.id, &format!("{WORKING_DIRECTORY}/{DIRECTORY}"), archive).await?;
            Ok(snapshot)
        });
        capturing.await
    }
}

impl Session<'_> {
    async fn inventory(self, snapshot: &str) -> Result<Inventory, PostgresError> {
        let query = format!("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n{snapshot}\nSET LOCAL search_path = '';\n{};\nCOMMIT;\n", include_str!("../backup/inventory.sql"));
        PostgresError::decode("psql", &self.psql(query.as_bytes(), &[]).await?)
    }
}

// --- [RECOVERY]

impl Server<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        let recovery = Recovery { target, provisional: &format!("recovering {target}") };
        let recovering = async |connection: &mut PgConnection| {
            recovery.reserve(&mut *connection).await?;
            let restoring = async |helper: Helper<'_>| {
                let manifest = helper.receive(archive).await?;
                let held = recovery.admit(&mut *connection, &manifest, self.container()?).await?;
                execute(&mut *connection, manifest.replica.create_roles(&held)).await?;
                let filled = self.fill(&mut *connection, helper, (recovery, &manifest)).await;
                let discarding = async {
                    recovery.discard(&mut *connection).await?;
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

    async fn fill(&self, connection: &mut PgConnection, helper: Helper<'_>, (Recovery { target, provisional }, manifest): (Recovery<'_>, &Manifest)) -> Result<VerifiedRestore, PostgresError> {
        let Replica { create, comment, .. } = &manifest.replica;
        execute_formatted(&mut *connection, sqlx::query_scalar("SELECT format($1, $2)").bind(create).bind(provisional)).await?;
        let filled = manifest.required_name().unwrap_or(provisional);
        let [created, held, named] = [provisional, filled, target].map(identifier);
        let renamed = manifest.required_name().map(|_| format!("ALTER DATABASE {created} RENAME TO {held}"));
        let marked = format!("ALTER DATABASE {held} SET \"{TARGET_SETTING}\" = {}", literal(target));
        execute(&mut *connection, renamed.into_iter().chain([marked]).join("; ")).await?;
        let verified = manifest.restore(helper.administrator("127.0.0.1", filled, self.endpoints.password), self.concurrency.get()).await?;
        let commented = comment.as_deref().map(|comment| format!("COMMENT ON DATABASE {named} IS {}", literal(comment)));
        let finished = [format!("ALTER DATABASE {held} RENAME TO {named}"), format!("ALTER DATABASE {named} RESET \"{TARGET_SETTING}\"")];
        self.rename(connection, &[filled], finished.into_iter().chain(commented).join("; ")).await.map(|()| verified)
    }

    pub async fn switch(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
        #[derive(Deserialize)]
        struct Held {
            databases: BTreeSet<String>,
            followers: Vec<String>,
        }
        let refused = |reason: String| PostgresError::refused(format_args!("database `{serving}`"), reason);
        let exchanging = async |connection: &mut PgConnection| {
            let held = sqlx::query_scalar::<_, Json<Held>>(
                "SELECT jsonb_build_object('databases', ARRAY(SELECT datname FROM pg_database WHERE datname = ANY($1)), 'followers', ARRAY(
                    SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $2
                    UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $2) ORDER BY 1))",
            );
            let Json(Held { databases, followers }) = held.bind([recovered, serving, retained]).bind(serving).fetch_one(&mut *connection).await?;
            (databases == BTreeSet::from([recovered, serving].map(str::to_owned)))
                .ok_or_else(|| refused(format!("needs `{recovered}` to exist and `{retained}` to be free, where the server holds {}", databases.iter().format(", "))))?;
            followers.is_empty().ok_or_else(|| refused(format!("still has {}, which would follow the retired database", followers.iter().format(", "))))?;
            let exchanged = format!("ALTER DATABASE {0} RENAME TO {1}; ALTER DATABASE {2} RENAME TO {0}", identifier(serving), identifier(retained), identifier(recovered));
            self.rename(connection, &[serving, recovered], exchanged).await
        };
        self.endpoints.with_session(self.endpoints.database, exchanging).await
    }

    async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
        let held = sqlx::query_as::<_, (Oid, String)>("SELECT oid, datname FROM pg_database WHERE datname = ANY($1)").bind(databases).fetch_all(&mut *connection).await?;
        let (oids, names) = held.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        let vacating = self.endpoints.with_session::<()>(self.endpoints.database, async |session| {
            loop {
                let ending = sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE (datid, datname) IN (SELECT * FROM unnest($1, $2::name[]))");
                ending.bind(&oids).bind(&names).execute(&mut *session).await?;
                sleep(Duration::from_millis(50)).await;
            }
        });
        let mut renaming = pin!(execute(connection, statement));
        tokio::select! {
            biased;
            renamed = &mut renaming => Ok(renamed?),
            Err(stopped) = vacating => renaming.await.map_err(|refused| PostgresError::independent(nev![refused.into(), stopped])),
        }
    }
}

impl Recovery<'_> {
    async fn reserve(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let Self { target, provisional } = self;
        let held = sqlx::query_as::<_, (bool, bool)>("SELECT NOT pg_try_advisory_lock(hashtextextended($1, 0)), EXISTS (SELECT FROM pg_database WHERE datname = $2)");
        let (is_recovering, exists) = held.bind(provisional).bind(target).fetch_one(&mut *connection).await?;
        self.accept([
            (provisional.len() > MAX_IDENTIFIER_LENGTH).then(|| "needs a shorter name".to_owned()),
            is_recovering.then(|| "is being recovered by another session".to_owned()),
            exists.then(|| "already exists".to_owned()),
        ])?;
        self.discard(connection).await
    }

    async fn admit(self, connection: &mut PgConnection, manifest: &Manifest, container: Container<'_>) -> Result<BTreeSet<String>, PostgresError> {
        #[derive(Deserialize)]
        struct Held {
            is_taken: bool,
            roles: BTreeMap<String, Option<String>>,
            wal: u64,
        }
        let recorded = &manifest.replica.roles;
        let held = sqlx::query_scalar::<_, Json<Held>>(
            "SELECT jsonb_build_object('is_taken', EXISTS (SELECT FROM pg_database WHERE datname = $1), 'wal', pg_size_bytes(current_setting('max_wal_size')),
                'roles', (SELECT coalesce(jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')), '{}') FROM pg_roles WHERE rolname = ANY($2)))",
        );
        let Json(Held { is_taken, roles, wal }) = held.bind(manifest.required_name()).bind(recorded.keys().collect_vec()).fetch_one(connection).await?;
        let foreign = roles.iter().filter(|(name, comment)| recorded.get(*name).is_some_and(|role| role.comment != **comment)).map(|(name, _)| name).join(", ");
        let needed = manifest.bytes.saturating_add(wal);
        self.accept([
            manifest.required_name().filter(|_| is_taken).map(|name| format!("needs the name `{name}` while it is restored, which another database holds")),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            container.free_bytes().await?.filter(|&free| free < needed).map(|free| format!("needs {} free, where the server has {}", ByteSize(needed), ByteSize(free))),
        ])?;
        Ok(roles.into_keys().collect())
    }

    fn accept(self, refusals: [Option<String>; 3]) -> Result<(), PostgresError> {
        let refusals = refusals.into_iter().flatten().join(", ");
        refusals.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{}`", self.target), refusals))
    }

    async fn discard(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let left = sqlx::query_scalar::<_, String>(
            "SELECT datname FROM pg_database d WHERE datname = $1 OR EXISTS (SELECT FROM pg_db_role_setting WHERE setdatabase = d.oid AND setrole = 0 AND $2 = ANY(setconfig))",
        );
        for database in left.bind(self.provisional).bind(format!("{TARGET_SETTING}={}", self.target)).fetch_all(&mut *connection).await? {
            execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(&database))).await?;
        }
        Ok(())
    }
}

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, snapshot: &Snapshot, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    const JOBS: usize = 4;
    let password = draw();
    let server = Disposable { image: image.to_owned(), network: "none".to_owned(), password: &password, settings: &snapshot.settings, in_memory: false };
    with_disposable(docker, namespace, server, async |helper| {
        let manifest = helper.receive(archive).await?;
        let administrator = helper.administrator("127.0.0.1", ADMINISTRATOR, &password);
        let restored = manifest.restore(manifest.replica.create(administrator, &snapshot.database, &BTreeSet::new()).await?, JOBS).await?;
        let (database, jobs) = (identifier(&snapshot.database), format!("--jobs={JOBS}"));
        administrator.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await?;
        Ok(restored)
    })
    .await
}

impl Helper<'_> {
    async fn receive(self, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<Manifest, PostgresError> {
        self.docker.upload_archive(self.id, WORKING_DIRECTORY, archive).await?;
        let manifest = self.docker.read_file(self.id, MANIFEST, FILE_LIMIT).await?.ok_or_else(|| PostgresError::refused("archive", "holds no manifest"))?;
        PostgresError::decode("archive manifest", &manifest)
    }
}

impl Manifest {
    fn required_name(&self) -> Option<&'static str> { self.inventory.extensions.contains_key("pg_cron").then_some("contrib_regression") }

    async fn restore(&self, session: Session<'_>, jobs: usize) -> Result<VerifiedRestore, PostgresError> {
        session.psql(self.replica.prepare.join(";\n").as_bytes(), &[]).await?;
        let listed = String::from_utf8_lossy_owned(session.run("pg_restore", &["--list", DATA], None).await?);
        let entries = listed.lines().filter_map(|entry| Some((entry, entry.splitn(4, ' ').collect_array::<4>()?)));
        let missing = entries.filter(|(_, [_, catalog, oid, _])| *catalog != "2615" || !oid.parse::<u32>().is_ok_and(|oid| self.replica.schemas.contains(&oid)));
        let (views, objects) = missing.partition::<Vec<_>, _>(|(_, [.., object])| object.starts_with("MATERIALIZED VIEW DATA "));
        let jobs = format!("--jobs={jobs}");
        let load = async |selected: Vec<(&str, [&str; 4])>, on_error: &[&str]| {
            let arguments = [&["--dbname=", "--use-list=/dev/stdin", &jobs, "--no-subscriptions", "--no-tablespaces", "--statistics", DATA], on_error].concat();
            session.run("pg_restore", &arguments, Some(selected.iter().map(|(entry, _)| entry).join("\n").as_bytes())).await
        };
        load(objects, &["--exit-on-error"]).await?;
        match load(views, &[]).await {
            Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => {}
            refreshed => drop(refreshed?),
        }
        self.inventory.verify(&session.inventory("").await?)
    }
}
