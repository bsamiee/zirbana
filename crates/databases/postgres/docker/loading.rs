use core::{pin::pin, time::Duration};

use bytesize::ByteSize;
use futures::future::join;
use itertools::Itertools;
use nonempty_collections::nev;
use sqlx::{PgConnection, postgres::types::Oid, types::Json};
use tokio::io::AsyncRead;
use tokio::time::sleep;
use zirbana_docker::ProjectClient;
use zirbana_registry::PinnedImage;

use super::manifest::{ArchivedDatabase, Capabilities};
use super::programs::{Rights, Session, TemporaryServer, WORKING_DIRECTORY};
use super::{Instance, containers::Storage, free_bytes};
use crate::backup::{Object, Snapshot, VerifiedRestore};
use crate::connection::Connection;
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::MAX_IDENTIFIER_LENGTH;
use crate::ownership::OwnershipComment;
use crate::server::{execute, execute_formatted, identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

const CRON_DATABASE: &str = "contrib_regression";

pub(super) const JOBS: usize = 4;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct Target<'name> {
    pub(super) name: &'name str,
    pub(super) provisional: &'name str,
    pub(super) limit: Option<i32> = None,
}

impl Target<'_> {
    pub(super) async fn reserve(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let reserving = format!("SET LOCAL lock_timeout = '10s'; SELECT pg_advisory_lock(hashtextextended({}, 0)), set_config('synchronous_commit', 'on', false)", literal(self.provisional));
        execute(connection, reserving).await.map_err(PostgresError::from).map_err(|failure| match failure.code() {
            Some("55P03") => PostgresError::refused(format_args!("database `{}`", self.name), "is being recovered by another session"),
            _ => failure,
        })
    }

    pub(super) async fn discard(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let unfinished = "SELECT format('DROP DATABASE %I WITH (FORCE)', datname)
            FROM pg_database, LATERAL (SELECT shobj_description(oid, 'pg_database')) AS description(comment)
            WHERE datname = $1 AND (comment = $1 OR comment IS NULL AND NOT datallowconn) OR datname = $2 AND comment = $1";
        Ok(execute_formatted(connection, sqlx::query_scalar(unfinished).bind(self.provisional).bind(CRON_DATABASE)).await?)
    }
}

#[derive(Debug)]
pub struct Admission {
    pub required_bytes: u64,
    pub archive: ArchivedDatabase,
    destination: Capabilities,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [RECOVERY]

impl Instance<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        let naming = async |_: Session<'_>, manifest: &ArchivedDatabase, verified: VerifiedRestore| Ok::<_, PostgresError>((verified, manifest.comment().map(str::to_owned)));
        let provisional = format!("recovering {target}");
        let recovering = async |connection: &mut PgConnection| {
            let recovery = Target { name: target, provisional: &provisional, .. };
            recovery.reserve(&mut *connection).await?;
            let exists = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)").bind(target).fetch_one(&mut *connection).await?;
            let refusals = [
                (provisional.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a shorter name, at most {} bytes", MAX_IDENTIFIER_LENGTH + target.len() - provisional.len())),
                exists.then(|| "already exists".to_owned()),
            ];
            PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
            self.load(connection, (archive, None), recovery, naming).await
        };
        self.with_cluster(self.administrator.database, recovering).await
    }

    pub(super) async fn load<T>(
        &self,
        connection: &mut PgConnection,
        (mut archive, rows): (impl AsyncRead + Unpin + Send + 'static, Option<Session<'_>>),
        target: Target<'_>,
        finish: impl AsyncFnOnce(Session<'_>, &ArchivedDatabase, VerifiedRestore) -> Result<(T, Option<String>), PostgresError>,
    ) -> Result<T, PostgresError> {
        let container = self.container;
        target.discard(&mut *connection).await?;
        let Admission { archive: manifest, destination, .. } = ArchivedDatabase::read(&mut archive).await?.admit(&mut *connection, target.name, self).await?;
        let loading = async |administrator: Session<'_>| {
            administrator.receive(archive).await?;
            PostgresError::unless("server", shortage("its data", destination.beside_wal(manifest.bytes), container.free_bytes().await?))?;
            execute(&mut *connection, manifest.replica.create_roles(|role| destination.roles.contains_key(role))).await?;
            let filling = async {
                let limit = target.limit.map_or_default(|limit| format!(" CONNECTION LIMIT {limit}"));
                let statement = format!("{} ALLOW_CONNECTIONS false", manifest.replica.create);
                execute_formatted(&mut *connection, sqlx::query_scalar("SELECT format($1, $2)").bind(statement).bind(target.provisional)).await?;
                let required = manifest.required_name();
                let database = required.unwrap_or(target.provisional);
                let [created, loading, restored] = [target.provisional, database, target.name].map(identifier);
                let rename = required.map_or_default(|_| format!("; ALTER DATABASE {created} RENAME TO {loading}"));
                execute(&mut *connection, format!("COMMENT ON DATABASE {created} IS {}; ALTER DATABASE {created} ALLOW_CONNECTIONS true{limit}{rename}", literal(target.provisional))).await?;
                let session = Session { database, ..administrator };
                let verified = manifest.restore(session, self.concurrency.get(), rows).await?;
                let (outcome, comment) = finish(session, &manifest, verified).await?;
                let comment = comment.as_deref().map_or_else(|| "NULL".to_owned(), literal);
                self.rename(&mut *connection, &[database], format!("ALTER DATABASE {loading} RENAME TO {restored}; COMMENT ON DATABASE {restored} IS {comment}")).await.map(|()| outcome)
            };
            let loaded = filling.await;
            let discarding = async {
                target.discard(&mut *connection).await?;
                let mut created = manifest.replica.roles.keys().filter(|name| !destination.roles.contains_key(*name)).map(|name| format!("DROP ROLE {}", identifier(name)));
                Ok(execute(&mut *connection, created.join("; ")).await?)
            };
            match loaded {
                Err(source) => PostgresError::cleaned(Err(source), discarding.await),
                loaded => loaded,
            }
        };
        self.with_client(loading).await
    }

    pub(super) async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
        let lookup = sqlx::query_as::<_, (i64, Vec<Oid>, Vec<String>)>(
            "SELECT (pg_control_system()).system_identifier, array_agg(oid ORDER BY oid), array_agg(datname::text ORDER BY oid) FROM pg_database WHERE datname = ANY($1)",
        );
        let (system, oids, names) = lookup.bind(databases).fetch_one(&mut *connection).await?;
        let renaming = async |session: &mut PgConnection| {
            self.cluster(&mut *session, Some(system.cast_unsigned())).await?;
            let ending = "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                WHERE (datid, datname::text) IN (SELECT * FROM unnest($1::oid[], $2::text[])) AND backend_type IS DISTINCT FROM 'autovacuum worker'";
            let vacating = async {
                loop {
                    match sqlx::query(ending).bind(&oids).bind(&names).execute(&mut *session).await {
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
        self.with_cluster(self.administrator.database, renaming).await
    }
}

// --- [ISOLATED_SERVERS]

pub async fn rehearse(docker: &ProjectClient, image: &str, mut archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let manifest = ArchivedDatabase::read(&mut archive).await?;
    let Snapshot { database, settings, .. } = manifest.snapshot.clone();
    let rehearsing = async |administrator: Session<'_>| {
        let (_, restored) = administrator.restore(manifest, &database, archive).await?;
        administrator.check_relations(&database).await.map(|()| restored)
    };
    TemporaryServer { image, settings: &settings, storage: Storage::Unsynced }.with_server(docker, rehearsing).await
}

impl<'run> Session<'run> {
    pub(super) async fn restore(self, manifest: ArchivedDatabase, target: &'run str, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(Self, VerifiedRestore), PostgresError> {
        let server = self.read::<Capabilities>(Capabilities::QUERY.as_bytes()).await?;
        let manifest = manifest.narrowed(&server)?;
        let data = match self.rights {
            Rights::Superuser => manifest.bytes,
            Rights::Administrator => 0,
        };
        self.require_space(WORKING_DIRECTORY, manifest.compressed_bytes.saturating_add(data)).await?;
        self.receive(archive).await?;
        let session = manifest.replica.create(self, target, |role| server.roles.contains_key(role)).await?;
        manifest.restore(session, JOBS, None).await.map(|restored| (session, restored))
    }

    async fn receive(self, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), PostgresError> {
        Ok(self.commands.client.docker.upload_archive(self.commands.container, WORKING_DIRECTORY, archive).await?)
    }

    pub(super) async fn check_relations(self, database: &str) -> Result<(), PostgresError> {
        let (database, jobs) = (identifier(database), format!("--jobs={JOBS}"));
        self.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await.map(drop)
    }

    pub(super) async fn require_space(self, directory: &str, required: u64) -> Result<(), PostgresError> {
        let [free] = free_bytes(self.commands.client, self.commands.container, [directory]).await?;
        PostgresError::unless("server", shortage("a copy of the database", required, free))
    }

    pub(super) async fn within_space<T>(self, directory: &str, reserve: Option<u64>, work: impl Future<Output = Result<T, PostgresError>>) -> Result<Option<T>, PostgresError> {
        const UNTIL_SHORT: &str = r#"
available() { df --output=avail --block-size=1 "$1" | tail --lines=1; }
reserve=${2:-$(($(available "$1") / 10))}
while [ "$(available "$1")" -ge "$reserve" ]; do sleep 0.5; done
"#;
        let reserve = reserve.map_or_default(|bytes| bytes.to_string());
        let watching = ["-ec", UNTIL_SHORT, "sh", directory, &reserve];
        tokio::select! {
            biased;
            outcome = work => outcome.map(Some),
            short = self.run("sh", &watching, None) => short.map(|_| None),
        }
    }
}

// --- [REMOTE_SERVERS]

impl Connection<'_> {
    pub async fn load(&self, docker: &ProjectClient, image: &PinnedImage, mut archive: impl AsyncRead + Unpin + Send + 'static, target: &str, owner: &str) -> Result<VerifiedRestore, PostgresError> {
        let manifest = ArchivedDatabase::read(&mut archive).await?;
        let id = docker.acquire(image, None).await?.id.to_string();
        let loading = async |session: Session<'_>| {
            let (_, verified) = session.restore(manifest, target, archive).await?;
            session.psql(OwnershipComment::new(owner).statement("DATABASE", target).as_bytes(), &[]).await.map(|_| verified)
        };
        self.with_client(docker, id, loading).await
    }
}

// --- [ADMISSION]

impl ArchivedDatabase {
    pub async fn admission(self, server: &Instance<'_>, target: &str) -> Result<Admission, PostgresError> {
        let admitting = async |connection: &mut PgConnection| self.admit(connection, target, server).await;
        server.with_cluster(server.administrator.database, admitting).await
    }

    fn required_name(&self) -> Option<&'static str> { self.inventory.0.contains_key(&Object::Extension("pg_cron".to_owned())).then_some(CRON_DATABASE) }

    async fn admit(self, connection: &mut PgConnection, target: &str, server: &Instance<'_>) -> Result<Admission, PostgresError> {
        let reading = sqlx::query_scalar::<_, Json<Capabilities>>(Capabilities::QUERY).fetch_one(connection);
        let (container, unit) = (server.container, server.container.primary_name());
        let (capabilities, free) = join(reading, free_bytes(container.docker, &unit, [WORKING_DIRECTORY, container.data_directory])).await;
        let (Json(destination), [free_for_transfer, free_for_data]) = (capabilities?, free?);
        let archive = self.narrowed(&destination)?;
        let occupant = archive.required_name().and_then(|name| destination.databases.get(name));
        let is_foreign = |comment: &Option<String>| OwnershipComment::decode(comment.as_deref(), server.owner).0 != Claim::Own;
        let unlike = archive.replica.roles.iter().filter(|(name, role)| destination.roles.get(*name).is_some_and(|comment| *comment != role.comment && is_foreign(comment)));
        let foreign = unlike.map(|(name, _)| name).join(", ");
        let [transfer_bytes, data_bytes] = [archive.compressed_bytes, archive.bytes].map(|bytes| destination.beside_wal(bytes));
        let refusals = [
            occupant.map(|comment| format!("needs the name `{CRON_DATABASE}` while it is restored, which {} holds", comment.as_deref().unwrap_or("another owner"))),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            shortage("its archive", transfer_bytes, free_for_transfer),
            shortage("its data", data_bytes, free_for_data),
        ];
        PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
        Ok(Admission { required_bytes: transfer_bytes.saturating_add(archive.bytes), archive, destination })
    }
}

fn shortage(contents: &str, required: u64, free: Option<u64>) -> Option<String> {
    let free = free.filter(|&free| free < required)?;
    Some(format!("needs {} free for {contents}, where the server has {}", ByteSize(required), ByteSize(free)))
}
