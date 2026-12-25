#[cfg(not(feature = "docker"))]
use core::future::{Ready, ready};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use futures::future::OptionFuture;
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, Lock, Online};
use crate::connection::{execute, milliseconds};
use crate::databases::{Database, DatabaseChange};
use crate::errors::PostgresError;
use crate::extensions::ExtensionChange;
use crate::hazards::HazardKind;
use crate::installation::LOCK_TIMEOUT;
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

    fn sql(self) -> impl Iterator<Item = (&'files PathBuf, &'files Vec<u8>)> { self.files.iter().filter(|(path, _)| is_sql(path)) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparison {
    pub changes: Changes,
    pub locks: Result<Vec<Lock>, String>,
    pub(crate) desired: Catalog,
}

#[derive(Debug, Clone, Copy, derive_more::From)]
pub enum Desired<'files> {
    Declared(Declaration<'files>),
    #[from(skip)]
    Applied(&'files str),
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Pending<'plan> {
    pub(crate) extensions: &'plan [ExtensionChange],
    pub(crate) settings: Option<&'plan BTreeMap<String, String>>,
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
                Err(error) => error.io_error().is_none_or(|source| source.kind() != io::ErrorKind::NotFound) || error.path().is_none_or(is_sql),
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
    let digest = pieces.into_iter().fold(Sha256::new(), |digest, piece| digest.chain_update((piece.as_ref().len() as u64).to_be_bytes()).chain_update(piece));
    hex::encode(digest.finalize())
}

// --- [RECONCILIATION]

impl Catalog {
    pub(crate) const QUERY: &str = include_str!("schema/catalog.sql");

    pub(crate) const SETTINGS: &str = "SET LOCAL search_path = ''; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; SET LOCAL intervalstyle = 'postgres'; \
        SET LOCAL bytea_output = 'hex'; SET LOCAL extra_float_digits = 1";

    pub(crate) async fn read(connection: &mut PgConnection, reserved_schemas: &[&str], schema: Option<&str>) -> Result<Self, sqlx::Error> {
        let mut transaction = connection.begin().await?;
        sqlx::raw_sql(Self::SETTINGS).execute(&mut *transaction).await?;
        let Json(catalog) = sqlx::query_scalar(Self::QUERY).bind(reserved_schemas).bind(schema).fetch_one(&mut *transaction).await?;
        transaction.rollback().await?;
        Ok(catalog)
    }
}

#[cfg(not(feature = "docker"))]
impl Server<'_> {
    fn compare(&self, database: &str, _: &str, _: &[(PathBuf, Vec<u8>)], _: &BTreeSet<HazardKind>, _: Option<(Pending<'_>, Option<&str>)>) -> Ready<Result<Option<Comparison>, PostgresError>> {
        self.incomparable(database)
    }

    fn remaining(&self, database: &str, _: &Catalog, _: &BTreeSet<HazardKind>) -> Ready<Result<(Changes, String), PostgresError>> { self.incomparable(database) }

    fn formats(&self, database: &str, _: &str) -> Ready<Result<String, PostgresError>> { self.incomparable(database) }

    #[expect(clippy::unused_self, reason = "The server's container supplies it with `docker`")]
    fn incomparable<T>(&self, database: &str) -> Ready<Result<T, PostgresError>> {
        ready(Err(PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone")))
    }
}

impl Server<'_> {
    pub(crate) async fn compared(&self, mut change: DatabaseChange, held: Option<&Database>, pending: Pending<'_>, is_early: bool) -> Result<Option<DatabaseChange>, PostgresError> {
        if let (DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, compared, .. }, Some(held)) = (&mut change, held) {
            let known = held.schema_basis.as_deref().filter(|_| held.schema.digest() == Some(digest.as_str()));
            *compared = match self.compare(database, &roles.owner, files, allowed_hazards, Some((pending, known))).await {
                Ok(None) => return Ok(None),
                Ok(Some(found)) => Some(Ok(Box::new(found))),
                Err(failure) if is_early && !matches!(failure, PostgresError::Hazards { .. } | PostgresError::Database(_) | PostgresError::Independent(_)) =>
                    Some(Err(Report::new(failure).to_string())),
                Err(failure) => return Err(failure),
            };
        }
        Ok(Some(change))
    }

    pub(crate) async fn apply_schema<'credentials>(&self, change: &DatabaseChange, credential: &(dyn Fn(&str) -> Option<&'credentials SecretString> + Sync)) -> Result<(), PostgresError> {
        let DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, compared } = change else { return Ok(()) };
        let owner = roles.owner.as_str();
        let password = credential(owner).ok_or_else(|| PostgresError::refused(format_args!("role `{owner}`"), "has no recorded password"))?;
        let planned = compared.as_ref().and_then(|planned| planned.as_deref().ok());
        let evaluated = match planned {
            Some(_) => None,
            None => Box::pin(self.compare(database, owner, files, allowed_hazards, None)).await?,
        };
        let comparison = planned.or(evaluated.as_ref());
        let Comparison { desired, .. } = comparison.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), "was not compared with its declared schema"))?;
        let (changes, basis) = self.remaining(database, desired, allowed_hazards).await?;
        let changing = (!changes.is_empty()).then(|| self.change_schema((owner, password), database, &changes, *lock_timeout));
        let applied = OptionFuture::from(changing).await.transpose();
        let reconnected = self.endpoints.reconnect_pooler(Some(database), Duration::ZERO).await;
        let recorded = match applied? {
            None => basis,
            Some(()) => {
                let (remaining, settled) = self.remaining(database, desired, allowed_hazards).await?;
                remaining.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {remaining}")))?;
                settled
            }
        };
        reconnected?;
        self.record_schema(database, roles, (digest, recorded)).await
    }

    async fn change_schema(&self, (owner, password): (&str, &SecretString), database: &str, changes: &Changes, lock_timeout: Duration) -> Result<(), PostgresError> {
        let formats = self.formats(database, owner).await?;
        let bounded = format!("SET LOCAL lock_timeout = {}; ", milliseconds(lock_timeout));
        let options = self.endpoints.maintaining(owner, password, (database, Duration::ZERO))?.options([("check_function_bodies", "off")]).extra_float_digits(None);
        let changing = self.endpoints.opened(options, async |connection| {
            let run = async |held: &mut PgConnection, bound: &str, statement: &String| {
                let ran = execute(held, format!("{bound}{statement}")).await;
                ran.map_err(|source| PostgresError::SchemaApply { database: database.to_owned(), statement: statement.clone(), source: Box::new(source.into()) })
            };
            execute(connection, formats).await?;
            for statement in &changes.before {
                run(connection, "", statement).await?;
            }
            for statements in &changes.transactions {
                let mut transaction = connection.begin().await?;
                for statement in statements {
                    run(&mut transaction, &bounded, statement).await?;
                }
                transaction.commit().await?;
            }
            for Online { statement, blocks } in &changes.online {
                run(connection, if *blocks { &bounded } else { "" }, statement).await?;
            }
            Ok(())
        });
        changing.await
    }
}
