use std::collections::{BTreeMap, BTreeSet};

use bollard::query_parameters::InspectImageOptions;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sqlx::types::Json;
use sqlx::Connection;
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::containers::files::File;
use zirbana_docker::projects::Namespace;
use zirbana_docker::{Docker, DockerError};

use super::containers::{SETTINGS_FILE, USER};
use super::helpers::{Disposable, Helper, Session, WORKING_DIRECTORY, draw, with_disposable};
use super::{Container, FILE_LIMIT};
use crate::backup::{Inventory, Snapshot, VerifiedRestore};
use crate::connection::{ADMINISTRATOR, execute_formatted};
use crate::errors::PostgresError;
use crate::replica::Replica;
use crate::server::Server;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "postgres-snapshot";
const DATA: &str = "postgres-snapshot/data";
const MANIFEST: &str = "/tmp/postgres-snapshot/manifest.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize, Serialize)]
struct Manifest {
    bytes: u64,
    replica: Replica,
    inventory: Inventory,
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
        let Container { docker, .. } = self.container()?;
        let id = self.container()?.image().await?;
        let digests = docker.api().inspect_image(&id, None::<InspectImageOptions>).await.map_err(DockerError::from)?.repo_digests;
        let captured = self.endpoints.with_session(database, async |connection| {
            let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
            let held = sqlx::query_scalar::<_, Json<Held>>(
                "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(), 'system', (pg_control_system()).system_identifier, 'bytes', pg_database_size(current_database()))",
            );
            let Json(Held { identity, captured, system, bytes }) = held.fetch_one(&mut *transaction).await?;
            let settings = SETTINGS_FILE.stated(&mut transaction).await?;
            self.system.filter(|&expected| expected != system).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: system }))?;
            let replica = Replica::read(&mut transaction).await?;
            self.with_client(async |helper| {
                let session = helper.administrator("127.0.0.1", database, self.endpoints.password);
                session.run("mkdir", &["-m", "700", DIRECTORY]).await?;
                let manifest = Manifest { bytes, replica, inventory: session.inventory(&format!("SET TRANSACTION SNAPSHOT '{identity}';")).await? };
                let content = serde_json::to_vec(&manifest).map_err(std::io::Error::from)?;
                docker.put_files(helper.id, "/", [File { path: MANIFEST, uid: USER, gid: USER, content: &content, .. }]).await?;
                let jobs = format!("--jobs={}", self.concurrency);
                session.run("pg_dump", &["--format=directory", &jobs, "--compress=zstd", "--statistics", "--snapshot", &identity, "--file", DATA]).await?;
                Ok(docker.download_archive(helper.id, &format!("{WORKING_DIRECTORY}/{DIRECTORY}"), archive).await?)
            })
            .await?;
            transaction.rollback().await?;
            Ok(Snapshot { database: database.to_owned(), captured, system, image: digests.into_iter().flatten().next().unwrap_or(id), settings })
        });
        captured.await
    }
}

impl Session<'_> {
    async fn inventory(self, snapshot: &str) -> Result<Inventory, PostgresError> {
        let query = format!("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;\n{snapshot}\nSET LOCAL search_path = '';\n{}\n\\gexec\nCOMMIT;\n", include_str!("../backup/inventory.sql"));
        PostgresError::decode("psql", &self.psql(query.as_bytes(), &[]).await?)
    }
}

// --- [RECOVERY]

impl Server<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        let recovering = async |helper: Helper<'_>| {
            let manifest = helper.receive(archive).await?;
            let provisional = if manifest.inventory.extensions.contains_key("pg_cron") { "contrib_regression".to_owned() } else { format!("recovering {target}") };
            let free = self.container()?.free_bytes().await?;
            let recovered = self.endpoints.with_session(self.endpoints.database, async |connection| {
                let held = manifest.admit(&mut *connection, (target, &provisional), free).await?;
                let restored = manifest.restore(helper.administrator("127.0.0.1", ADMINISTRATOR, self.endpoints.password), &provisional, (&held, self.concurrency.get())).await?;
                let publish = "SELECT format('ALTER DATABASE %I RENAME TO %I', $1::text, $2::text)";
                execute_formatted(connection, sqlx::query_scalar(publish).bind(&provisional).bind(target)).await?;
                Ok(restored)
            });
            recovered.await
        };
        self.with_client(recovering).await
    }

    pub async fn switch(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
        #[derive(Deserialize)]
        struct Held {
            databases: BTreeSet<String>,
            followers: Vec<String>,
        }
        let subject = format!("database `{serving}`");
        let maintenance = self.endpoints.database;
        let exchange = async |connection: &mut sqlx::PgConnection| {
            let held = sqlx::query_scalar::<_, Json<Held>>(
                "SELECT jsonb_build_object('databases', ARRAY(SELECT datname FROM pg_database WHERE datname = ANY($1)), 'followers', ARRAY(
                    SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $2
                    UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $2) ORDER BY 1))",
            );
            let Json(Held { databases, followers }) = held.bind([recovered, serving, retained]).bind(serving).fetch_one(&mut *connection).await?;
            if databases == BTreeSet::from([serving, retained].map(str::to_owned)) {
                return Ok(());
            }
            followers.is_empty().ok_or_else(|| PostgresError::refused(&subject, format_args!("still has {}, which would follow the retired database", followers.iter().format(", "))))?;
            let rename = "SELECT format('ALTER DATABASE %1$I RENAME TO %2$I; ALTER DATABASE %3$I RENAME TO %1$I', $1::text, $2::text, $3::text)";
            Ok(execute_formatted(connection, sqlx::query_scalar(rename).bind(serving).bind(retained).bind(recovered)).await?)
        };
        let vacate = self.endpoints.with_session(maintenance, async |connection| {
            loop {
                sqlx::query("SELECT pg_terminate_backend(pid), pg_sleep(0.05) FROM pg_stat_activity WHERE datname = ANY($1)").bind([serving, recovered]).execute(&mut *connection).await?;
                sqlx::query("SELECT pg_sleep(0.05)").execute(&mut *connection).await?;
            }
        });
        tokio::select! {
            biased;
            exchanged = self.endpoints.with_session(maintenance, exchange) => exchanged,
            vacated = vacate => vacated,
        }
    }
}

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, snapshot: &Snapshot, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let password = draw();
    let server = Disposable { image: image.to_owned(), network: "none".to_owned(), password: &password, settings: &snapshot.settings, in_memory: false };
    with_disposable(docker, namespace, server, async |helper| {
        let manifest = helper.receive(archive).await?;
        let administrator = helper.administrator("127.0.0.1", ADMINISTRATOR, &password);
        let restored = manifest.restore(administrator, &snapshot.database, (&BTreeSet::new(), 4)).await?;
        Session { database: &snapshot.database, ..administrator }.run("pg_amcheck", &["--install-missing", "--heapallindexed", "--checkunique"]).await?;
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
    async fn admit(&self, connection: &mut sqlx::PgConnection, (target, provisional): (&str, &str), free: Option<u64>) -> Result<BTreeSet<String>, PostgresError> {
        #[derive(Deserialize)]
        struct Held {
            is_locked: bool,
            databases: BTreeSet<String>,
            roles: BTreeMap<String, Option<String>>,
            wal: u64,
        }
        let refused = |reason: String| PostgresError::refused(format_args!("database `{target}`"), reason);
        (provisional.len() <= 63).ok_or_else(|| refused("needs a shorter name".to_owned()))?;
        let held = sqlx::query_scalar::<_, Json<Held>>(
            "SELECT jsonb_build_object('is_locked', pg_try_advisory_lock(hashtextextended($1, 0)), 'databases', ARRAY(SELECT datname FROM pg_database WHERE datname IN ($1, $2)),
                'roles', (SELECT coalesce(jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')), '{}') FROM pg_roles WHERE rolname = ANY($3)), 'wal', pg_size_bytes(current_setting('max_wal_size')))",
        );
        let Json(Held { is_locked, databases, roles, wal }) = held.bind(provisional).bind(target).bind(self.replica.roles.keys().collect::<Vec<_>>()).fetch_one(&mut *connection).await?;
        let foreign = roles.iter().filter(|(name, comment)| self.replica.roles.get(*name).is_some_and(|role| role.comment != **comment)).map(|(name, _)| name).join(", ");
        let needed = self.bytes.saturating_add(wal);
        let refusals = [
            (!is_locked).then(|| "is being recovered by another session".to_owned()),
            databases.contains(target).then(|| "already exists".to_owned()),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            free.filter(|&free| free < needed).map(|free| format!("needs {needed} bytes free, where the server has {free}")),
        ];
        let refusals = refusals.into_iter().flatten().join(", ");
        refusals.is_empty().ok_or_else(|| refused(refusals))?;
        execute_formatted(connection, sqlx::query_scalar("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(provisional)).await?;
        Ok(roles.into_keys().collect())
    }

    async fn restore(&self, administrator: Session<'_>, target: &str, (held, jobs): (&BTreeSet<String>, usize)) -> Result<VerifiedRestore, PostgresError> {
        let loading = async {
            let restored = self.replica.install(administrator, target, held).await?;
            let listed = String::from_utf8_lossy_owned(restored.run("pg_restore", &["--list", DATA]).await?);
            let is_created = |entry: &&str| self.replica.schemas.iter().any(|oid| entry.contains(&format!("; 2615 {oid} ")));
            let (views, objects): (Vec<_>, Vec<_>) = listed.lines().filter(|entry| !is_created(entry)).partition(|entry| entry.contains(" MATERIALIZED VIEW DATA "));
            let load = async |entries: Vec<&str>, options: &[&str]| {
                let arguments = ["--dbname", target, "--use-list", "/dev/stdin", "--no-subscriptions", "--no-tablespaces", "--statistics", DATA].iter().chain(options).copied().collect::<Vec<_>>();
                restored.feed("pg_restore", &arguments, entries.join("\n").as_bytes()).await
            };
            load(objects, &["--exit-on-error", &format!("--jobs={jobs}")]).await?;
            match load(views, &[]).await {
                Err(PostgresError::Docker(failure)) if matches!(*failure, DockerError::Exited { .. }) => Ok(restored),
                refreshed => refreshed.map(|_| restored),
            }
        };
        match loading.await {
            Ok(restored) => self.inventory.verify(&restored.inventory("").await?),
            Err(source) => {
                let dropped = administrator.psql(br#"DROP DATABASE IF EXISTS :"target" WITH (FORCE)"#, &["-v", &format!("target={target}")]).await;
                PostgresError::cleaned(Err(source), dropped.map(drop))
            }
        }
    }
}
