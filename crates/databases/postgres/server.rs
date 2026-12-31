use core::{iter, net::IpAddr, num::NonZero, time::Duration};
use std::{env, io};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::FutureExt;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection, Postgres, Transaction, query::QueryScalar};
use tokio::time::{sleep, timeout};
use url::Host;

use crate::connection::{Connection, Tls};
use crate::errors::PostgresError;
use crate::hazards::split_path;
use crate::installation::{IDLE_IN_TRANSACTION, LOCK_TIMEOUT, QualifiedName};
use crate::pgbouncer::Pooler;
#[cfg(feature = "docker")]
use crate::{docker::Container, installation::ADMINISTRATOR};

// --- [VALUES] --------------------------------------------------------------------------

const ANSWERING: Duration = Duration::from_secs(15);

pub(crate) const DRAIN: Duration = Duration::from_secs(30);

pub(crate) const SILENCE: Duration = Duration::from_secs(10);

pub(crate) const SESSION_SETTINGS: &[(&str, &str)] = &[
    ("statement_timeout", "0"),
    ("transaction_timeout", "0"),
    IDLE_IN_TRANSACTION,
    ("idle_session_timeout", "0"),
    ("client_connection_check_interval", "5s"),
    ("tcp_keepalives_idle", "30"),
    ("tcp_keepalives_interval", "10"),
    ("tcp_keepalives_count", "3"),
    ("default_transaction_read_only", "off"),
    ("search_path", "public,pg_temp"),
    ("standard_conforming_strings", "on"),
];

pub(crate) const LOGIN_SETTINGS: &[(&str, &str)] = &[("lock_timeout", "0"), ("local_preload_libraries", ""), ("role", "none")];

pub(crate) const LOCAL_COMMIT: &str = "SET LOCAL synchronous_commit = local";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Hosting {
    Managed,
    SelfHosted,
}

impl Hosting {
    pub(crate) const fn is_superuser(self) -> bool {
        match self {
            Self::Managed => false,
            Self::SelfHosted => true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub administrator: Connection<'server>,
    pub hosting: Hosting,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str] = &[],
    pub system: Option<u64> = None,
    pub concurrency: NonZero<usize>,
    pub drain: Duration = DRAIN,
    pub poolers: &'server [Pooler<'server>] = &[],
    #[cfg(feature = "docker")]
    pub container: Option<Container<'server>> = None,
}

impl Server<'_> {
    pub fn options(&self, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = Connection { database, ..self.administrator }.maintenance_options(LOCK_TIMEOUT)?;
        let assumed = cfg_select! {
            feature = "docker" => self.container.filter(|_| self.administrator.user != ADMINISTRATOR).map(|_| ("role", ADMINISTRATOR)),
            _ => None,
        };
        Ok(options.options(self.hosting.is_superuser().then_some(("session_preload_libraries", "")).into_iter().chain(assumed)))
    }

    pub async fn with_cluster<T>(&self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |connection: &mut PgConnection| {
            if self.system.is_some() {
                self.cluster(connection, None).await?;
            }
            run(connection).await
        };
        self.with_options(self.options(database)?, session).await
    }

    pub async fn verify_login(&self, user: &str, password: &SecretString, database: &str) -> Result<(), PostgresError> {
        self.with_options(self.login(user, password, database).options()?, async |_| Ok(())).await
    }

    pub(crate) const fn login<'login>(&'login self, user: &'login str, password: &'login SecretString, database: &'login str) -> Connection<'login> {
        Connection { user, password, database, ..self.administrator }
    }

    pub(crate) async fn cluster(&self, connection: &mut PgConnection, target: Option<u64>) -> Result<u64, PostgresError> {
        let found = sqlx::query_scalar::<_, i64>("SELECT (pg_catalog.pg_control_system()).system_identifier").fetch_one(connection).await?.cast_unsigned();
        match self.system.into_iter().chain(target).find(|&expected| expected != found) {
            Some(expected) => Err(PostgresError::ClusterMismatch { expected, found }),
            None => Ok(found),
        }
    }

    pub(crate) async fn with_options<T>(&self, options: PgConnectOptions, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        cfg_select! {
            feature = "docker" => with_container_connection(self.container, &options, run).await,
            _ => with_connection(&options, run).await,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

impl Connection<'_> {
    pub fn options(&self) -> Result<PgConnectOptions, PostgresError> {
        let numeric = match self.host {
            Host::Ipv4(address) => Some(IpAddr::V4(*address)),
            Host::Ipv6(address) => Some(IpAddr::V6(*address)),
            Host::Domain(_) => None,
        };
        let address = self.address.map(|address| address.ip()).or(numeric);
        let is_encrypted = *self.tls != Tls::Disabled;
        let inherited = [("PGOPTIONS", true), ("PGHOSTADDR", address.is_none()), ("PGSSLCERT", is_encrypted), ("PGSSLKEY", is_encrypted)];
        let inherited = inherited.into_iter().filter(|&(name, is_read)| is_read && env::var_os(name).is_some_and(|value| !value.is_empty()));
        PostgresError::unless("client", inherited.map(|(name, _)| format!("has `{name}` set, which would change every session")))?;
        let authority = self.tls.authority().unwrap_or_default();
        let options = PgConnectOptions::new_without_pgpass().host(&unbracketed(self.host)).port(self.reached_port()).username(self.user).password(self.password.expose_secret());
        let options = options.database(self.database).application_name(env!("CARGO_PKG_NAME")).ssl_mode(self.tls.ssl_mode().parse()?).ssl_root_cert_from_pem(authority.into());
        Ok(match address {
            Some(address) => options.hostaddr(address),
            None => options,
        })
    }

    pub fn maintenance_options(&self, lock_timeout: Duration) -> Result<PgConnectOptions, PostgresError> {
        let bounds = [("default_transaction_isolation", "read committed".to_owned()), ("lock_timeout", format!("{}ms", milliseconds(lock_timeout)))];
        Ok(self.options()?.options(SESSION_SETTINGS.iter().chain(LOGIN_SETTINGS).copied()).options(bounds))
    }

    pub async fn with_session<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> { with_connection(&self.options()?, run).await }
}

pub(crate) fn unbracketed(host: &Host<String>) -> String {
    match host {
        Host::Ipv6(address) => address.to_string(),
        Host::Domain(_) | Host::Ipv4(_) => host.to_string(),
    }
}

fn is_unanswered(failure: &sqlx::Error) -> bool {
    match failure {
        sqlx::Error::Io(source) => matches!(source.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe),
        sqlx::Error::Database(answer) => answer.code().as_deref() == Some("57P03"),
        _ => false,
    }
}

pub(crate) async fn with_connection<T>(options: &PgConnectOptions, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
    let session = async {
        let connecting = async || bounded(options.connect()).boxed().await;
        let mut connection = match connecting().await {
            Err(lost) if is_unanswered(&lost) => {
                let answering = poll(ANSWERING, async || match connecting().await {
                    Err(again) if is_unanswered(&again) => Ok(Err(again)),
                    answered => Ok(Ok(answered?)),
                });
                answering.await?.map_err(|again| again.unwrap_or(lost))?
            }
            answered => answered?,
        };
        let outcome = run(&mut connection).await;
        drop(bounded(sqlx::Connection::close(connection)).boxed().await);
        outcome
    };
    session.await.map_err(|failure: PostgresError| failure.with_session_context(options.get_username(), options.get_database().unwrap_or_default()))
}

#[cfg(feature = "docker")]
pub(crate) async fn with_container_connection<T>(
    container: Option<Container<'_>>,
    options: &PgConnectOptions,
    run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>,
) -> Result<T, PostgresError> {
    match container.zip(NonZero::new(options.get_port())) {
        Some((Container { docker, .. }, port)) => docker.with_loopback(port, async |local| with_connection(&options.clone().port(local.get()), run).await).await,
        None => with_connection(options, run).await,
    }
}

// --- [WAITS]

pub(crate) async fn bounded<T>(answering: impl Future<Output = Result<T, sqlx::Error>>) -> Result<T, sqlx::Error> {
    const LONGEST: Duration = Duration::from_secs(30);
    timeout(LONGEST, answering).await.unwrap_or_else(|_| Err(io::Error::new(io::ErrorKind::TimedOut, format!("no answer within {LONGEST:?}")).into()))
}

pub(crate) async fn poll<T, E>(within: Duration, mut observe: impl AsyncFnMut() -> Result<Result<T, E>, PostgresError>) -> Result<Result<T, Option<E>>, PostgresError> {
    const LONGEST_PAUSE: Duration = Duration::from_secs(1);
    let mut pending = None;
    let polling = async {
        let mut pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(10)).with_max_delay(LONGEST_PAUSE).with_jitter().without_max_times().build();
        loop {
            match observe().await? {
                Ok(settled) => break Ok(settled),
                Err(reason) => pending = Some(reason),
            }
            sleep(pauses.next().unwrap_or(LONGEST_PAUSE)).await;
        }
    };
    let polled = timeout(within, polling).await;
    polled.map_or(Ok(Err(pending)), |settled| settled.map(Ok))
}

// --- [TRANSACTIONS]

pub(crate) async fn rolled_back<T, E: From<sqlx::Error>>(transaction: Transaction<'_, Postgres>, outcome: Result<T, E>) -> Result<T, E> {
    let ended = transaction.rollback().await;
    let value = outcome?;
    Ok(ended.map(|()| value)?)
}

// --- [STATEMENTS]

pub(crate) fn liveness(names: [&'static str; 4], silence: Duration) -> impl Iterator<Item = (&'static str, String)> {
    const PROBES: u64 = 3;
    let [idle, interval] = [2, 2 * PROBES].map(|parts| silence.as_secs().div_ceil(parts).max(1).to_string());
    iter::zip(names, [idle, interval, PROBES.to_string(), milliseconds(silence).to_string()])
}

pub(crate) const fn milliseconds(duration: Duration) -> u128 { duration.as_nanos().div_ceil(Duration::from_millis(1).as_nanos()) }

pub(crate) fn identifier(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

impl QualifiedName {
    pub(crate) fn from_sql(path: &str) -> Option<Self> {
        let unquoted = |part: &str| part.strip_prefix('"').and_then(|part| part.strip_suffix('"')).map_or_else(|| part.to_owned(), |quoted| quoted.replace("\"\"", "\""));
        split_path(path).map(|[schema, name, _]| Self { schema: unquoted(schema), name: unquoted(name) })
    }

    pub(crate) fn sql(&self) -> String { format!("{}.{}", identifier(&self.schema), identifier(&self.name)) }
}

pub(crate) fn literal(text: &str) -> String { format!("'{}'", text.replace('\'', "''")) }

pub(crate) async fn execute(connection: &mut PgConnection, statement: String) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }

pub(crate) async fn execute_formatted(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    match statement.fetch_optional(&mut *connection).await? {
        Some(written) => execute(connection, written).await,
        None => Ok(()),
    }
}
