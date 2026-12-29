#[cfg(not(feature = "docker"))]
use core::future::{Ready, ready};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{error::Report, ffi::OsStr, io, sync::Arc};

use secrecy::SecretString;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, types::Json};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, Lock, Step};
use crate::connection::{Server, execute, milliseconds};
use crate::databases::{Database, DeclaredSchema};
use crate::{errors::PostgresError, extensions::ExtensionChange, hazards::HazardKind, installation::LOCK_TIMEOUT, maintenance::change};

// --- [MODULES] -------------------------------------------------------------------------

pub mod changes;
pub mod installation;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Declaration<'files> {
    pub files: &'files BTreeMap<PathBuf, Vec<u8>>,
    pub allowed_hazards: &'files BTreeSet<HazardKind>,
    pub lock_timeout: Duration = LOCK_TIMEOUT,
    pub reviewed: Option<&'files Reviewed> = None,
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
    pub observed_basis: String,
    pub declared_basis: String,
    pub(crate) desired: Catalog,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reviewed {
    Initial,
    Changes { creating: bool, changes: Arc<Changes>, locks: Arc<[Lock]> },
}

#[derive(Debug, Clone, Copy, derive_more::From)]
pub enum Desired<'files> {
    Declared(Declaration<'files>),
    #[from(skip)]
    Applied(&'files str),
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Pending<'plan> {
    pub(crate) creating: bool,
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
    fn compare_schema(&self, database: &str, _: &DeclaredSchema, _: Option<(Pending<'_>, Option<&str>)>) -> Ready<Result<Option<Comparison>, PostgresError>> { self.requires_docker(database) }

    fn remaining_schema_changes(&self, database: &str, _: &Catalog, _: &DeclaredSchema) -> Ready<Result<(Changes, (String, String)), PostgresError>> { self.requires_docker(database) }

    fn session_format_settings(&self, database: &str, _: &str) -> Ready<Result<String, PostgresError>> { self.requires_docker(database) }

    #[expect(clippy::unused_self, reason = "The server's container supplies it with `docker`")]
    fn requires_docker<T>(&self, database: &str) -> Ready<Result<T, PostgresError>> {
        ready(Err(PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone")))
    }
}

impl Server<'_> {
    pub(crate) async fn plan_schema(&self, database: &str, mut change: DeclaredSchema, held: Option<&Database>, pending: Pending<'_>, is_early: bool) -> Result<Option<DeclaredSchema>, PostgresError> {
        if pending.creating && matches!(change.reviewed, Some(Reviewed::Changes { creating: false, .. })) {
            return Err(PostgresError::refused(format_args!("database `{database}`"), "its creation was outside the reviewed changes"));
        }
        let known = held.filter(|held| held.schema.digest() == Some(change.digest.as_str())).and_then(|held| held.schema_basis.as_deref());
        change.compared = match self.compare_schema(database, &change, Some((pending, known))).await {
            Ok(None) => return Ok(None),
            Ok(Some(found)) => Some(Ok(Box::new(found))),
            Err(failure)
                if !pending.creating
                    && is_early
                    && change.reviewed.is_none()
                    && !matches!(failure, PostgresError::ClusterMismatch { .. } | PostgresError::Hazards { .. } | PostgresError::Database(_) | PostgresError::Independent(_)) =>
                Some(Err(Report::new(failure).to_string())),
            Err(failure) => return Err(failure),
        };
        Ok(Some(change))
    }

    pub(crate) async fn apply_schema(&self, database: &str, change: &DeclaredSchema, password: &SecretString) -> Result<(), PostgresError> {
        let DeclaredSchema { roles, digest, lock_timeout, compared, .. } = change;
        let owner = roles.owner.as_str();
        let planned = compared.as_ref().and_then(|planned| planned.as_deref().ok());
        let evaluated = match planned {
            Some(_) => None,
            None => Box::pin(self.compare_schema(database, change, None)).await?,
        };
        let comparison = planned.or(evaluated.as_ref());
        let Comparison { desired, .. } = comparison.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), "was not compared with its declared schema"))?;
        let (changes, basis) = self.remaining_schema_changes(database, desired, change).await?;
        let settled = match changes.steps.as_slice() {
            [] => Ok(basis),
            _ => match self.change_schema((owner, password), database, &changes, *lock_timeout).await {
                Ok(()) => self.remaining_schema_changes(database, desired, change).await.and_then(|(remaining, applied_basis)| {
                    remaining
                        .is_empty()
                        .then_some(applied_basis)
                        .ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {remaining}")))
                }),
                Err(failure) => {
                    let (statement, source) = match failure {
                        PostgresError::SchemaApply { statement, source, .. } => (statement, source),
                        other => (changes.to_string(), Box::new(other)),
                    };
                    let remaining =
                        self.with_cluster(database, None, async |connection| Catalog::read(connection, self.reserved_schemas, None).await?.changes(desired, database, &change.allowed_hazards)).await;
                    Err(PostgresError::SchemaApply { database: database.to_owned(), statement, source, remaining: Some(Box::new(remaining)) })
                }
            },
        };
        let recorded = PostgresError::cleaned(settled, self.endpoints.reconnect_pooler(Some(database), Duration::ZERO).await.map(drop))?;
        self.record_schema(database, roles, digest, recorded).await
    }

    async fn change_schema(&self, (owner, password): (&str, &SecretString), database: &str, changes: &Changes, lock_timeout: Duration) -> Result<(), PostgresError> {
        let formats = self.session_format_settings(database, owner).await?;
        let options = self.endpoints.maintaining(owner, password, (database, Duration::ZERO))?.options([("check_function_bodies", "off")]).extra_float_digits(None);
        let changing = self.endpoints.opened(options, async |connection| {
            execute(connection, formats).await?;
            for step in &changes.steps {
                match step {
                    Step::Alone(_) | Step::ConcurrentIndex { .. } =>
                        for statement in step.statements() {
                            change(connection, database, statement.clone()).await?;
                        },
                    Step::Transaction(statements) => {
                        let mut transaction = connection.begin().await?;
                        execute(&mut transaction, format!("SET LOCAL lock_timeout = {}", milliseconds(lock_timeout))).await?;
                        for statement in statements {
                            change(&mut transaction, database, statement.clone()).await?;
                        }
                        transaction.commit().await?;
                    }
                }
            }
            Ok(())
        });
        changing.await
    }
}
