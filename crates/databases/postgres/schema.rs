use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use secrecy::SecretString;
use sqlx::types::Json;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, HazardKind, Lock};
use crate::connection::{LOCK_TIMEOUT, MAINTENANCE_SETTINGS};
use crate::databases::{Database, DatabaseChange};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub changes: Changes,
    pub locks: Result<Vec<Lock>, String>,
    pub(crate) desired: Catalog,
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
    fn compare(&self, (database, _): (&str, &str), _: &[(PathBuf, Vec<u8>)], _: &[ExtensionChange], _: &BTreeSet<HazardKind>) -> core::future::Ready<Result<Comparison, PostgresError>> {
        core::future::ready(Err(PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone")))
    }
}

impl Server<'_> {
    pub(crate) async fn catalog(&self, database: &str) -> Result<Catalog, PostgresError> {
        self.endpoints.with_session(database, async |connection| Ok(Catalog::read(connection, self.reserved_schemas, None).await?)).await
    }

    pub(crate) async fn compared(&self, change: DatabaseChange, held: Option<&Database>, extensions: &[ExtensionChange], is_changing: bool) -> Result<Option<DatabaseChange>, PostgresError> {
        match (change, held) {
            (DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, compared: None }, Some(held)) => {
                let compared = match self.compare((&database, &roles.owner), &files, extensions, &allowed_hazards).await {
                    Ok(found) if found.changes.is_empty() && held.schema.digest() == Some(&digest) => return Ok(None),
                    Err(failure) if is_changing && !matches!(failure, PostgresError::Hazards { .. }) => Err(Report::new(failure).to_string()),
                    compared => Ok(Box::new(compared?)),
                };
                Ok(Some(DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, compared: Some(compared) }))
            }
            (settled, _) => Ok(Some(settled)),
        }
    }

    pub(crate) async fn apply_schema<'credentials>(&self, change: &DatabaseChange, credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> Result<(), PostgresError> {
        let DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, compared } = change else { return Ok(()) };
        let owner = roles.owner.as_str();
        let password = credential(owner).ok_or_else(|| PostgresError::refused(format_args!("role `{owner}`"), "has no recorded password"))?;
        let read;
        let wanted = match compared {
            Some(Ok(compared)) => &compared.desired,
            Some(Err(_)) | None => {
                read = Box::pin(self.compare((database, owner), files, &[], allowed_hazards)).await?;
                &read.desired
            }
        };
        let Changes { before, together, online, .. } = self.catalog(database).await?.changes(wanted, database, allowed_hazards)?;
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
        let remaining = self.catalog(database).await?.changes(wanted, database, allowed_hazards)?;
        remaining.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {remaining}")))?;
        self.record_schema_digest(database, roles, digest).await
    }
}
