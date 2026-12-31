use core::fmt::Display;
use std::io;

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{Connection, FromRow, PgConnection, postgres::types::Oid};
use tokio::io::AsyncRead;
use uuid::Uuid;

use super::preparation::{Preparation, Prepared};
use super::{Instance, loading::Target, manifest::ArchivedDatabase, programs::Session, recovery::RecoveryEnd};
use crate::backup::VerifiedRestore;
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::ownership::OwnershipComment;
use crate::server::{execute, identifier, literal, poll};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [COPY]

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

    fn comment_statement(&self, database: &str, replaced: Option<&str>, owner: &str) -> String {
        let (archived, (former, _)) = (OwnershipComment::decode(self.comment.as_deref(), owner), OwnershipComment::decode(replaced, owner));
        match (archived, former) {
            ((Claim::Own, mark), _) => mark.statement("DATABASE", database),
            ((Claim::Nobody | Claim::Another, _), Claim::Own) => OwnershipComment::new(owner).statement("DATABASE", database),
            ((Claim::Nobody | Claim::Another, _), Claim::Nobody | Claim::Another) => format!("COMMENT ON DATABASE {} IS {}", identifier(database), replaced.map_or_else(|| "NULL".to_owned(), literal)),
        }
    }
}

// --- [OBSERVATION]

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
    Beside { former: Database, copy: Option<RestoredCopy> },
    Installed { serving: Option<Database>, copy: Option<RestoredCopy> },
}

// --- [RESTORATION]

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

    pub async fn run(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<RestoredCopy, PostgresError> {
        self.admit(server).await?;
        self.stage(server, archive, preparation).await?;
        let installed = self.install(server).await?;
        self.reopen(server).await.map(|()| installed)
    }

    pub async fn admit(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let admitting = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Beside { former, .. } => {
                self.require_limit(&former)?;
                self.require_detached(connection).await
            }
            Observed::Installed { .. } => Ok(()),
        };
        self.advance(server, admitting).await
    }

    // --- [COPY]

    pub async fn stage(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<RestoredCopy, PostgresError> {
        self.stage_contents(server, async || Ok((archive, None)), None, preparation).await
    }

    pub async fn staged(&self, server: &Instance<'_>) -> Result<RestoredCopy, PostgresError> { self.copied(server).await?.ok_or_else(|| self.unstaged()) }

    pub(super) async fn copied(&self, server: &Instance<'_>) -> Result<Option<RestoredCopy>, PostgresError> {
        self.advance(server, async |_: &mut PgConnection, observed: Observed| self.copy(observed)).await
    }

    pub(super) async fn stage_contents<'run, A: AsyncRead + Unpin + Send + 'static>(
        &self,
        server: &'run Instance<'_>,
        contents: impl AsyncFnOnce() -> Result<(A, Option<Session<'run>>), PostgresError>,
        recovered: Option<RecoveryEnd>,
        preparation: Option<&Preparation>,
    ) -> Result<RestoredCopy, PostgresError> {
        let finishing = async |database: Session<'_>, manifest: &ArchivedDatabase, verified: VerifiedRestore| {
            let prepared = OptionFuture::from(preparation.map(|preparation| preparation.apply(database))).await.transpose()?;
            let copy = RestoredCopy { verified, prepared, recovered, comment: manifest.comment().map(str::to_owned) };
            let report = copy.report()?;
            Ok::<_, PostgresError>((copy, Some(report)))
        };
        let staging = async |connection: &mut PgConnection, observed: Observed| match self.copy(observed)? {
            Some(copy) => Ok(copy),
            None => {
                let (contents, copy_name, provisional) = (contents().await?, self.copy_name(), self.provisional_name());
                drop_database(&mut *connection, &copy_name).await?;
                let target = Target { name: &copy_name, provisional: &provisional, limit: Some(0), .. };
                server.load(connection, contents, target, finishing).await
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
                "ALTER DATABASE {serving} RENAME TO {retired}; ALTER DATABASE {staged} RENAME TO {serving}; COMMENT ON DATABASE {retired} IS {}; {}",
                literal(&copy.report()?),
                copy.comment_statement(&self.database, former.comment.as_deref(), server.owner)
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
            Observed::Installed { serving: None, .. } => Err(self.refused("is not on the server")),
        };
        self.advance(server, reopening).await
    }

    pub async fn settle(&self, server: &Instance<'_>) -> Result<Option<RestoredCopy>, PostgresError> { if self.give_up(server).await? { Ok(None) } else { self.install(server).await.map(Some) } }

    pub async fn undo(&self, server: &Instance<'_>) -> Result<(), PostgresError> { self.give_up(server).await?.ok_or_else(|| self.refused("already is the restored copy")) }

    pub async fn forget(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let forgetting = async |connection: &mut PgConnection, observed: Option<Observed>| match observed {
            Some(Observed::Beside { .. }) => Err(self.refused("still is the one this restoration replaces")),
            Some(Observed::Installed { .. }) | None => drop_database(connection, &self.former_name()).await,
        };
        self.reserved(server, forgetting).await
    }

    async fn give_up(&self, server: &Instance<'_>) -> Result<bool, PostgresError> {
        let undoing = async |connection: &mut PgConnection, observed: Option<Observed>| {
            match observed {
                Some(Observed::Beside { former, .. }) => self.open(&mut *connection, &former).await?,
                Some(Observed::Installed { .. }) => return Ok(false),
                None => (),
            }
            let (copy_name, provisional) = (self.copy_name(), self.provisional_name());
            Target { name: &copy_name, provisional: &provisional, .. }.discard(&mut *connection).await?;
            drop_database(connection, &copy_name).await.map(|()| true)
        };
        self.reserved(server, undoing).await
    }

    async fn exchange(&self, server: &Instance<'_>, work: impl AsyncFnOnce(&mut PgConnection, &Database, &RestoredCopy) -> Result<(), PostgresError>) -> Result<RestoredCopy, PostgresError> {
        const END_SESSIONS: &str = "WITH sessions AS (SELECT pid, pg_terminate_backend(pid) FROM pg_stat_activity WHERE datid = $1 AND backend_type = 'client backend')
            SELECT string_agg(pid::text, ', ') FROM sessions";
        let exchanging = async |connection: &mut PgConnection, observed: Observed| {
            let (former, copy) = match observed {
                Observed::Beside { former, copy: Some(copy) } => (former, copy),
                observed @ (Observed::Beside { copy: None, .. } | Observed::Installed { .. }) => return self.copy(observed)?.ok_or_else(|| self.unstaged()),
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

    // --- [NAMES]

    pub fn copy_name(&self) -> String { format!("copy_{}", self.id.simple()) }

    pub fn former_name(&self) -> String { format!("former_{}", self.id.simple()) }

    fn provisional_name(&self) -> String { format!("partial_{}", self.id.simple()) }

    // --- [REFUSALS]

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database), reason) }

    fn unstaged(&self) -> PostgresError { self.refused("has no complete copy to serve") }

    // --- [OBSERVATION]

    async fn observe(&self, connection: &mut PgConnection) -> Result<Option<Observed>, PostgresError> {
        const DATABASES: &str =
            r#"SELECT oid, datname::text AS name, datconnlimit AS "limit", shobj_description(oid, 'pg_database') AS comment FROM pg_database WHERE oid = $1 OR datname IN ($2, $3)"#;
        let copy_name = self.copy_name();
        let databases = sqlx::query_as::<_, Database>(DATABASES).bind(Oid(self.former)).bind(&self.database).bind(&copy_name).fetch_all(connection).await?;
        let named = |name: &str| databases.iter().find(|database| database.name == name);
        let Some(former) = databases.iter().find(|database| database.oid == Oid(self.former)) else { return Ok(None) };
        match &former.name {
            name if *name == self.former_name() => Ok(Some(Observed::Installed { serving: named(&self.database).cloned(), copy: former.copy() })),
            name if *name == self.database => Ok(Some(Observed::Beside { former: former.clone(), copy: named(&copy_name).filter(|copy| copy.limit == 0).and_then(Database::copy) })),
            name => Err(self.refused(format_args!("was renamed to `{name}`"))),
        }
    }

    fn copy(&self, observed: Observed) -> Result<Option<RestoredCopy>, PostgresError> {
        match observed {
            Observed::Beside { copy, .. } | Observed::Installed { copy: copy @ Some(_), .. } => Ok(copy),
            Observed::Installed { copy: None, .. } => Err(self.refused(format_args!("already is the restored copy, whose report is gone from the comment of `{}`", self.former_name()))),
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
        let present = async |connection: &mut PgConnection, observed: Option<Observed>| change(connection, observed.ok_or_else(|| self.refused("no longer has its former data on the server"))?).await;
        self.reserved(server, present).await
    }

    async fn reserved<T>(&self, server: &Instance<'_>, change: impl AsyncFnOnce(&mut PgConnection, Option<Observed>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let provisional = self.provisional_name();
        let advancing = async |connection: &mut PgConnection| {
            server.cluster(&mut *connection, Some(self.system)).await?;
            Target { name: &self.database, provisional: &provisional, .. }.reserve(&mut *connection).await?;
            let observed = self.observe(&mut *connection).await?;
            Box::pin(change(connection, observed)).await
        };
        server.with_cluster(server.administrator.database, advancing).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn require_identity(connection: &mut PgConnection, database: &str, oid: u32) -> Result<(), PostgresError> {
    let observed = sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT FROM pg_database WHERE datname = $1 AND oid = $2)");
    let is_same = observed.bind(database).bind(Oid(oid)).fetch_one(connection).await?;
    is_same.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("is no longer the one with OID {oid}")))
}

async fn drop_database(connection: &mut PgConnection, database: &str) -> Result<(), PostgresError> {
    Ok(execute(connection, format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", identifier(database))).await?)
}
