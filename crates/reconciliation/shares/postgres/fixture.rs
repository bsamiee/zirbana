use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgAdvisoryLock;
use sqlx::{Connection, PgConnection, Postgres};
use validated::Validated;
use zirbana_document::catalog::postgres::{EngineRole, Setting, engine_role};

use super::configuration;
use super::server::{Address, SUPERUSER, issued, reconcile_grants, refused};
use super::structure::digest;
use crate::error::ShareFailure;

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
    format!("t_{:.16}", digest(iter::chain([form], pieces)))
}

pub async fn templated(address: Address<'_>, database: &str) -> Result<Template, NEVec<ShareFailure>> {
    let marked = address
        .session(SUPERUSER, async |connection| {
            sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1").bind(database).fetch_optional(connection).await.map_err(refused(SUPERUSER, SUPERUSER))
        })
        .await?;
    Ok(match marked {
        None => Template::Absent,
        Some(false) => Template::Unmarked,
        Some(true) => Template::Marked,
    })
}

pub async fn fixed<'fixture>(address: Address<'fixture>, asked: Fixture<'fixture>) -> Result<(), NEVec<ShareFailure>> {
    let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
    match asked {
        Fixture::Template { database } => address
            .session(SUPERUSER, async |connection| {
                let statement = format("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database);
                issued(connection, statement).await.map_err(refused(SUPERUSER, SUPERUSER))
            })
            .await
            .map_err(NEVec::new),
        Fixture::Drop { database } => remove(address, database, true).await.map_err(NEVec::new),
        Fixture::Unmade { database } => remove(address, database, false).await.map_err(NEVec::new),
        Fixture::Copy { database, template, password, reader, settings } => {
            let rejected = refused(SUPERUSER, SUPERUSER);
            let mut connection = address.admin(SUPERUSER).await?;
            let mut transaction = connection.begin().await.map_err(&rejected)?;
            let logins = format("SELECT pg_catalog.format('CREATE ROLE %I LOGIN PASSWORD %L; CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text, $3::text, $4::text)")
                .bind(database)
                .bind(password.expose_secret())
                .bind(engine_role(database, EngineRole::Reader))
                .bind(reader.expose_secret());
            issued(&mut transaction, logins).await.map_err(&rejected)?;
            match transaction.commit().await {
                Ok(()) => (),
                Err(error @ sqlx::Error::Database(_)) => return Err(NEVec::new(rejected(error))),
                Err(error) => {
                    drop(connection);
                    let cleared = address.session(SUPERUSER, async |session| drop_roles(session, database).await).await;
                    return Validated::<(), ShareFailure>::Fail(NEVec::new(rejected(error))).map2(Validated::from(cleared), |(), ()| ()).ok();
                }
            }
            let create = format("SELECT pg_catalog.format('CREATE DATABASE %1$I OWNER %1$I TEMPLATE %2$I STRATEGY WAL_LOG', $1::text, $2::text)").bind(database).bind(template);
            let created = issued(&mut connection, create).await.map_err(&rejected);
            let closed = connection.close().await.map_err(rejected);
            let created_database = created.is_ok();
            let changed = match created {
                Ok(()) => initialize(address, database, template, settings).await,
                Err(failure) => Err(failure),
            };
            let changed = Validated::from(changed).map2(Validated::from(closed), |(), ()| ()).ok();
            match changed {
                Ok(()) => Ok(()),
                Err(failures) => {
                    let cleared = Validated::from(if created_database { remove(address, database, true).await } else { recover(address, database).await });
                    Validated::<(), ShareFailure>::Fail(failures).map2(cleared, |(), ()| ()).ok()
                }
            }
        }
    }
}

async fn recover(address: Address<'_>, database: &str) -> Result<(), ShareFailure> {
    address
        .session(SUPERUSER, async |connection| {
            let rejected = refused(SUPERUSER, SUPERUSER);
            let found = sqlx::query_scalar::<_, String>(
                "SELECT pg_catalog.format('DROP DATABASE %I WITH (FORCE)', d.datname)
             FROM pg_catalog.pg_database d JOIN pg_catalog.pg_roles r ON r.oid = d.datdba
             WHERE d.datname = $1 AND r.rolname = $1",
            )
            .bind(database)
            .fetch_optional(&mut *connection)
            .await
            .map_err(&rejected)?;
            futures::future::OptionFuture::from(found.map(|sql| sqlx::raw_sql(sqlx::AssertSqlSafe(sql)).execute(&mut *connection))).await.transpose().map_err(rejected)?;
            drop_roles(connection, database).await
        })
        .await
}

async fn remove(address: Address<'_>, database: &str, roles: bool) -> Result<(), ShareFailure> {
    address
        .session(SUPERUSER, async |connection| {
            let statement = sqlx::query_scalar("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database);
            issued(connection, statement).await.map_err(refused(SUPERUSER, SUPERUSER))?;
            if roles { drop_roles(connection, database).await } else { Ok(()) }
        })
        .await
}

async fn drop_roles(connection: &mut PgConnection, database: &str) -> Result<(), ShareFailure> {
    let statement = sqlx::query_scalar("SELECT format('DROP ROLE IF EXISTS %I, %I', $1::text, $2::text)").bind(database).bind(engine_role(database, EngineRole::Reader));
    issued(connection, statement).await.map_err(refused(SUPERUSER, SUPERUSER))
}

async fn initialize(address: Address<'_>, database: &str, template: &str, settings: &BTreeMap<String, Setting>) -> Result<(), ShareFailure> {
    let rejected = refused(SUPERUSER, database);
    address
        .session(database, async |connection| {
            let mut transaction = connection.begin().await.map_err(&rejected)?;
            let [owner, reader] = [EngineRole::Migrator, EngineRole::Reader].map(|role| engine_role(template, role));
            reconcile_grants(&mut transaction, database, &[template, &owner, &reader]).await.map_err(&rejected)?;
            transaction.commit().await.map_err(&rejected)?;
            if !settings.is_empty() && configuration::configured(connection, database, settings).await? { configuration::pending(connection, database, false).await.map_err(rejected) } else { Ok(()) }
        })
        .await
}

pub async fn numbered(address: Address<'_>) -> Result<i64, NEVec<ShareFailure>> {
    let administered = refused(SUPERUSER, SUPERUSER);
    address
        .session(SUPERUSER, async |connection| {
            let next = async |session: &mut PgConnection| sqlx::query_scalar::<_, i64>("SELECT pg_catalog.nextval('public.fixtures')").fetch_one(session).await;
            match next(connection).await {
                Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("42P01") => {
                    let mut guard = PgAdvisoryLock::new("public.fixtures").acquire(&mut *connection).await.map_err(&administered)?;
                    sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS public.fixtures").execute(guard.as_mut()).await.map_err(&administered)?;
                    let released = guard.release_now().await.map_err(&administered)?;
                    next(released).await.map_err(administered)
                }
                outcome => outcome.map_err(administered),
            }
        })
        .await
        .map_err(NEVec::new)
}
