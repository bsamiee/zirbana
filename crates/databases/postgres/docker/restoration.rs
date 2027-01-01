use core::{fmt::Display, pin::pin, time::Duration};
use std::io;

use futures::future::{OptionFuture, join};
use itertools::Itertools;
use nonempty_collections::nev;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{Connection, FromRow, PgConnection, postgres::types::Oid, types::Json};
use tokio::io::AsyncRead;
use tokio::time::sleep;
use uuid::Uuid;

use super::loading::shortage;
use super::manifest::{ArchivedDatabase, Capabilities};
use super::preparation::{Preparation, Prepared};
use super::programs::{Session, WORKING_DIRECTORY};
use super::{Instance, free_bytes, recovery::RecoveryEnd};
use crate::backup::{InventoryDifference, Object, Snapshot, VerifiedRestore};
use crate::errors::PostgresError;
use crate::installation::MAX_IDENTIFIER_LENGTH;
use crate::ownership::OwnershipComment;
use crate::server::{execute, execute_formatted, identifier, literal, poll};

// --- [VALUES] --------------------------------------------------------------------------

const CRON_DATABASE: &str = "contrib_regression";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RestoredCopy {
    pub verified: VerifiedRestore,
    pub prepared: Option<Prepared>,
    pub recovered: Option<RecoveryEnd>,
    comment: Option<String>,
}

impl RestoredCopy {
    fn report(&self) -> Result<String, PostgresError> { Ok(serde_json::to_string(self).map_err(io::Error::from)?) }

    fn mark_statement(&self, database: &str, replaced: Option<&str>, owner: &str) -> String {
        let mark = OwnershipComment::read(self.comment.as_deref(), owner).or_else(|| OwnershipComment::read(replaced, owner).map(|_| OwnershipComment::new(owner)));
        mark.map_or_else(|| comment_statement(database, replaced), |mark| mark.statement("DATABASE", database))
    }
}

#[derive(Debug, Clone, Copy)]
struct Target<'name> {
    name: &'name str,
    is_closed: bool = false,
}

impl Target<'_> {
    fn provisional(self) -> String { format!("recovering {}", self.name) }

    async fn reserve(self, connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
        let reserving = format!("SET LOCAL lock_timeout = '10s'; SELECT pg_advisory_lock(hashtextextended({}, 0)), set_config('synchronous_commit', 'on', false)", literal(&self.provisional()));
        execute(connection, reserving).await.map_err(PostgresError::from).map_err(|failure| match failure.code() {
            Some("55P03") => PostgresError::refused(format_args!("database `{database}`"), "is being recovered by another session"),
            _ => failure,
        })
    }

    async fn discard(self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let unfinished = "SELECT format('DROP DATABASE %I WITH (FORCE)', datname)
            FROM pg_database, LATERAL (SELECT shobj_description(oid, 'pg_database')) AS description(comment)
            WHERE datname = $1 AND (comment = $1 OR comment IS NULL AND NOT datallowconn) OR datname = $2 AND comment = $1";
        Ok(execute_formatted(connection, sqlx::query_scalar(unfinished).bind(self.provisional()).bind(CRON_DATABASE)).await?)
    }
}

#[derive(Debug, Clone, FromRow)]
struct Database {
    oid: Oid,
    name: String,
    limit: i32,
    comment: Option<String>,
}

impl Database {
    fn copy(&self) -> Option<RestoredCopy> { PostgresError::decode("comment", Deserializer::from_str(self.comment.as_deref()?)).ok() }
}

enum Observed {
    Gone,
    Beside { former: Database, copy: Option<RestoredCopy> },
    Installed { serving: Option<Database>, copy: Option<RestoredCopy> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub struct RestoreReview {
    pub restoration: Restoration,
    pub source: Snapshot,
    pub major: u16,
    pub bytes: u64,
    pub required_bytes: u64,
    pub objects: Vec<InventoryDifference>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Restoration {
    pub id: Uuid,
    pub system: u64,
    pub database: String,
    pub former: u32,
    pub limit: i32,
}

impl Restoration {
    pub async fn of(server: &Instance<'_>, database: &str) -> Result<Self, PostgresError> {
        let observing = async |connection: &mut PgConnection| {
            let system = server.cluster(&mut *connection, None).await?;
            let serving = sqlx::query_as::<_, (Oid, i32)>("SELECT oid, datconnlimit FROM pg_database WHERE datname = $1").bind(database).fetch_optional(connection).await?;
            let refused = |reason: &str| PostgresError::refused(format_args!("database `{database}`"), reason);
            match serving {
                None => Err(refused("is not on the server")),
                Some((_, 0)) => Err(refused("takes no connections. Finish or undo the restoration that closed it, or raise its connection limit")),
                Some((Oid(former), limit)) => Ok(Self { id: Uuid::now_v7(), system, database: database.to_owned(), former, limit }),
            }
        };
        server.with_cluster(server.administrator.database, observing).await
    }

    pub async fn review(server: &Instance<'_>, database: &str, archive: &mut (impl AsyncRead + Unpin)) -> Result<RestoreReview, PostgresError> {
        let (restoration, manifest) = (Self::of(server, database).await?, ArchivedDatabase::read(archive).await?);
        let admitting = async |connection: &mut PgConnection| manifest.admit(connection, database, server).await;
        let (ArchivedDatabase { snapshot: source, major, bytes, compressed_bytes, inventory, .. }, destination) = server.with_cluster(server.administrator.database, admitting).await?;
        let required_bytes = destination.beside_wal(compressed_bytes).saturating_add(bytes);
        let objects = inventory.changes(&server.inventory(database).await?).collect();
        Ok(RestoreReview { restoration, source, major, bytes, required_bytes, objects })
    }

    pub fn copy_name(&self) -> String { format!("copy_{}", self.id.simple()) }
    pub fn former_name(&self) -> String { format!("former_{}", self.id.simple()) }

    pub async fn run(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<RestoredCopy, PostgresError> {
        self.admit(server).await?;
        self.stage(server, archive, preparation).await?;
        let installed = self.install(server).await?;
        self.reopen(server).await.map(|()| installed)
    }

    pub async fn admit(&self, server: &Instance<'_>) -> Result<Option<RestoredCopy>, PostgresError> {
        let admitting = async |connection: &mut PgConnection, observed: Observed| {
            if let Observed::Beside { former, .. } = &observed {
                self.require_limit(former)?;
                self.require_detached(connection).await?;
            }
            self.copy(observed)
        };
        self.advance(server, admitting).await
    }

    // --- [COPY]

    pub async fn stage(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<RestoredCopy, PostgresError> {
        self.stage_contents(server, async || Ok((archive, None)), None, preparation).await
    }

    pub(super) async fn stage_contents<'run, A: AsyncRead + Unpin + Send + 'static>(
        &self,
        server: &'run Instance<'_>,
        contents: impl AsyncFnOnce() -> Result<(A, Option<Session<'run>>), PostgresError>,
        recovered: Option<RecoveryEnd>,
        preparation: Option<&Preparation>,
    ) -> Result<RestoredCopy, PostgresError> {
        let staging = async |connection: &mut PgConnection, observed: Observed| match self.copy(observed)? {
            Some(copy) => Ok(copy),
            None => {
                let (contents, copy_name) = (contents().await?, self.copy_name());
                drop_database(&mut *connection, &copy_name).await?;
                server.load(connection, contents, Target { name: &copy_name, is_closed: true }, recovered, preparation).await
            }
        };
        self.advance(server, staging).await
    }

    // --- [EXCHANGE]

    pub async fn close(&self, server: &Instance<'_>) -> Result<(), PostgresError> { self.exchange(server, async |_: &mut PgConnection, _: &Database, _: &RestoredCopy| Ok(())).await.map(drop) }

    pub async fn install(&self, server: &Instance<'_>) -> Result<RestoredCopy, PostgresError> {
        let renaming = async |connection: &mut PgConnection, former: &Database, copy: &RestoredCopy| {
            let (copy_name, former_name) = (self.copy_name(), self.former_name());
            let [staged, retired, serving] = [&copy_name, &former_name, &self.database].map(|name| identifier(name));
            let renamed = format!(
                "ALTER DATABASE {serving} RENAME TO {retired}; ALTER DATABASE {staged} RENAME TO {serving}; {}; {}",
                comment_statement(&former_name, Some(&copy.report()?)),
                copy.mark_statement(&self.database, former.comment.as_deref(), server.owner)
            );
            let mut transaction = connection.begin().await?;
            server.rename(&mut transaction, &[&self.database, &copy_name], renamed).await?;
            require_identity(&mut transaction, &former_name, self.former).await?;
            Ok(transaction.commit().await?)
        };
        self.exchange(server, renaming).await
    }

    pub async fn reopen(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let reopening = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Beside { former: serving, .. } | Observed::Installed { serving: Some(serving), .. } => self.open(connection, &serving).await,
            Observed::Installed { serving: None, .. } | Observed::Gone => Err(self.refused("is not on the server")),
        };
        self.advance(server, reopening).await
    }

    pub async fn settle(&self, server: &Instance<'_>) -> Result<Option<RestoredCopy>, PostgresError> {
        let settling = async |connection: &mut PgConnection, observed: Observed| {
            match observed {
                Observed::Beside { former, .. } => self.open(&mut *connection, &former).await?,
                observed @ Observed::Installed { .. } => return self.copy(observed),
                Observed::Gone => (),
            }
            let copy_name = self.copy_name();
            Target { name: &copy_name, .. }.discard(&mut *connection).await?;
            drop_database(connection, &copy_name).await.map(|()| None)
        };
        self.advance(server, settling).await
    }

    pub async fn undo(&self, server: &Instance<'_>) -> Result<(), PostgresError> { self.settle(server).await?.map_or(Ok(()), |_| Err(self.refused("already is the restored copy"))) }

    pub async fn forget(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let forgetting = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Beside { .. } => Err(self.refused("still is the one this restoration replaces")),
            Observed::Installed { .. } | Observed::Gone => drop_database(connection, &self.former_name()).await,
        };
        self.advance(server, forgetting).await
    }

    async fn exchange(&self, server: &Instance<'_>, work: impl AsyncFnOnce(&mut PgConnection, &Database, &RestoredCopy) -> Result<(), PostgresError>) -> Result<RestoredCopy, PostgresError> {
        const END_SESSIONS: &str = "WITH sessions AS (SELECT pid, pg_terminate_backend(pid) FROM pg_stat_activity WHERE datid = $1 AND backend_type = 'client backend')
            SELECT string_agg(pid::text, ', ') FROM sessions";
        let exchanging = async |connection: &mut PgConnection, observed: Observed| {
            let (former, copy) = match observed {
                Observed::Beside { former, copy: Some(copy) } => (former, copy),
                observed @ (Observed::Beside { copy: None, .. } | Observed::Installed { .. } | Observed::Gone) =>
                    return self.copy(observed)?.ok_or_else(|| self.refused("has no complete copy to serve")),
            };
            self.require_limit(&former)?;
            let working = async {
                self.limit_connections(&mut *connection, self.former, 0).await?;
                let ending = poll(server.drain, async || {
                    let sessions = sqlx::query_scalar::<_, Option<String>>(END_SESSIONS).bind(Oid(self.former)).fetch_one(&mut *connection).await?;
                    Ok(sessions.map_or(Ok(()), Err))
                });
                ending.await?.map_err(|sessions| self.refused(format_args!("has sessions still writing: {}", sessions.unwrap_or_default())))?;
                self.require_detached(&mut *connection).await?;
                work(&mut *connection, &former, &copy).await
            };
            match working.await {
                Err(refused) => PostgresError::cleaned(Err(refused), self.limit_connections(connection, self.former, former.limit).await),
                Ok(()) => Ok(copy),
            }
        };
        self.advance(server, exchanging).await
    }

    // --- [REFUSALS]

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database), reason) }

    // --- [OBSERVATION]

    async fn observe(&self, connection: &mut PgConnection) -> Result<Observed, PostgresError> {
        const DATABASES: &str =
            r#"SELECT oid, datname::text AS name, datconnlimit AS "limit", shobj_description(oid, 'pg_database') AS comment FROM pg_database WHERE oid = $1 OR datname IN ($2, $3)"#;
        let copy_name = self.copy_name();
        let databases = sqlx::query_as::<_, Database>(DATABASES).bind(Oid(self.former)).bind(&self.database).bind(&copy_name).fetch_all(connection).await?;
        let named = |name: &str| databases.iter().find(|database| database.name == name);
        let Some(former) = databases.iter().find(|database| database.oid == Oid(self.former)) else { return Ok(Observed::Gone) };
        match &former.name {
            name if *name == self.former_name() => Ok(Observed::Installed { serving: named(&self.database).cloned(), copy: former.copy() }),
            name if *name == self.database => Ok(Observed::Beside { former: former.clone(), copy: named(&copy_name).filter(|copy| copy.limit == 0).and_then(Database::copy) }),
            name => Err(self.refused(format_args!("was renamed to `{name}`"))),
        }
    }

    fn copy(&self, observed: Observed) -> Result<Option<RestoredCopy>, PostgresError> {
        match observed {
            Observed::Beside { copy, .. } | Observed::Installed { copy: copy @ Some(_), .. } => Ok(copy),
            Observed::Installed { copy: None, .. } => Err(self.refused(format_args!("already is the restored copy, whose report is gone from the comment of `{}`", self.former_name()))),
            Observed::Gone => Err(self.refused("no longer has its former data on the server")),
        }
    }

    fn require_limit(&self, former: &Database) -> Result<(), PostgresError> {
        [0, self.limit].contains(&former.limit).ok_or_else(|| self.refused(format_args!("had the connection limit {}, and has {}", self.limit, former.limit)))
    }

    async fn require_detached(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let attached = sqlx::query_scalar::<_, String>(
            "SELECT 'replication slot ' || slot_name FROM pg_replication_slots WHERE database = $1
             UNION ALL SELECT 'prepared transaction ' || gid FROM pg_prepared_xacts WHERE database = $1
             UNION ALL SELECT 'subscription ' || subname FROM pg_subscription WHERE subdbid = (SELECT oid FROM pg_database WHERE datname = $1) ORDER BY 1",
        );
        let attached = attached.bind(&self.database).fetch_all(connection).await?;
        attached.is_empty().ok_or_else(|| self.refused(format_args!("still has {}, which would stay with the retired database", attached.iter().format(", "))))
    }

    async fn open(&self, connection: &mut PgConnection, database: &Database) -> Result<(), PostgresError> {
        match (database.limit, database.oid) {
            (0, Oid(oid)) => self.limit_connections(connection, oid, self.limit).await,
            _ => Ok(()),
        }
    }

    async fn limit_connections(&self, connection: &mut PgConnection, oid: u32, limit: i32) -> Result<(), PostgresError> {
        let mut change = connection.begin().await?;
        execute(&mut change, format!("ALTER DATABASE {} CONNECTION LIMIT {limit}", identifier(&self.database))).await?;
        require_identity(&mut change, &self.database, oid).await?;
        Ok(change.commit().await?)
    }

    async fn advance<T>(&self, server: &Instance<'_>, change: impl AsyncFnOnce(&mut PgConnection, Observed) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let copy_name = self.copy_name();
        let advancing = async |connection: &mut PgConnection| {
            server.cluster(&mut *connection, Some(self.system)).await?;
            Target { name: &copy_name, .. }.reserve(&mut *connection, &self.database).await?;
            let observed = self.observe(&mut *connection).await?;
            Box::pin(change(connection, observed)).await
        };
        server.with_cluster(server.administrator.database, advancing).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LOADING]

impl Instance<'_> {
    pub async fn recover(&self, archive: impl AsyncRead + Unpin + Send + 'static, target: &str) -> Result<VerifiedRestore, PostgresError> {
        let recovering = async |connection: &mut PgConnection| {
            let recovery = Target { name: target, .. };
            let provisional = recovery.provisional();
            recovery.reserve(&mut *connection, target).await?;
            let exists = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1)").bind(target).fetch_one(&mut *connection).await?;
            let refusals = [
                (provisional.len() > MAX_IDENTIFIER_LENGTH).then(|| format!("needs a shorter name, at most {} bytes", MAX_IDENTIFIER_LENGTH + target.len() - provisional.len())),
                exists.then(|| "already exists".to_owned()),
            ];
            PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten())?;
            self.load(connection, (archive, None), recovery, None, None).await.map(|copy| copy.verified)
        };
        self.with_cluster(self.administrator.database, recovering).await
    }

    async fn load(
        &self,
        connection: &mut PgConnection,
        (mut archive, rows): (impl AsyncRead + Unpin + Send + 'static, Option<Session<'_>>),
        target: Target<'_>,
        recovered: Option<RecoveryEnd>,
        preparation: Option<&Preparation>,
    ) -> Result<RestoredCopy, PostgresError> {
        let (container, provisional) = (self.container, target.provisional());
        target.discard(&mut *connection).await?;
        let (manifest, destination) = ArchivedDatabase::read(&mut archive).await?.admit(&mut *connection, target.name, self).await?;
        let loading = async |administrator: Session<'_>| {
            administrator.receive(archive).await?;
            PostgresError::unless("server", shortage("its data", destination.beside_wal(manifest.bytes), container.free_bytes().await?))?;
            execute(&mut *connection, manifest.replica.create_roles(|role| destination.roles.contains_key(role))).await?;
            let filling = async {
                let limit = if target.is_closed { " CONNECTION LIMIT 0" } else { "" };
                execute(&mut *connection, format!("CREATE DATABASE {}{} ALLOW_CONNECTIONS false", identifier(&provisional), manifest.replica.create)).await?;
                let required = manifest.required_name();
                let database = required.unwrap_or(&provisional);
                let [created, loading, restored] = [provisional.as_str(), database, target.name].map(identifier);
                let rename = required.map_or_default(|_| format!("; ALTER DATABASE {created} RENAME TO {loading}"));
                execute(&mut *connection, format!("{}; ALTER DATABASE {created} ALLOW_CONNECTIONS true{limit}{rename}", comment_statement(&provisional, Some(&provisional)))).await?;
                let session = Session { database, ..administrator };
                let verified = manifest.restore(session, self.concurrency.get(), rows).await?;
                let prepared = OptionFuture::from(preparation.map(|preparation| preparation.apply(session))).await.transpose()?;
                let copy = RestoredCopy { verified, prepared, recovered, comment: manifest.comment().map(str::to_owned) };
                let comment = if target.is_closed { Some(copy.report()?) } else { copy.comment.clone() };
                self.rename(&mut *connection, &[database], format!("ALTER DATABASE {loading} RENAME TO {restored}; {}", comment_statement(target.name, comment.as_deref()))).await.map(|()| copy)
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

    async fn rename(&self, connection: &mut PgConnection, databases: &[&str], statement: String) -> Result<(), PostgresError> {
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

// --- [ADMISSION]

impl ArchivedDatabase {
    fn required_name(&self) -> Option<&'static str> { self.inventory.0.contains_key(&Object::Extension("pg_cron".to_owned())).then_some(CRON_DATABASE) }

    async fn admit(self, connection: &mut PgConnection, target: &str, server: &Instance<'_>) -> Result<(Self, Capabilities), PostgresError> {
        let reading = sqlx::query_scalar::<_, Json<Capabilities>>(Capabilities::QUERY).fetch_one(connection);
        let (container, unit) = (server.container, server.container.primary_name());
        let (capabilities, free) = join(reading, free_bytes(container.docker, &unit, [WORKING_DIRECTORY, container.data_directory])).await;
        let (Json(destination), [free_for_transfer, free_for_data]) = (capabilities?, free?);
        let archive = self.narrowed(&destination)?;
        let occupant = archive.required_name().and_then(|name| destination.databases.get(name));
        let is_foreign = |comment: &Option<String>| OwnershipComment::read(comment.as_deref(), server.owner).is_none();
        let unlike = archive.replica.roles.iter().filter(|(name, role)| destination.roles.get(*name).is_some_and(|comment| *comment != role.comment && is_foreign(comment)));
        let foreign = unlike.map(|(name, _)| name).join(", ");
        let [transfer_bytes, data_bytes] = [archive.compressed_bytes, archive.bytes].map(|bytes| destination.beside_wal(bytes));
        let refusals = [
            occupant.map(|comment| format!("needs the name `{CRON_DATABASE}` while it is restored, which {} holds", comment.as_deref().unwrap_or("another owner"))),
            (!foreign.is_empty()).then(|| format!("would give its data to {foreign}, which another owner manages here")),
            shortage("its archive", transfer_bytes, free_for_transfer),
            shortage("its data", data_bytes, free_for_data),
        ];
        PostgresError::unless(format_args!("database `{target}`"), refusals.into_iter().flatten()).map(|()| (archive, destination))
    }
}

// --- [STATEMENTS]

async fn require_identity(connection: &mut PgConnection, database: &str, oid: u32) -> Result<(), PostgresError> {
    let observed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND oid = $2)");
    let is_same = observed.bind(database).bind(Oid(oid)).fetch_one(connection).await?;
    is_same.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("is no longer the one with OID {oid}")))
}

async fn drop_database(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    Ok(execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?)
}

fn comment_statement(database: &str, comment: Option<&str>) -> String { format!("COMMENT ON DATABASE {} IS {}", identifier(database), comment.map_or_else(|| "NULL".to_owned(), literal)) }
