use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use secrecy::SecretString;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, HazardKind};
use crate::connection::{LOCK_TIMEOUT, MAINTENANCE_SETTINGS};
use crate::databases::DatabaseChange;
use crate::errors::PostgresError;
use crate::server::Server;

// --- [MODULES] -------------------------------------------------------------------------

pub mod changes;
pub mod installation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Declaration<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    pub allowed_hazards: &'files BTreeSet<HazardKind>,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
}

impl<'files> Declaration<'files> {
    pub fn ordered(self) -> impl Iterator<Item = Result<(&'files PathBuf, &'files Vec<u8>), &'files PathBuf>> {
        self.sql().map(|(path, bytes)| (path.extension() == Some(OsStr::new("sql")) && path.parent() == Some(Path::new(""))).then_some((path, bytes)).ok_or(path))
    }

    #[must_use]
    pub fn digest(self) -> String { digest(self.sql().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes])) }

    #[must_use]
    pub fn approval_digest(self) -> String {
        let content = self.digest();
        digest(core::iter::once(content).chain(self.allowed_hazards.iter().map(ToString::to_string)))
    }

    fn sql(self) -> impl Iterator<Item = (&'files PathBuf, &'files Vec<u8>)> { self.files.iter().filter(|(path, _)| is_sql(path)) }
}

#[derive(Debug, Clone, Copy, derive_more::From)]
pub enum Desired<'files> {
    Declared(Declaration<'files>),
    #[from(skip)]
    Applied(&'files str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn read(folder: &Path) -> Result<BTreeMap<PathBuf, Vec<u8>>, PostgresError> {
    let root = folder.to_owned();
    tokio::task::spawn_blocking(move || {
        fs_err::read_dir(&root)?;
        WalkDir::new(&root)
            .follow_links(true)
            .into_iter()
            .filter_entry(|entry| entry.depth() == 0 || entry.file_name() != ".git")
            .filter(|entry| match entry {
                Ok(entry) => entry.file_type().is_file() && is_sql(entry.path()),
                Err(error) => {
                    let is_absent = error.io_error().is_some_and(|source| source.kind() == io::ErrorKind::NotFound);
                    !(is_absent && error.path().is_some_and(|path| !is_sql(path) && fs_err::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink())))
                }
            })
            .map(|entry| {
                let entry = entry.map_err(io::Error::from)?;
                let relative = entry.path().strip_prefix(&root).map_err(io::Error::other)?.to_path_buf();
                Ok((relative, fs_err::read(entry.path())?))
            })
            .collect()
    })
    .await
    .map_err(io::Error::from)?
}

fn is_sql(path: &Path) -> bool { path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("sql")) }

pub(crate) fn digest(pieces: impl IntoIterator<Item = impl AsRef<[u8]>>) -> String {
    let digest = pieces.into_iter().fold(Hash::new(), |mut digest, piece| {
        digest.update((piece.as_ref().len() as u64).to_be_bytes());
        digest.update(piece);
        digest
    });
    hex::encode(digest.finalize())
}

pub(crate) const fn milliseconds(duration: Duration) -> u128 { duration.as_nanos().div_ceil(Duration::from_millis(1).as_nanos()) }

// --- [RECONCILIATION]

impl Catalog {
    pub(crate) const QUERY: &str = include_str!("schema/catalog.sql");

    pub(crate) async fn read(connection: &mut PgConnection, reserved_schemas: &[&str], schema: Option<&str>) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql("SET LOCAL search_path = ''").execute(&mut *transaction).await?;
        let Json(catalog) = sqlx::query_scalar(Self::QUERY).bind(reserved_schemas).bind(schema).fetch_one(&mut *transaction).await?;
        transaction.rollback().await?;
        Ok(catalog)
    }
}

#[cfg(not(feature = "docker"))]
impl Server<'_> {
    #[expect(clippy::unused_self, reason = "The server's container supplies it with `docker`")]
    fn declared(&self, (database, _): (&str, &str), _: &[(PathBuf, Vec<u8>)]) -> core::future::Ready<Result<Catalog, PostgresError>> {
        core::future::ready(Err(PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone")))
    }
}

impl Server<'_> {
    async fn schema_changes(&self, database: &str, desired: &Catalog, allowed: &BTreeSet<HazardKind>) -> Result<Changes, PostgresError> {
        let live = self.endpoints.with_session(database, async |connection| Ok(Catalog::read(connection, self.reserved_schemas, None).await?));
        live.await?.changes(desired, database, allowed)
    }

    pub(crate) async fn compared(&self, change: DatabaseChange, (is_ready, recorded): (bool, Option<&str>)) -> Result<Option<DatabaseChange>, PostgresError> {
        match change {
            DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, desired: None } if is_ready => {
                let desired = self.declared((&database, &roles.owner), &files).await?;
                let is_current = self.schema_changes(&database, &desired, &allowed_hazards).await?.is_empty() && recorded == Some(&digest);
                Ok((!is_current).then_some(DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, desired: Some(desired) }))
            }
            settled => Ok(Some(settled)),
        }
    }

    pub(crate) async fn apply_schema<'credentials>(&self, change: &DatabaseChange, credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> Result<(), PostgresError> {
        let DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, desired } = change else { return Ok(()) };
        let owner = roles.owner.as_str();
        let password = credential(owner).ok_or_else(|| PostgresError::refused(format_args!("role `{owner}`"), "has no recorded password"))?;
        let compared;
        let wanted = match desired {
            Some(wanted) => wanted,
            None => {
                compared = Box::pin(self.declared((database, owner), files)).await?;
                &compared
            }
        };
        let Changes { before, together, online } = self.schema_changes(database, wanted, allowed_hazards).await?;
        let options = self.endpoints.login(owner, password, database)?.options(MAINTENANCE_SETTINGS.iter().copied());
        let options = options.options([("lock_timeout", format!("{}ms", milliseconds(*lock_timeout))), ("check_function_bodies", "off".to_owned())]);
        let applied = self.endpoints.opened((self.endpoints.server, options), (owner, database), async |connection| {
            let run = async |held: &mut PgConnection, statement: &String| {
                let ran = sqlx::raw_sql(AssertSqlSafe(statement.as_str())).execute(held).await;
                ran.map(drop).map_err(|source| PostgresError::SchemaApply { database: database.clone(), statement: statement.clone(), source: Box::new(source.into()) })
            };
            for statement in &before {
                run(connection, statement).await?;
            }
            let mut transaction = connection.begin().await?;
            for statement in &together {
                run(&mut transaction, statement).await?;
            }
            transaction.commit().await?;
            for statement in &online {
                run(connection, statement).await?;
            }
            Ok(())
        });
        applied.await?;
        let remaining = self.schema_changes(database, wanted, allowed_hazards).await?;
        remaining.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {remaining}")))?;
        self.record_schema_digest(database, roles, digest).await
    }
}
