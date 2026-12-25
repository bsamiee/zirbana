use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use hmac_sha256::Hash;
use secrecy::SecretString;
use sqlx::types::Json;
use sqlx::{Connection, PgConnection};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, HazardKind, Lock, Online};
use crate::connection::{LOCK_TIMEOUT, execute, identifier, milliseconds};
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

// --- [RECONCILIATION]

const FORMATS: &str = "
    SELECT string_agg(format('SET %I TO %L', s.name, coalesce(own.value, stated.setting, s.boot_val)), '; ')
    FROM pg_catalog.pg_settings s
    LEFT JOIN LATERAL (
        SELECT substring(entry FROM strpos(entry, '=') + 1) AS value FROM pg_catalog.pg_db_role_setting CROSS JOIN unnest(setconfig) entry
        WHERE lower(split_part(entry, '=', 1)) = lower(s.name) AND setrole IN (0, to_regrole($1)) AND setdatabase IN (0, (SELECT oid FROM pg_catalog.pg_database WHERE datname = current_database()))
        ORDER BY setrole = 0, setdatabase = 0 LIMIT 1) own ON true
    LEFT JOIN pg_catalog.pg_file_settings stated ON lower(stated.name) = lower(s.name) AND stated.applied
    WHERE s.name IN ('TimeZone', 'DateStyle', 'extra_float_digits')";

impl Catalog {
    pub(crate) const QUERY: &str = include_str!("schema/catalog.sql");

    pub(crate) const SETTINGS: &str =
        "SET LOCAL search_path = ''; SET LOCAL timezone = 'UTC'; SET LOCAL datestyle = 'ISO, MDY'; SET LOCAL intervalstyle = 'postgres'; SET LOCAL bytea_output = 'hex'; SET LOCAL extra_float_digits = 1";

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
    fn compare(
        &self,
        (database, _): (&str, &str),
        _: &[(PathBuf, Vec<u8>)],
        _: (&[ExtensionChange], Option<&BTreeMap<String, String>>),
        _: &BTreeSet<HazardKind>,
        _: Option<&str>,
    ) -> core::future::Ready<Result<Option<Comparison>, PostgresError>> {
        core::future::ready(Err(self.incomparable(database)))
    }

    fn remaining(&self, database: &str, _: &Catalog, _: &BTreeSet<HazardKind>) -> core::future::Ready<Result<(Changes, String), PostgresError>> { core::future::ready(Err(self.incomparable(database))) }

    #[expect(clippy::unused_self, reason = "The server's container supplies it with `docker`")]
    fn incomparable(&self, database: &str) -> PostgresError { PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone") }
}

impl Server<'_> {
    pub(crate) async fn compared(
        &self,
        change: DatabaseChange,
        held: Option<&Database>,
        pending: (&[ExtensionChange], Option<&BTreeMap<String, String>>),
        is_changing: bool,
    ) -> Result<Option<DatabaseChange>, PostgresError> {
        match (change, held) {
            (DatabaseChange::ApplySchema { database, roles, files, allowed_hazards, digest, lock_timeout, compared: None }, Some(held)) => {
                let known = held.schema_basis.as_deref().filter(|_| held.schema.digest() == Some(&digest));
                let compared = match self.compare((&database, &roles.owner), &files, pending, &allowed_hazards, known).await {
                    Ok(None) => return Ok(None),
                    Ok(Some(found)) => Ok(Box::new(found)),
                    Err(failure) if is_changing && !matches!(failure, PostgresError::Hazards { .. } | PostgresError::Database(_) | PostgresError::Independent(_)) =>
                        Err(Report::new(failure).to_string()),
                    Err(failure) => return Err(failure),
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
                read = Box::pin(self.compare((database, owner), files, (&[], None), allowed_hazards, None)).await?;
                &read.as_ref().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), "was not compared with its declared schema"))?.desired
            }
        };
        let (changes, _) = self.remaining(database, wanted, allowed_hazards).await?;
        self.change_schema((owner, password), database, &changes, *lock_timeout).await?;
        let (remaining, basis) = self.remaining(database, wanted, allowed_hazards).await?;
        remaining.is_empty().ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("still differs from its declared schema: {remaining}")))?;
        self.record_schema(database, roles, (digest, basis)).await
    }

    async fn change_schema(&self, (owner, password): (&str, &SecretString), database: &str, changes: &Changes, lock_timeout: Duration) -> Result<(), PostgresError> {
        if changes.is_empty() {
            return Ok(());
        }
        let formats = self.endpoints.with_session(database, async |connection| Ok(sqlx::query_scalar(FORMATS).bind(identifier(owner)).fetch_one(connection).await?)).await?;
        let bounded = format!("SET LOCAL lock_timeout = {}; ", milliseconds(lock_timeout));
        let options = self.endpoints.maintaining(owner, password, (database, Duration::ZERO))?.options([("check_function_bodies", "off")]);
        let changing = self.endpoints.opened(options, async |connection| {
            let run = async |held: &mut PgConnection, bound: &str, statement: &String| {
                let ran = execute(held, format!("{bound}{statement}")).await;
                ran.map_err(|source| PostgresError::SchemaApply { database: database.to_owned(), statement: statement.clone(), source: Box::new(source.into()) })
            };
            execute(connection, formats).await?;
            for statement in &changes.before {
                run(connection, "", statement).await?;
            }
            let mut transaction = connection.begin().await?;
            for statement in &changes.together {
                run(&mut transaction, &bounded, statement).await?;
            }
            transaction.commit().await?;
            for Online { statement, blocks } in &changes.online {
                run(connection, if *blocks { &bounded } else { "" }, statement).await?;
            }
            Ok(())
        });
        changing.await?;
        self.endpoints.reconnect_pooler(Some(database), Duration::ZERO).await.map(drop)
    }
}
