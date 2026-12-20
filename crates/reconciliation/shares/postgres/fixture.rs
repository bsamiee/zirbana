use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, Postgres};
use validated::Validated;
use zirbana_document::catalog::postgres::{EngineRole, Setting, engine_role};

use super::server::{Address, SUPERUSER, administered, issued, reconcile_grants, refused};
use super::configuration;
use super::structure::structure_hash;
use crate::error::SharesError;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    Absent,
    Unmarked,
    Marked,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

pub const FIXTURE_REPLICAS: usize = 1;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Fixture<'fixture> {
    Template { database: &'fixture str },
    Copy { database: &'fixture str, template: &'fixture str, password: &'fixture SecretString, reader: &'fixture SecretString, settings: &'fixture BTreeMap<String, Setting> },
    Drop { database: &'fixture str },
    Unmade { database: &'fixture str },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn template(form: &[u8], files: Option<&BTreeMap<PathBuf, Vec<u8>>>) -> String {
    let pieces = files.into_iter().flatten().flat_map(|(path, bytes)| [path.as_os_str().as_encoded_bytes(), bytes.as_slice()]);
    format!("t_{:.16}", structure_hash(iter::chain([form], pieces)))
}

pub async fn templated(address: Address<'_>, database: &str) -> Result<Template, NEVec<SharesError>> {
    let marked = address.session(SUPERUSER, async |connection| {
        sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1").bind(database).fetch_optional(connection).await.map_err(refused(SUPERUSER, SUPERUSER))
    }).await?;
    Ok(match marked {
        None => Template::Absent,
        Some(false) => Template::Unmarked,
        Some(true) => Template::Marked,
    })
}

pub fn fixed<'fixture>(
    address: Address<'fixture>,
    asked: Fixture<'fixture>,
) -> impl Future<Output = Result<(), NEVec<SharesError>>> + Send + 'fixture {
    async move {
        let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
        match asked {
            Fixture::Template { database } =>
                administered(address, SUPERUSER, vec![format("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database)]).await.map_err(NEVec::new),
            Fixture::Drop { database } => remove(address, database, true).await.map_err(NEVec::new),
            Fixture::Unmade { database } => remove(address, database, false).await.map_err(NEVec::new),
            Fixture::Copy { database, template, password, reader, settings } => {
                let rejected = refused(SUPERUSER, SUPERUSER);
                let mut connection = address.admin(SUPERUSER).await?;
                let mut transaction = connection.begin().await.map_err(&rejected)?;
                let logins = format("SELECT pg_catalog.format('CREATE ROLE %I LOGIN PASSWORD %L IN ROLE %I; CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text, $3::text, $4::text, $5::text)")
                    .bind(database)
                    .bind(password.expose_secret())
                    .bind(template)
                    .bind(engine_role(database, EngineRole::Reader))
                    .bind(reader.expose_secret());
                issued(&mut transaction, logins).await.map_err(&rejected)?;
                transaction.commit().await.map_err(&rejected)?;
                let create = format("SELECT pg_catalog.format('CREATE DATABASE %1$I OWNER %1$I TEMPLATE %2$I STRATEGY WAL_LOG', $1::text, $2::text)").bind(database).bind(template);
                let created = issued(&mut connection, create).await.map_err(&rejected);
                let closed = connection.close().await.map_err(rejected);
                let created_database = created.is_ok();
                let changed = match created {
                    Ok(()) => initialize(address, database, settings).await.and(closed),
                    Err(failure) => Err(failure),
                };
                match changed {
                    Ok(()) => Ok(()),
                    Err(failure) => {
                        let cleared = Validated::from(match created_database {
                            true => remove(address, database, true).await,
                            false => drop_roles(address, database).await,
                        });
                        Validated::<(), SharesError>::fail(failure).map2(cleared, |(), ()| ()).ok()
                    }
                }
            }
        }
    }
}

async fn remove(address: Address<'_>, database: &str, roles: bool) -> Result<(), SharesError> {
    let mut connection = address.admin(SUPERUSER).await?;
    let statement = sqlx::query_scalar("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database);
    issued(&mut connection, statement).await.map_err(refused(SUPERUSER, SUPERUSER))?;
    drop(connection);
    match roles {
        true => drop_roles(address, database).await,
        false => Ok(()),
    }
}

async fn drop_roles(address: Address<'_>, database: &str) -> Result<(), SharesError> {
    let statement = sqlx::query_scalar("SELECT format('DROP ROLE IF EXISTS %I, %I', $1::text)").bind(database).bind(engine_role(database, EngineRole::Reader));
    administered(address, SUPERUSER, vec![statement]).await
}

async fn initialize(address: Address<'_>, database: &str, settings: &BTreeMap<String, Setting>) -> Result<(), SharesError> {
    let rejected = refused(SUPERUSER, database);
    let mut connection = address.admin(database).await?;
    let mut transaction = connection.begin().await.map_err(&rejected)?;
    let revoke = sqlx::query_scalar("SELECT pg_catalog.format('REVOKE ALL ON DATABASE %I FROM PUBLIC', $1::text)").bind(database);
    issued(&mut transaction, revoke).await.map_err(&rejected)?;
    reconcile_grants(&mut transaction, database).await.map_err(&rejected)?;
    transaction.commit().await.map_err(&rejected)?;
    if !settings.is_empty() && configuration::configured(&mut connection, database, settings).await? {
        configuration::pending(&mut connection, database, false).await.map_err(&rejected)?;
    }
    connection.close().await.map_err(rejected)
}

pub async fn numbered(address: Address<'_>) -> Result<i64, NEVec<SharesError>> {
    let administered = refused(SUPERUSER, SUPERUSER);
    address.session(SUPERUSER, async |connection| {
        sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS fixtures").execute(&mut *connection).await.map_err(&administered)?;
        sqlx::query_scalar::<_, i64>("SELECT nextval('fixtures')").fetch_one(connection).await.map_err(administered)
    }).await.map_err(NEVec::new)
}
