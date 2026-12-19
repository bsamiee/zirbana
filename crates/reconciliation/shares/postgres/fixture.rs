use core::iter;
use std::collections::BTreeMap;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{Connection, Postgres};
use validated::Validated;
use zirbana_document::postgres::{EngineRole, Setting, engine_role};

use super::server::{Address, SUPERUSER, administered, reconcile_grants, refused};
use super::{configuration, structure_hash};
use crate::{Instance, SharesError};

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

pub async fn templated(instance: &Instance<'_>, database: &str) -> Result<Template, NEVec<SharesError>> {
    let address = Address::new(instance).ok()?;
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = address.admin(SUPERUSER).await?;
    let marked = sqlx::query_scalar::<_, bool>("SELECT datistemplate FROM pg_database WHERE datname = $1").bind(database).fetch_optional(&mut admin).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    Ok(match marked {
        None => Template::Absent,
        Some(false) => Template::Unmarked,
        Some(true) => Template::Marked,
    })
}

pub async fn fixed<'fixture>(instance: &Instance<'_>, asked: Fixture<'fixture>) -> Result<(), NEVec<SharesError>> {
    let address = Address::new(instance).ok()?;
    let format = |template: &'static str| sqlx::query_scalar::<Postgres, String>(template);
    let dropped = |database: &'fixture str| {
        vec![
            format("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database),
            format("SELECT format('DROP ROLE IF EXISTS %I, %I', $1::text, $2::text)").bind(database).bind(engine_role(database, EngineRole::Reader)),
        ]
    };
    let statements = match asked {
        Fixture::Template { database } => vec![format("SELECT format('ALTER DATABASE %I IS_TEMPLATE true ALLOW_CONNECTIONS false', $1::text)").bind(database)],
        Fixture::Copy { database, template, password, reader, settings: _ } => vec![
            format("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L IN ROLE %I', $1::text, $2::text, $3::text)").bind(database).bind(password.expose_secret()).bind(template),
            format("SELECT format('CREATE ROLE %I LOGIN PASSWORD %L', $1::text, $2::text)").bind(engine_role(database, EngineRole::Reader)).bind(reader.expose_secret()),
            format("SELECT format('CREATE DATABASE %1$I OWNER %1$I TEMPLATE %2$I STRATEGY WAL_LOG', $1::text, $2::text)").bind(database).bind(template),
            format("SELECT format('REVOKE ALL ON DATABASE %I FROM PUBLIC', $1::text)").bind(database),
        ],
        Fixture::Drop { database } => dropped(database),
        Fixture::Unmade { database } => vec![format("SELECT format('DROP DATABASE IF EXISTS %I WITH (FORCE)', $1::text)").bind(database)],
    };
    let outcome = async {
        administered(address, SUPERUSER, statements).await?;
        if let Fixture::Copy { database, settings, .. } = asked {
            let on = refused(SUPERUSER, database);
            let mut connection = address.admin(database).await?;
            let mut transaction = connection.begin().await.map_err(&on)?;
            reconcile_grants(&mut transaction, database).await.map_err(&on)?;
            transaction.commit().await.map_err(&on)?;
            if !settings.is_empty() && configuration::configured(&mut connection, database, settings).await? {
                configuration::pending(&mut connection, database, false).await.map_err(&on)?;
            }
            connection.close().await.map_err(on)?;
        }
        Ok(())
    }
    .await;
    match (asked, outcome) {
        (Fixture::Template { database: _ } | Fixture::Copy { .. } | Fixture::Drop { database: _ } | Fixture::Unmade { database: _ }, Ok(())) => Ok(()),
        (Fixture::Copy { database, .. }, Err(failed)) => {
            let cleared = Validated::from(administered(address, SUPERUSER, dropped(database)).await);
            Validated::<(), SharesError>::fail(failed).map2(cleared, |(), ()| ()).ok()
        }
        (Fixture::Template { database: _ } | Fixture::Drop { database: _ } | Fixture::Unmade { database: _ }, Err(failed)) => Err(NEVec::new(failed)),
    }
}

pub async fn numbered(instance: &Instance<'_>) -> Result<i64, NEVec<SharesError>> {
    let address = Address::new(instance).ok()?;
    let administered = refused(SUPERUSER, SUPERUSER);
    let mut admin = address.admin(SUPERUSER).await?;
    sqlx::raw_sql("CREATE SEQUENCE IF NOT EXISTS fixtures").execute(&mut admin).await.map_err(&administered)?;
    let number = sqlx::query_scalar::<_, i64>("SELECT nextval('fixtures')").fetch_one(&mut admin).await.map_err(&administered)?;
    admin.close().await.map_err(administered)?;
    Ok(number)
}
