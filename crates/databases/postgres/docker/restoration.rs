use core::fmt::Display;
use std::collections::BTreeMap;
use std::io;

use futures::future::OptionFuture;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{Connection, FromRow, PgConnection, postgres::types::Oid};
use tokio::io::{AsyncRead, Empty};
use uuid::Uuid;

use super::exchange::{drop_database, identified, limit_connections, require_detached};
use super::preparation::{Preparation, Prepared};
use super::{Instance, loading::Target, manifest::ArchivedDatabase, programs::Session, recovery::RecoveryEnd};
use crate::backup::VerifiedRestore;
use crate::databases::Claim;
use crate::errors::PostgresError;
use crate::ownership::OwnershipComment;
use crate::server::{identifier, literal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Planned;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Staged {
    pub copy: RestoredCopy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Installed {
    pub copy: RestoredCopy,
}

pub impl(crate) trait Reversible {}

impl Reversible for Planned {}

impl Reversible for Staged {}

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
            ((Claim::Own, mark), _) => OwnershipComment { extensions: BTreeMap::new(), ..mark }.statement("DATABASE", database),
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
    Unstaged { former: Database },
    Staged { former: Database, copy: RestoredCopy },
    Installed { serving: Option<Database>, copy: Option<RestoredCopy> },
    Gone,
}

// --- [RESTORATION]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Restoration<S = Planned> {
    pub id: Uuid,
    pub system: u64,
    pub database: String,
    pub former: u32,
    pub limit: i32,
    pub stage: S,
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
                Some((Oid(former), limit)) => Ok(Self { id: Uuid::now_v7(), system, database: database.to_owned(), former, limit, stage: Planned }),
            }
        };
        server.with_session(server.administrator.database, observing).await
    }

    pub async fn run(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<Restoration<Installed>, PostgresError> {
        self.admit(server).await?;
        let installed = self.stage(server, archive, preparation).await?.install(server).await?;
        installed.reopen(server).await.map(|()| installed)
    }

    pub async fn stage(&self, server: &Instance<'_>, archive: impl AsyncRead + Unpin + Send + 'static, preparation: Option<&Preparation>) -> Result<Restoration<Staged>, PostgresError> {
        self.stage_contents(server, async || Ok((archive, None)), None, preparation).await
    }

    pub async fn staged(&self, server: &Instance<'_>) -> Result<Restoration<Staged>, PostgresError> { self.stage_contents(server, async || Err::<(Empty, _), _>(self.unstaged()), None, None).await }

    pub async fn settle(&self, server: &Instance<'_>) -> Result<Option<Restoration<Installed>>, PostgresError> {
        let is_undone = self.advance(server, async |connection: &mut PgConnection, observed: Observed| self.give_up(connection, observed).await).await?;
        if is_undone { Ok(None) } else { self.staged(server).await?.install(server).await.map(Some) }
    }

    pub(super) async fn stage_contents<'run, A: AsyncRead + Unpin + Send + 'static>(
        &self,
        server: &'run Instance<'_>,
        contents: impl AsyncFnOnce() -> Result<(A, Option<Session<'run>>), PostgresError>,
        recovered: Option<RecoveryEnd>,
        preparation: Option<&Preparation>,
    ) -> Result<Restoration<Staged>, PostgresError> {
        let finishing = async |database: Session<'_>, manifest: &ArchivedDatabase, verified: VerifiedRestore| {
            let prepared = OptionFuture::from(preparation.map(|preparation| preparation.apply(database))).await.transpose()?;
            let copy = RestoredCopy { verified, prepared, recovered, comment: manifest.comment().map(str::to_owned) };
            let report = copy.report()?;
            Ok::<_, PostgresError>((copy, Some(report)))
        };
        let staging = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Unstaged { .. } => {
                let (contents, copy_name, provisional) = (contents().await?, self.copy_name(), self.provisional_name());
                drop_database(&mut *connection, &copy_name).await?;
                let target = Target { name: &copy_name, provisional: &provisional, limit: Some(0), .. };
                server.load(connection, contents, target, finishing).await
            }
            Observed::Staged { copy, .. } | Observed::Installed { copy: Some(copy), .. } => Ok(copy),
            Observed::Installed { copy: None, .. } => Err(self.refused(format_args!("already is the restored copy, whose report is gone from the comment of `{}`", self.former_name()))),
            Observed::Gone => Err(self.gone()),
        };
        self.advance(server, staging).await.map(|copy| self.at(Staged { copy }))
    }
}

impl Restoration<Staged> {
    pub async fn close(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let closing = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Staged { former, .. } => self.with_closed(server, connection, &former, async |_| Ok(())).await,
            Observed::Unstaged { .. } => Err(self.unstaged()),
            Observed::Installed { .. } => Ok(()),
            Observed::Gone => Err(self.gone()),
        };
        self.advance(server, closing).await
    }

    pub async fn install(&self, server: &Instance<'_>) -> Result<Restoration<Installed>, PostgresError> {
        let installing = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Staged { former, copy } => {
                let exchanging = async |connection: &mut PgConnection| self.exchange(server, connection, &copy, former.comment.as_deref()).await;
                self.with_closed(server, connection, &former, exchanging).await
            }
            Observed::Unstaged { .. } => Err(self.unstaged()),
            Observed::Installed { .. } => Ok(()),
            Observed::Gone => Err(self.gone()),
        };
        self.advance(server, installing).await.map(|()| self.at(Installed { copy: self.stage.copy.clone() }))
    }

    pub async fn reopen(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let reopening = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Unstaged { former } | Observed::Staged { former, .. } => self.open(connection, &former).await,
            Observed::Installed { .. } => Err(self.installed()),
            Observed::Gone => Err(self.gone()),
        };
        self.advance(server, reopening).await
    }

    async fn with_closed(
        &self,
        server: &Instance<'_>,
        connection: &mut PgConnection,
        former: &Database,
        work: impl AsyncFnOnce(&mut PgConnection) -> Result<(), PostgresError>,
    ) -> Result<(), PostgresError> {
        self.require_limit(former)?;
        let identity = (self.database.as_str(), self.former);
        let working = async {
            server.close_database(&mut *connection, identity).await?;
            require_detached(&mut *connection, &self.database).await?;
            work(&mut *connection).await
        };
        let outcome = working.await;
        match outcome {
            Err(refused) => PostgresError::cleaned(Err(refused), limit_connections(connection, identity, former.limit).await),
            Ok(()) => Ok(()),
        }
    }

    async fn exchange(&self, server: &Instance<'_>, connection: &mut PgConnection, copy: &RestoredCopy, replaced: Option<&str>) -> Result<(), PostgresError> {
        let (copy_name, former_name) = (self.copy_name(), self.former_name());
        let [staged, former, serving] = [&copy_name, &former_name, &self.database].map(|name| identifier(name));
        let exchanged = format!(
            "ALTER DATABASE {serving} RENAME TO {former}; ALTER DATABASE {staged} RENAME TO {serving}; COMMENT ON DATABASE {former} IS {}; {}",
            literal(&copy.report()?),
            copy.comment_statement(&self.database, replaced, server.owner)
        );
        let mut transaction = connection.begin().await?;
        server.rename(&mut transaction, &[&self.database, &copy_name], exchanged).await?;
        identified(&mut transaction, (&former_name, self.former)).await?;
        Ok(transaction.commit().await?)
    }
}

impl Restoration<Installed> {
    pub async fn reopen(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let reopening = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Installed { serving: Some(serving), .. } => self.open(connection, &serving).await,
            Observed::Installed { serving: None, .. } => Err(self.refused("is not on the server")),
            Observed::Unstaged { .. } | Observed::Staged { .. } => Err(self.serving()),
            Observed::Gone => Err(self.gone()),
        };
        self.advance(server, reopening).await
    }

    pub async fn forget(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let forgetting = async |connection: &mut PgConnection, observed: Observed| match observed {
            Observed::Installed { .. } => drop_database(connection, &self.former_name()).await,
            Observed::Unstaged { .. } | Observed::Staged { .. } => Err(self.serving()),
            Observed::Gone => Ok(()),
        };
        self.advance(server, forgetting).await
    }
}

impl<S: Reversible> Restoration<S> {
    pub async fn admit(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let admitting = async |connection: &mut PgConnection| {
            server.cluster(&mut *connection, Some(self.system)).await?;
            match self.observe(&mut *connection).await? {
                Observed::Unstaged { former } | Observed::Staged { former, .. } => {
                    self.require_limit(&former)?;
                    require_detached(connection, &self.database).await
                }
                Observed::Installed { .. } => Ok(()),
                Observed::Gone => Err(self.gone()),
            }
        };
        server.with_cluster(server.administrator.database, admitting).await
    }

    pub async fn undo(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let is_undone = self.advance(server, async |connection: &mut PgConnection, observed: Observed| self.give_up(connection, observed).await).await?;
        is_undone.ok_or_else(|| self.installed())
    }

    async fn give_up(&self, connection: &mut PgConnection, observed: Observed) -> Result<bool, PostgresError> {
        match observed {
            Observed::Unstaged { former } | Observed::Staged { former, .. } => self.open(&mut *connection, &former).await?,
            Observed::Installed { .. } => return Ok(false),
            Observed::Gone => (),
        }
        self.discard(connection).await.map(|()| true)
    }

    async fn discard(&self, connection: &mut PgConnection) -> Result<(), PostgresError> {
        let (copy_name, provisional) = (self.copy_name(), self.provisional_name());
        Target { name: &copy_name, provisional: &provisional, .. }.discard(&mut *connection).await?;
        drop_database(connection, &copy_name).await
    }
}

impl<S> Restoration<S> {
    fn at<T>(&self, stage: T) -> Restoration<T> {
        let Self { id, system, database, former, limit, .. } = self;
        Restoration { id: *id, system: *system, database: database.clone(), former: *former, limit: *limit, stage }
    }

    // --- [NAMES]

    pub fn copy_name(&self) -> String { format!("copy_{}", self.id.simple()) }

    pub fn former_name(&self) -> String { format!("former_{}", self.id.simple()) }

    fn provisional_name(&self) -> String { format!("partial_{}", self.id.simple()) }

    // --- [REFUSALS]

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("database `{}`", self.database), reason) }

    fn unstaged(&self) -> PostgresError { self.refused("has no complete copy to serve") }

    fn serving(&self) -> PostgresError { self.refused("still is the one this restoration replaces") }

    fn installed(&self) -> PostgresError { self.refused("already is the restored copy") }

    fn gone(&self) -> PostgresError { self.refused("no longer has its former data on the server") }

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
            name if *name == self.database => Ok(match named(&copy_name).filter(|copy| copy.limit == 0).and_then(Database::copy) {
                Some(copy) => Observed::Staged { former: former.clone(), copy },
                None => Observed::Unstaged { former: former.clone() },
            }),
            name => Err(self.refused(format_args!("was renamed to `{name}`"))),
        }
    }

    fn require_limit(&self, former: &Database) -> Result<(), PostgresError> {
        [0, self.limit].contains(&former.limit).ok_or_else(|| self.refused(format_args!("had the connection limit {}, and has {}", self.limit, former.limit)))
    }

    async fn open(&self, connection: &mut PgConnection, database: &Database) -> Result<(), PostgresError> {
        match (database.limit, database.oid) {
            (0, Oid(oid)) => limit_connections(connection, (&self.database, oid), self.limit).await,
            _ => Ok(()),
        }
    }

    async fn advance<T>(&self, server: &Instance<'_>, change: impl AsyncFnOnce(&mut PgConnection, Observed) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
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
