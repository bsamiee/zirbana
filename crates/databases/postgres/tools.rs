use core::time::Duration;

use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use crate::connection::{ADMINISTRATOR, LOCK_TIMEOUT, MAINTENANCE_SETTINGS};
use crate::errors::PostgresError;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Tools {
    type Failure: From<PostgresError>;

    fn run(&self, program: &str, arguments: Vec<String>, environment: Vec<String>, input: Option<&[u8]>) -> impl Future<Output = Result<Vec<u8>, Self::Failure>>;

    fn read(&self, file: &str) -> impl Future<Output = Result<Option<Vec<u8>>, Self::Failure>>;

    fn write(&self, file: &str, bytes: &[u8]) -> impl Future<Output = Result<(), Self::Failure>>;
}

#[derive(Debug)]
pub struct ToolSession<'server, T> {
    pub tools: &'server T,
    pub host: &'server str,
    pub port: u16,
    pub database: &'server str,
    pub user: &'server str,
    pub password: &'server SecretString,
    pub settings: &'server [(&'server str, &'server str)],
    pub lock_timeout: Duration,
}

impl<T> Clone for ToolSession<'_, T> {
    fn clone(&self) -> Self { *self }
}

impl<T> Copy for ToolSession<'_, T> {}

impl<'server, T: Tools> ToolSession<'server, T> {
    #[must_use]
    pub const fn administrator(tools: &'server T, host: &'server str, port: u16, database: &'server str, password: &'server SecretString) -> Self {
        Self { tools, host, port, database, user: ADMINISTRATOR, password, settings: MAINTENANCE_SETTINGS, lock_timeout: LOCK_TIMEOUT }
    }

    async fn execute(self, program: &str, arguments: Vec<String>, input: Option<&[u8]>, additional: Option<String>) -> Result<Vec<u8>, T::Failure> {
        let settings = self.settings.iter().format_with("", |(name, value), out| out(&format_args!(" -c {name}={value}")));
        let environment = [
            format!("PGHOST={}", self.host),
            format!("PGPORT={}", self.port),
            format!("PGDATABASE={}", self.database),
            format!("PGUSER={}", self.user),
            format!("PGPASSWORD={}", self.password.expose_secret()),
            format!("PGOPTIONS=-c client_encoding=UTF8{settings}"),
        ];
        self.tools.run(program, arguments, environment.into_iter().chain(additional).collect(), input).await
    }

    pub async fn run(self, program: &str, arguments: &[&str]) -> Result<Vec<u8>, T::Failure> { self.execute(program, arguments.iter().copied().map(str::to_owned).collect(), None, None).await }

    pub async fn psql(self, sql: &[u8], options: &[&str]) -> Result<Vec<u8>, T::Failure> {
        let arguments = ["-XqAt", "-v", "ON_ERROR_STOP=1"].into_iter().chain(options.iter().copied()).map(str::to_owned).collect();
        self.execute("psql", arguments, Some(sql), None).await
    }

    pub(crate) async fn pgschema(self, operation: &str, schema: &str, options: &[&str], plan_password: Option<&SecretString>) -> Result<Vec<u8>, T::Failure> {
        let port = self.port.to_string();
        let target = [operation, "--host", self.host, "--port", &port, "--db", self.database, "--user", self.user, "--sslmode", "disable", "--schema", schema];
        let environment = plan_password.map(|password| format!("PGSCHEMA_PLAN_PASSWORD={}", password.expose_secret()));
        self.execute("pgschema", target.into_iter().chain(options.iter().copied()).map(str::to_owned).collect(), None, environment).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn decode<'answer, T: Deserialize<'answer>>(answer: &'answer [u8]) -> Result<T, serde_path_to_error::Error<serde_json::Error>> {
    let mut json = serde_json::Deserializer::from_slice(answer);
    let mut track = serde_path_to_error::Track::new();
    let value = T::deserialize(serde_path_to_error::Deserializer::new(&mut json, &mut track)).map_err(|source| serde_path_to_error::Error::new(track.path(), source))?;
    json.end().map_err(|source| serde_path_to_error::Error::new(serde_path_to_error::Track::new().path(), source))?;
    Ok(value)
}
