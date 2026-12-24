use std::collections::BTreeMap;

use jiff_sqlx::Timestamp;
use sqlx::types::Json;
use sqlx::{Connection, FromRow};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::Docker;
use zirbana_docker::projects::Namespace;

use super::Server;
use super::containers::{INHERITED, SETTINGS_FILE};
use super::helpers::{Disposable, Session, WORKING_DIRECTORY, with_disposable};
use super::schema::draw;
use crate::backup::{Snapshot, VerifiedRestore};
use crate::connection::execute_formatted;
use crate::errors::PostgresError;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "postgres-snapshot";
const DATA: &str = "postgres-snapshot/data";
const CREATION: &str = "postgres-snapshot/creation.sql";
const PROPERTIES: &str = "postgres-snapshot/properties.sql";
const INVENTORY: &str = "postgres-snapshot/inventory";
const OBJECTS: &str = "postgres-snapshot/objects.list";

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURE]

impl Server<'_> {
    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        #[derive(FromRow)]
        struct Held {
            identity: String,
            captured: Timestamp,
            system: i64,
            settings: Json<BTreeMap<String, String>>,
        }
        let image = self.docker.container(&self.container()).await?.and_then(|held| held.image).unwrap_or_default();
        let digests = self.docker.api().inspect_image(&image, None::<bollard::query_parameters::InspectImageOptions>).await.map_err(zirbana_docker::DockerError::from)?.repo_digests;
        let image = digests.into_iter().flatten().next().unwrap_or(image);
        let capture = async |server: crate::Server<'_>| {
            let held = server.endpoints.with_session(database, async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                let Held { identity, captured, system, settings: Json(settings) } = sqlx::query_as(
                    "SELECT pg_export_snapshot() AS identity, transaction_timestamp() AS captured, (pg_control_system()).system_identifier AS system,
                            (SELECT coalesce(jsonb_object_agg(name, setting), '{}') FROM pg_file_settings WHERE applied AND sourcefile = current_setting('config_file') AND name <> $1) AS settings",
                )
                .bind(SETTINGS_FILE.revision_setting)
                .fetch_one(&mut *transaction)
                .await?;
                let system = system.cast_unsigned();
                self.system.filter(|&expected| expected != system).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: system }))?;
                self.with_client(async |helper| {
                    let session = helper.administrator("127.0.0.1", database, self.password);
                    let at = format!("snapshot={identity}");
                    session.run("mkdir", &["-m", "700", DIRECTORY]).await?;
                    session.psql(include_bytes!("../backup/inventory.sql"), &["-v", &at, "-o", INVENTORY]).await?;
                    session.psql(include_bytes!("../backup/creation.sql"), &["-o", CREATION]).await?;
                    session.psql(include_bytes!("../backup/properties.sql"), &["-o", PROPERTIES]).await?;
                    let jobs = format!("--jobs={}", self.concurrency);
                    session.run("pg_dump", &["--format=directory", &jobs, "--compress=zstd", "--statistics", "--snapshot", &identity, "--file", DATA]).await?;
                    Ok(self.docker.download_archive(helper.id, &format!("{WORKING_DIRECTORY}/{DIRECTORY}"), archive).await?)
                })
                .await?;
                transaction.rollback().await?;
                Ok(Snapshot { database: database.to_owned(), captured: captured.to_jiff(), system, image, settings })
            });
            held.await
        };
        self.administer(capture).await
    }
}

// --- [RECOVERY]

impl Server<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        self.with_client(async |helper| {
            self.docker.upload_archive(helper.id, WORKING_DIRECTORY, archive).await?;
            restore(helper.administrator("127.0.0.1", "postgres", self.password), target, self.concurrency.get()).await
        })
        .await
    }

    pub async fn switch(&self, recovered: &str, serving: &str, retained: &str) -> Result<(), PostgresError> {
        self.administer(async |server| {
            server
                .endpoints
                .with_session(server.endpoints.database, async |connection| {
                    let admit = "SELECT format('ALTER DATABASE %I ALLOW_CONNECTIONS %s', $1::text, $2::bool::text)";
                    execute_formatted(connection, sqlx::query_scalar(admit).bind(serving).bind(false)).await?;
                    let exchanged = async {
                        sqlx::query("SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = ANY($1)").bind([serving, recovered]).execute(&mut *connection).await?;
                        let rename = "SELECT format('ALTER DATABASE %1$I RENAME TO %2$I; ALTER DATABASE %3$I RENAME TO %1$I', $1::text, $2::text, $3::text)";
                        execute_formatted(connection, sqlx::query_scalar(rename).bind(serving).bind(retained).bind(recovered)).await
                    }
                    .await;
                    let former = if exchanged.is_ok() { retained } else { serving };
                    let admitted = execute_formatted(connection, sqlx::query_scalar(admit).bind(former).bind(true)).await;
                    PostgresError::cleaned(exchanged.map_err(PostgresError::from), admitted.map_err(PostgresError::from))
                })
                .await
        })
        .await
    }
}

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, snapshot: &Snapshot, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let password = draw();
    let configuration = SETTINGS_FILE.render(INHERITED, &snapshot.settings);
    let server = Disposable { image: image.to_owned(), network: "none".to_owned(), password: &password, database: "postgres", configuration, in_memory: false };
    with_disposable(docker, namespace, server, async |helper| {
        docker.upload_archive(helper.id, WORKING_DIRECTORY, archive).await?;
        let administrator = helper.administrator("127.0.0.1", "postgres", &password);
        let restored = restore(administrator, &snapshot.database, 4).await?;
        Session { database: &snapshot.database, ..administrator }.run("pg_amcheck", &["--install-missing", "--heapallindexed", "--checkunique"]).await?;
        Ok(restored)
    })
    .await
}

async fn restore(administrator: Session<'_>, target: &str, jobs: usize) -> Result<VerifiedRestore, PostgresError> {
    let expected = administrator.helper.read(INVENTORY).await?.ok_or_else(|| PostgresError::refused("backup", format_args!("holds no `{INVENTORY}`")))?;
    let name = format!("target={target}");
    administrator.psql(&[], &["-v", &name, "-f", CREATION]).await?;
    let restored = Session { database: target, ..administrator };
    let loaded = async {
        restored.psql(&[], &["-v", &name, "-f", PROPERTIES]).await?;
        restored.run("sh", &["-c", r#"pg_restore --list "$0" | awk '$4 != "SCHEMA"' >"$1""#, DATA, OBJECTS]).await?;
        restored.run("pg_restore", &["--dbname", target, "--use-list", OBJECTS, &format!("--jobs={jobs}"), "--exit-on-error", "--no-tablespaces", "--statistics", DATA]).await
    };
    if let Err(source) = loaded.await {
        let dropped = administrator.psql(br#"DROP DATABASE :"target" WITH (FORCE)"#, &["-v", &name]).await;
        return PostgresError::cleaned(Err(source), dropped.map(drop));
    }
    VerifiedRestore::compare(&expected, &restored.psql(include_bytes!("../backup/inventory.sql"), &[]).await?)
}
