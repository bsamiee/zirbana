use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use futures::future::join;
use itertools::Itertools;
use sqlx::{FromRow, PgConnection};
use tokio::io::AsyncRead;
use zirbana_docker::{Docker, Namespace};
use zirbana_registry::PinnedImage;

use super::manifest::ArchivedDatabase;
use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY};
use super::{Container, Instance, containers::Storage, free_bytes};
use crate::backup::{ExcludedExtension, Inventory, VerifiedRestore};
use crate::connection::Connection;
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::installation::MAX_IDENTIFIER_LENGTH;
use crate::ownership::OwnershipComment;
use crate::server::{execute, execute_formatted, identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

const CRON_DATABASE: &str = "contrib_regression";

pub(super) const JOBS: usize = 4;

const MEMBER_OF_NEW_ROLES: &[(&str, &str)] = &[("createrole_self_grant", "set,inherit")];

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
    pub excluded: BTreeSet<ExcludedExtension>,
    pub inventory: Inventory,
    roles: BTreeSet<String>,
    data_bytes: u64,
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
        self.with_cluster(self.administrator.database, None, recovering).await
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
        let manifest = ArchivedDatabase::read(&mut archive).await?;
        let Admission { roles, data_bytes, excluded, .. } = manifest.admit(&mut *connection, target.name, (container, self.owner)).await?;
        let loading = async |administrator: Session<'_>| {
            administrator.receive(archive).await?;
            PostgresError::unless("server", shortage("its data", data_bytes, container.free_bytes().await?))?;
            execute(&mut *connection, manifest.replica.create_roles(&roles)).await?;
            let loaded = self.fill(&mut *connection, (administrator, rows), (&manifest, &excluded), target, finish).await;
            let discarding = async {
                target.discard(&mut *connection).await?;
                let mut created = manifest.replica.roles.keys().filter(|name| !roles.contains(*name)).map(|name| format!("DROP ROLE {}", identifier(name)));
                Ok(execute(&mut *connection, created.join("; ")).await?)
            };
            match loaded {
                Err(source) => PostgresError::cleaned(Err(source), discarding.await),
                loaded => loaded,
            }
        };
        self.with_client(loading).await
    }

    async fn fill<T>(
        &self,
        connection: &mut PgConnection,
        (administrator, rows): (Session<'_>, Option<Session<'_>>),
        (manifest, excluded): (&ArchivedDatabase, &BTreeSet<ExcludedExtension>),
        Target { name, provisional, limit }: Target<'_>,
        finish: impl AsyncFnOnce(Session<'_>, &ArchivedDatabase, VerifiedRestore) -> Result<(T, Option<String>), PostgresError>,
    ) -> Result<T, PostgresError> {
        let limit = limit.map_or_default(|limit| format!(" CONNECTION LIMIT {limit}"));
        let statement = format!("{} ALLOW_CONNECTIONS false", manifest.replica.create);
        execute_formatted(&mut *connection, sqlx::query_scalar("SELECT format($1, $2)").bind(statement).bind(provisional)).await?;
        let required = manifest.required_name(excluded);
        let database = required.unwrap_or(provisional);
        let [created, loading, restored] = [provisional, database, name].map(identifier);
        let rename = required.map_or_default(|_| format!("; ALTER DATABASE {created} RENAME TO {loading}"));
        execute(&mut *connection, format!("COMMENT ON DATABASE {created} IS {}; ALTER DATABASE {created} ALLOW_CONNECTIONS true{limit}{rename}", literal(provisional))).await?;
        let session = Session { database, ..administrator };
        let verified = manifest.restore(session, self.concurrency.get(), excluded, rows).await?;
        let (outcome, comment) = finish(session, manifest, verified).await?;
        let comment = comment.as_deref().map_or_else(|| "NULL".to_owned(), literal);
        self.rename(connection, &[database], format!("ALTER DATABASE {loading} RENAME TO {restored}; COMMENT ON DATABASE {restored} IS {comment}")).await.map(|()| outcome)
    }
}

// --- [ISOLATED_SERVERS]

pub async fn rehearse(docker: &Docker, namespace: &Namespace, image: &str, mut archive: impl AsyncRead + Unpin + Send + 'static) -> Result<VerifiedRestore, PostgresError> {
    let manifest = ArchivedDatabase::read(&mut archive).await?;
    let rehearsing = async |administrator: Session<'_>| {
        let (_, restored) = administrator.restore(&manifest, archive).await?;
        administrator.check_relations(&manifest.snapshot.database).await.map(|()| restored)
    };
    TemporaryServer { image, settings: &manifest.snapshot.settings, storage: Storage::Unsynced }.with_server(docker, namespace, rehearsing).await
}

impl<'run> Session<'run> {
    pub(super) async fn restore(self, manifest: &'run ArchivedDatabase, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(Self, VerifiedRestore), PostgresError> {
        let (major, available) = self.capabilities().await?;
        let excluded = manifest.excluded(major, &available)?;
        self.require_space(WORKING_DIRECTORY, manifest.compressed_bytes.saturating_add(manifest.bytes)).await?;
        self.receive(archive).await?;
        let session = manifest.replica.create(self, &manifest.snapshot.database, &BTreeSet::new()).await?;
        manifest.restore(session, JOBS, &excluded, None).await.map(|restored| (session, restored))
    }

    async fn receive(self, archive: impl AsyncRead + Unpin + Send + 'static) -> Result<(), PostgresError> { Ok(self.docker.upload_archive(self.container, WORKING_DIRECTORY, archive).await?) }

    pub(super) async fn check_relations(self, database: &str) -> Result<(), PostgresError> {
        let (database, jobs) = (identifier(database), format!("--jobs={JOBS}"));
        self.run("pg_amcheck", &["--database", &database, &jobs, "--install-missing", "--heapallindexed", "--checkunique"], None).await.map(drop)
    }

    pub(super) async fn require_space(self, directory: &str, required: u64) -> Result<(), PostgresError> {
        let [free] = free_bytes(self.docker, self.container, [directory]).await?;
        PostgresError::unless("server", shortage("a copy of the database", required, free))
    }
}

// --- [REMOTE_SERVERS]

impl Connection<'_> {
    pub async fn load(
        &self,
        (docker, namespace, image): (&Docker, &Namespace, &PinnedImage),
        mut archive: impl AsyncRead + Unpin + Send + 'static,
        (target, owner): (&str, &str),
    ) -> Result<VerifiedRestore, PostgresError> {
        let manifest = ArchivedDatabase::read(&mut archive).await?;
        let id = docker.acquire(image, None).await?.id.to_string();
        let loading = async |session: Session<'_>| {
            let settings = [session.settings, &[MEMBER_OF_NEW_ROLES]].concat();
            let administrator = Session { settings: &settings, ..session };
            let (major, available) = administrator.capabilities().await?;
            let excluded = manifest.excluded(major, &available)?;
            administrator.require_space(WORKING_DIRECTORY, manifest.compressed_bytes).await?;
            administrator.receive(archive).await?;
            let existing = administrator.read(b"SELECT jsonb_agg(rolname) FROM pg_roles").await?;
            let database = manifest.replica.create(administrator, target, &existing).await?;
            let verified = manifest.restore(database, JOBS, &excluded, None).await?;
            administrator.psql(OwnershipComment::new(owner).statement("DATABASE", target).as_bytes(), &[]).await.map(|_| verified)
        };
        self.with_client(docker, namespace, id, loading).await
    }
}

// --- [ADMISSION]

impl ArchivedDatabase {
    pub async fn admission(&self, server: &Instance<'_>, target: &str) -> Result<Admission, PostgresError> {
        let admitting = async |connection: &mut PgConnection| self.admit(connection, target, (server.container, server.owner)).await;
        server.with_cluster(server.administrator.database, None, admitting).await
    }

    fn required_name(&self, excluded: &BTreeSet<ExcludedExtension>) -> Option<&'static str> {
        const CRON: &str = "pg_cron";
        (self.inventory.extensions.contains_key(CRON) && !excluded.iter().any(|extension| extension.name == CRON)).then_some(CRON_DATABASE)
    }

    async fn admit(&self, connection: &mut PgConnection, target: &str, (container, owner): (Container<'_>, &str)) -> Result<Admission, PostgresError> {
        #[derive(FromRow)]
        struct Destination {
            occupant: Option<String>,
            #[sqlx(json)]
            roles: BTreeMap<String, Option<String>>,
            max_wal_size: i64,
            major: i32,
            #[sqlx(json)]
            available: BTreeSet<String>,
        }
        const DESTINATION: &str = "SELECT (SELECT coalesce('`' || shobj_description(oid, 'pg_database') || '`', 'another owner') FROM pg_database WHERE datname = $1) AS occupant,
            (SELECT coalesce(jsonb_object_agg(rolname, shobj_description(oid, 'pg_authid')), '{}') FROM pg_roles WHERE rolname = ANY($2)) AS roles,
            pg_size_bytes(current_setting('max_wal_size')) AS max_wal_size, current_setting('server_version_num')::int / 10000 AS major,
            (SELECT jsonb_agg(name) FROM pg_available_extensions) AS available";
        let archived = &self.replica.roles;
        let reading = sqlx::query_as::<_, Destination>(DESTINATION).bind(CRON_DATABASE).bind(archived.keys().collect_vec()).fetch_one(connection);
        let unit = container.primary_name();
        let (destination, free) = join(reading, free_bytes(container.docker, &unit, [WORKING_DIRECTORY, container.data_directory])).await;
        let (Destination { occupant, roles, max_wal_size, major, available }, [free_for_transfer, free_for_data]) = (destination?, free?);
        let excluded = self.excluded(major, &available)?;
        let occupant = occupant.filter(|_| self.required_name(&excluded).is_some());
        let unlike = roles.iter().filter(|(name, comment)| archived.get(*name).is_some_and(|role| role.comment != **comment));
        let foreign = unlike.filter(|(_, comment)| OwnershipComment::decode(comment.as_deref(), owner).0 != Claim::Own).map(|(name, _)| name).join(", ");
        let [transfer_bytes, data_bytes] = [self.compressed_bytes, self.bytes].map(|bytes| bytes.saturating_add(max_wal_size.cast_unsigned()));
        let refusals = [
            occupant.map(|occupant| format!("needs the name `{CRON_DATABASE}` while it is restored, which {occupant} holds")),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            shortage("its archive", transfer_bytes, free_for_transfer),
            shortage("its data", data_bytes, free_for_data),
        ];
        PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
        let inventory = self.replica.included(self.inventory.clone(), &excluded);
        Ok(Admission { required_bytes: transfer_bytes.saturating_add(self.bytes), excluded, inventory, roles: roles.into_keys().collect(), data_bytes })
    }

    async fn restore(&self, session: Session<'_>, jobs: usize, excluded: &BTreeSet<ExcludedExtension>, rows: Option<Session<'_>>) -> Result<VerifiedRestore, PostgresError> {
        self.replica.load(session, jobs, excluded, rows).await?;
        let verified = self.replica.included(self.inventory.clone(), excluded).verify(&session.inventory(jobs, None).await?)?;
        Ok(VerifiedRestore { excluded: excluded.clone(), ..verified })
    }
}

fn shortage(contents: &str, required: u64, free: Option<u64>) -> Option<String> {
    let free = free.filter(|&free| free < required)?;
    Some(format!("needs {} free for {contents}, where the server has {}", ByteSize(required), ByteSize(free)))
}
