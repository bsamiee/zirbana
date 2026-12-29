#[cfg(not(feature = "docker"))]
use core::future::{Ready, ready};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::{ffi::OsStr, io, sync::Arc};

#[cfg(not(feature = "docker"))]
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgConnection, types::Json};
use walkdir::WalkDir;

use self::changes::{Catalog, Changes, Lock};
use crate::databases::{Database, DeclaredSchema};
use crate::hazards::HazardKind;
use crate::installation::{LOCK_TIMEOUT, RoleNames};
#[cfg(not(feature = "docker"))]
use crate::server::Server;
use crate::{errors::PostgresError, extensions::ExtensionChange};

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

    pub(crate) fn declared(self, roles: RoleNames) -> DeclaredSchema {
        DeclaredSchema {
            roles,
            files: self.ordered().filter_map(Result::ok).map(|(path, bytes)| (path.clone(), bytes.clone())).collect(),
            allowed_hazards: self.allowed_hazards.clone(),
            digest: self.digest(),
            lock_timeout: self.lock_timeout,
            compared: None,
            reviewed: self.reviewed.cloned(),
        }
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

pub(crate) struct SchemaRequest<'plan> {
    pub(crate) database: &'plan str,
    pub(crate) schema: DeclaredSchema,
    pub(crate) live: Option<&'plan Database>,
    pub(crate) pending: Pending<'plan>,
    pub(crate) is_early: bool,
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
    pub(crate) fn plan_schemas(&self, requests: Vec<SchemaRequest<'_>>) -> Ready<BTreeMap<String, Result<Option<DeclaredSchema>, PostgresError>>> {
        ready(requests.into_iter().map(|SchemaRequest { database, .. }| (database.to_owned(), self.requires_docker(database).into_inner())).collect())
    }

    pub(crate) fn apply_schema(&self, database: &str, _: &DeclaredSchema, _: &SecretString) -> Ready<Result<(), PostgresError>> { self.requires_docker(database) }

    #[expect(clippy::unused_self, reason = "The server's container supplies it with `docker`")]
    fn requires_docker<T>(&self, database: &str) -> Ready<Result<T, PostgresError>> {
        ready(Err(PostgresError::refused(format_args!("database `{database}`"), "can compare its declared schema with the `docker` feature alone")))
    }
}
