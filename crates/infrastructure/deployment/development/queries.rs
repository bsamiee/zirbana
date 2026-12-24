use core::net::IpAddr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::time::error::Elapsed;
use tokio::time::timeout;
use zirbana::app::process::Ready;
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana_leases::{Isolation, LeaseKey, LeaseRequest, Process, ReleaseMode};
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{self, DescribeError, Description};

use crate::development::fixtures::Lease;
use crate::development::{guest, sessions};
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::{DeploymentError, Exchange, ownership};

// --- [VALUES] --------------------------------------------------------------------------

const STATEMENT_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(3);

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn describe(root: &Path, host: &Host, postgres: &Postgres, statements: BTreeMap<String, String>, bound: NonZero<usize>) -> Result<Vec<(String, Description)>, DeploymentError> {
    if statements.is_empty() {
        return Ok(Vec::new());
    }
    let home = EngineHome::User(&host.home);
    let docker = guest::connect(home).await?.ok_or_else(|| guest::stopped(home))?;
    let key = LeaseKey::from(Process::current().map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })?);
    let owner = ownership::session(home, &host.engine.version, key.as_ref())?;
    let mut holding = sessions::held(&host.home, &host.engine, &key).await?;
    let request = LeaseRequest::new(Request::Postgres(postgres.clone()), Isolation::Shared);
    let result = async {
        let (mut fixture, values) = Box::pin(Lease::acquire(&docker, home, &owner, root, request, bound)).await?;
        let result = describe_in_fixture(&values, postgres, statements).await;
        DeploymentError::cleaned(result, fixture.release().await)
    }
    .await;
    let release = holding.release(&key, ReleaseMode::Immediate).await.map_err(|source| DeploymentError::Session { exchange: Exchange::Fixture, source });
    DeploymentError::cleaned(result, release)
}

async fn describe_in_fixture(values: &[(Property, SecretString)], postgres: &Postgres, statements: BTreeMap<String, String>) -> Result<Vec<(String, Description)>, DeploymentError> {
    let url = values.iter().find_map(|(property, value)| (*property == Property::Url).then_some(value)).ok_or(DeploymentError::FixtureConnection)?;
    let options = url.expose_secret().parse::<PgConnectOptions>().map_err(PostgresError::from)?;
    let address = options.get_host().parse::<IpAddr>().map_err(|source| io::Error::new(io::ErrorKind::InvalidData, source))?;
    let lock = postgres.structure.as_ref().map_or(DEFAULT_LOCK_TIMEOUT, |structure| structure.lock_timeout.into()).min(STATEMENT_TIMEOUT);
    let options = options
        .hostaddr(address)
        .statement_cache_capacity(0)
        .options([("lock_timeout", format!("{}ms", lock.as_millis().max(1))), ("statement_timeout", format!("{}ms", STATEMENT_TIMEOUT.as_millis()))]);
    let within = Ready::within().into();
    let mut connection = timeout(within, PgConnection::connect_with(&options)).await.map_err(timed_out)?.map_err(PostgresError::from)?;
    let result = async {
        let mut descriptions = Vec::with_capacity(statements.len());
        for (name, sql) in statements {
            let description = timeout(within, statements::describe(&mut connection, &name, AssertSqlSafe(sql.as_str())))
                .await
                .map_err(|source| DescribeError::Unavailable { name: name.clone(), source: Box::new(timed_out(source).into()) })??;
            descriptions.push((sql, description));
        }
        Ok(descriptions)
    }
    .await;
    let closed = async { Ok(timeout(within, connection.close()).await.map_err(timed_out)?.map_err(PostgresError::from)?) }.await;
    DeploymentError::cleaned(result, closed)
}

fn timed_out(source: Elapsed) -> io::Error { io::Error::new(io::ErrorKind::TimedOut, source) }
