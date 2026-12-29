use core::{net::IpAddr, num::NonZero, time::Duration};
use std::{env, io};

use backon::{BackoffBuilder, ExponentialBuilder};
use futures::FutureExt;
use secrecy::{ExposeSecret, SecretString};
use sqlx::postgres::{PgArguments, PgConnectOptions};
use sqlx::{AssertSqlSafe, ConnectOptions, PgConnection, Postgres, query::QueryScalar};
use tokio::time::{sleep, timeout};
use url::Host;

use crate::connection::{Connection, Tls};
#[cfg(feature = "docker")]
use crate::docker::Container;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, IDLE_IN_TRANSACTION, LOCK_TIMEOUT};

// --- [VALUES] --------------------------------------------------------------------------

const ANSWERING: Duration = Duration::from_secs(15);

pub(crate) const MAINTENANCE_SETTINGS: &[(&str, &str)] = &[
    ("statement_timeout", "0"),
    ("lock_timeout", "0"),
    ("transaction_timeout", "0"),
    IDLE_IN_TRANSACTION,
    ("idle_session_timeout", "0"),
    ("client_connection_check_interval", "5s"),
    ("tcp_keepalives_idle", "30"),
    ("tcp_keepalives_interval", "10"),
    ("tcp_keepalives_count", "3"),
    ("default_transaction_read_only", "off"),
    ("local_preload_libraries", ""),
    ("role", "none"),
    ("search_path", "public,pg_temp"),
    ("standard_conforming_strings", "on"),
];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub enum Hosting<'server> {
    Managed,
    SelfHosted {
        pooler: Option<NonZero<u16>>,
        former_administrator: Option<(&'server str, &'server SecretString)>,
        #[cfg(feature = "docker")]
        container: Option<Container<'server>>,
    },
}

impl<'server> Hosting<'server> {
    pub(crate) const fn is_superuser(self) -> bool {
        match self {
            Self::Managed => false,
            Self::SelfHosted { .. } => true,
        }
    }

    #[must_use]
    pub const fn pooler(self) -> Option<NonZero<u16>> {
        match self {
            Self::Managed => None,
            Self::SelfHosted { pooler, .. } => pooler,
        }
    }

    #[cfg(feature = "docker")]
    #[must_use]
    pub const fn container(self) -> Option<Container<'server>> {
        match self {
            Self::Managed => None,
            Self::SelfHosted { container, .. } => container,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Server<'server> {
    pub administrator: Connection<'server>,
    pub hosting: Hosting<'server>,
    pub owner: &'server str,
    pub reserved_schemas: &'server [&'server str] = &[],
    pub system: Option<u64> = None,
    pub concurrency: NonZero<usize>,
    pub drain: Duration = Duration::from_secs(30),
}

impl Server<'_> {
    #[must_use]
    pub const fn direct(mut self) -> Self {
        if let Hosting::SelfHosted { pooler, .. } = &mut self.hosting {
            *pooler = None;
        }
        self
    }

    pub fn options(&self, database: &str) -> Result<PgConnectOptions, PostgresError> {
        let options = Connection { database, ..self.administrator }.maintenance_options(LOCK_TIMEOUT)?;
        let assumed = cfg_select! {
            feature = "docker" => self.hosting.container().filter(|_| self.administrator.user != ADMINISTRATOR).map(|_| ("role", ADMINISTRATOR)),
            _ => None,
        };
        Ok(options.options(self.hosting.is_superuser().then_some(("session_preload_libraries", "")).into_iter().chain(assumed)))
    }

    pub async fn with_session<T>(&self, database: &str, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        self.with_options(self.options(database)?, run).await
    }

    pub async fn with_cluster<T>(&self, database: &str, target: Option<u64>, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |connection: &mut PgConnection| {
            if self.system.is_some() || target.is_some() {
                self.cluster(connection, target).await?;
            }
            run(connection).await
        };
        self.with_session(database, session).await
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
            feature = "docker" => match self.hosting.container().zip(NonZero::new(options.get_port())) {
                Some((Container { docker, .. }, port)) => docker.with_loopback(port, async |local| with_connection(&options.port(local.get()), run).await).await,
                None => with_connection(&options, run).await,
            },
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
        let authority = match self.tls {
            Tls::Verified { authority } => authority.clone().into_bytes(),
            Tls::Disabled | Tls::Require | Tls::PublicRoots => Vec::new(),
        };
        let options = PgConnectOptions::new_without_pgpass().host(&self.host.to_string()).port(self.reached_port()).username(self.user).password(self.password.expose_secret());
        let options = options.database(self.database).application_name(env!("CARGO_PKG_NAME")).ssl_mode(self.ssl_mode().parse()?).ssl_root_cert_from_pem(authority);
        Ok(match address {
            Some(address) => options.hostaddr(address),
            None => options,
        })
    }

    pub fn maintenance_options(&self, lock_timeout: Duration) -> Result<PgConnectOptions, PostgresError> {
        let bounds = [("default_transaction_isolation", "read committed".to_owned()), ("lock_timeout", format!("{}ms", milliseconds(lock_timeout)))];
        Ok(self.options()?.options(MAINTENANCE_SETTINGS.iter().copied()).options(bounds))
    }

    pub async fn with_session<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> { with_connection(&self.options()?, run).await }
}

fn is_unanswered(failure: &sqlx::Error) -> bool {
    match failure {
        sqlx::Error::Io(source) => matches!(source.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted | io::ErrorKind::UnexpectedEof | io::ErrorKind::BrokenPipe),
        sqlx::Error::Database(answer) => answer.code().as_deref() == Some("57P03"),
        _ => false,
    }
}

async fn with_connection<T>(options: &PgConnectOptions, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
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

// --- [STATEMENTS]

pub(crate) const fn milliseconds(duration: Duration) -> u128 { duration.as_nanos().div_ceil(Duration::from_millis(1).as_nanos()) }

pub(crate) fn identifier(name: &str) -> String { format!("\"{}\"", name.replace('"', "\"\"")) }

pub(crate) fn literal(text: &str) -> String { format!("'{}'", text.replace('\'', "''")) }

pub(crate) async fn execute(connection: &mut PgConnection, statement: String) -> Result<(), sqlx::Error> { sqlx::raw_sql(AssertSqlSafe(statement)).execute(connection).await.map(drop) }

pub(crate) async fn execute_formatted(connection: &mut PgConnection, statement: QueryScalar<'_, Postgres, String, PgArguments>) -> Result<(), sqlx::Error> {
    match statement.fetch_optional(&mut *connection).await? {
        Some(written) => execute(connection, written).await,
        None => Ok(()),
    }
}
