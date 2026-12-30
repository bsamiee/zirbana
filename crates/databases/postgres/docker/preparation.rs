use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use zirbana_docker::{Docker, DockerError, Namespace};
use zirbana_registry::PinnedImage;
use zirbana_terminal::process::CommandError;

use super::capture::{Dump, Exported};
use super::containers::{Storage, upload};
use super::loading::JOBS;
use super::manifest::{ArchivedDatabase, DIRECTORY, Scope};
use super::programs::{Rights, Session, TemporaryServer, WORKING_DIRECTORY, limits};
use crate::backup::{Snapshot, VerifiedRestore};
use crate::connection::Connection;
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, Installation};
use crate::roles::random_password;

// --- [VALUES] --------------------------------------------------------------------------

const VERBOSE: [&str; 2] = ["-v", "VERBOSITY=verbose"];

const DERIVE: &[u8] = include_bytes!("preparation/derive.sql");

const HOSTED: Scope = Scope { is_template: true, has_settings: false };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Preparation {
    pub sanitize: BTreeMap<PathBuf, Vec<u8>>,
    pub omit: BTreeSet<String>,
    pub statements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Prepared {
    pub cleared: Vec<Cleared>,
    pub replies: Vec<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Cleared {
    #[display("emptied table {_0}")]
    Rows(String),
    #[display("found no table for `{_0}`")]
    Unmatched(String),
    #[display("stopped the pg_cron job `{_0}`")]
    CronJob(String),
    #[display("emptied the pgmq queue `{_0}` and its archive")]
    Queue(String),
    #[display("dropped subscription {_0}")]
    Subscription(String),
    #[display("dropped the logins on foreign server {_0}")]
    ForeignServer(String),
    #[display("kept {_0} large objects as they are")]
    LargeObjects(u64),
}

#[derive(Debug, Clone, Copy)]
pub struct ServerCopy<'server> {
    pub connection: Connection<'server>,
    pub captured: Timestamp,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Preparation {
    pub(super) async fn apply(&self, database: Session<'_>) -> Result<Prepared, PostgresError> {
        let prepared = self.run(database).await?;
        let is_rewritten = !self.sanitize.is_empty() || prepared.cleared.iter().any(|cleared| matches!(cleared, Cleared::Rows(_)));
        database.psql(if is_rewritten { DERIVE } else { b"" }, &[]).await.map(|_| prepared)
    }

    async fn run(&self, database: Session<'_>) -> Result<Prepared, PostgresError> {
        database.psql(include_bytes!("preparation/memberships.sql"), &[]).await?;
        let emptied = self.rewrite(database).await?;
        let Prepared { cleared, replies } = self.clear(database).await?;
        Ok(Prepared { cleared: [emptied, cleared].concat(), replies })
    }

    async fn rewrite(&self, database: Session<'_>) -> Result<Vec<Cleared>, PostgresError> {
        let Self { sanitize, omit, .. } = self;
        let names = sanitize.keys().map(|name| name.display().to_string()).collect_vec();
        let scripts = iter::zip(&names, sanitize.values()).map(|(name, sql)| upload(&format!("{WORKING_DIRECTORY}/{name}"), sql.clone())).collect_vec();
        database.docker.upload(database.container, &scripts).await?;
        let (limits, restricted) = (limits(), format!("\\restrict {}", random_password().expose_secret()));
        let unfiltered: &[_] = match database.rights {
            Rights::Superuser => &[("anon.nosuperuser", "off"), ("event_triggers", "off"), ("lc_messages", "C"), ("role", ADMINISTRATOR)],
            Rights::Administrator => &[("row_security", "off")],
        };
        let session = Session { settings: &[&limits, unfiltered], ..database };
        let arguments = VERBOSE.into_iter().chain(["-c", restricted.as_str()]).chain(names.iter().flat_map(|name| ["-f", name.as_str()])).collect_vec();
        session.psql(b"", &arguments).await?;
        database.read_lines(include_bytes!("preparation/omit.sql"), &[VERBOSE, ["-v", &format!("omit={}", json!(omit))]].concat()).await
    }

    async fn clear(&self, database: Session<'_>) -> Result<Prepared, PostgresError> {
        let atomic = [VERBOSE.as_slice(), &["--single-transaction"]].concat();
        let cleared = database.read_lines(include_bytes!("preparation/detach.sql"), &atomic).await?;
        let replies = stream::iter(&self.statements).then(|statement| database.read_lines(statement.as_bytes(), &atomic)).try_concat().await?;
        Ok(Prepared { cleared, replies })
    }
}

// --- [SANITIZED_ARCHIVES]

pub async fn sanitize(
    docker: &Docker,
    namespace: &Namespace,
    image: &str,
    mut archive: impl AsyncRead + Unpin + Send + 'static,
    preparation: &Preparation,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<(Snapshot, Prepared), PostgresError> {
    let manifest = ArchivedDatabase::read(&mut archive).await?;
    let sanitizing = async |administrator: Session<'_>| {
        let (copy, VerifiedRestore { excluded, .. }) = administrator.restore(&manifest, archive).await?;
        copy.sanitize(Snapshot { excluded, ..manifest.snapshot.clone() }, None, preparation, output).await
    };
    let sanitized = TemporaryServer { image, settings: &manifest.snapshot.settings, storage: Storage::Unsynced }.with_server(docker, namespace, sanitizing).await;
    sanitized.map_err(PostgresError::without_rows)
}

impl ServerCopy<'_> {
    pub async fn sanitize(
        self,
        docker: &Docker,
        namespace: &Namespace,
        image: &PinnedImage,
        preparation: &Preparation,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(Snapshot, Prepared), PostgresError> {
        let Self { connection, captured } = self;
        let id = docker.acquire(image, None).await?.id.to_string();
        let available = available_extensions(docker, namespace, &id).await?;
        let sanitizing = async |session: Session<'_>| {
            session.describe(None, HOSTED).await?.replica.excluded(&available)?;
            let system = session.read(b"SELECT system_identifier FROM pg_control_system()").await?;
            let snapshot = Snapshot { database: connection.database.to_owned(), captured, system, image: image.to_string(), settings: BTreeMap::new(), excluded: BTreeSet::new() };
            session.sanitize(snapshot, Some(&available), preparation, output).await
        };
        connection.with_client(docker, namespace, id, sanitizing).await.map_err(PostgresError::without_rows)
    }
}

impl Connection<'_> {
    pub async fn dump(&self, docker: &Docker, namespace: &Namespace, image: &PinnedImage, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        let database = self.database;
        let id = docker.acquire(image, None).await?.id.to_string();
        let available = available_extensions(docker, namespace, &id).await?;
        let dumping = async |session: Session<'_>| {
            let exporting = self.with_session(async |connection| {
                let (mut transaction, Exported { identity, captured, system }) = Exported::begin(connection).await?;
                let installed = sqlx::query_scalar::<_, String>("SELECT extname::text FROM pg_extension").fetch_all(&mut *transaction).await?;
                let installation = Installation::requested([(database, installed.iter().filter(|name| available.contains(*name)).map(String::as_str))]);
                let settings = installation.and_then(|installation| installation.parameters(&BTreeMap::<String, String>::new()));
                let settings = settings.map_err(|unusable| PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot be copied to a server of its own: {unusable}")))?;
                let snapshot = Snapshot { database: database.to_owned(), captured, system, image: image.to_string(), settings, excluded: BTreeSet::new() };
                Dump { snapshot, session, exported: Some(identity), jobs: JOBS, scope: HOSTED, available: Some(&available), .. }.write(archive).await
            });
            exporting.await
        };
        self.with_client(docker, namespace, id, dumping).await
    }
}

async fn available_extensions(docker: &Docker, namespace: &Namespace, image: &str) -> Result<BTreeSet<String>, PostgresError> {
    let server = TemporaryServer { image, settings: &BTreeMap::new(), storage: Storage::Memory };
    server.with_server(docker, namespace, async |session| session.capabilities().await).await.map(|(_, available)| available)
}

impl Session<'_> {
    async fn sanitize(
        self,
        snapshot: Snapshot,
        available: Option<&BTreeSet<String>>,
        preparation: &Preparation,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(Snapshot, Prepared), PostgresError> {
        self.run("rm", &["--recursive", "--force", DIRECTORY], None).await?;
        let prepared = preparation.run(self).await?;
        self.psql(DERIVE, &[]).await?;
        let scope = Scope { is_template: self.rights == Rights::Administrator, has_settings: false };
        let dump = Dump { snapshot: Snapshot { settings: BTreeMap::new(), ..snapshot }, session: self, jobs: JOBS, scope, available, .. };
        dump.write(output).await.map(|sanitized| (sanitized, prepared))
    }
}

// --- [FAILURES]

impl PostgresError {
    fn without_rows(self) -> Self {
        match self {
            Self::Docker(failure) => match *failure {
                DockerError::Exited { container, source: CommandError { command, status, diagnostic } } =>
                    DockerError::exited(&container)(CommandError { command, status, diagnostic: without_rows(&diagnostic) }).into(),
                failure => failure.into(),
            },
            Self::Cleanup { failure, cleanup } => Self::Cleanup { failure: Box::new(failure.without_rows()), cleanup },
            failure => failure,
        }
    }
}

fn without_rows(diagnostic: &str) -> String {
    const ABOUT_DEFINITIONS: [&str; 6] = ["0A", "2B", "3F", "42", "55", "58"];
    let marked = |line: &str| ["ERROR:  ", "FATAL:  ", "PANIC:  "].into_iter().find_map(|severity| Some(line.find(severity)? + severity.len()));
    let code = |line: &str| line.get(marked(line)?..)?.split_once(": ").map(|(code, _)| code.to_owned()).filter(|code| code.len() == 5);
    let is_nested = diagnostic.lines().any(|line| ["CONTEXT:  ", "QUERY:  "].iter().any(|field| line.starts_with(field)));
    let is_about_definitions = !is_nested && diagnostic.lines().find_map(code).is_some_and(|code| ABOUT_DEFINITIONS.iter().any(|class| code.starts_with(class)));
    let reported = diagnostic.lines().filter_map(|line| match (marked(line), line.split_once(":  ").map(|(field, _)| field)) {
        (Some(_), _) if is_about_definitions => Some(line.to_owned()),
        (Some(end), _) => Some(format!("{}{}", line.get(..end)?, code(line).unwrap_or_else(|| "its message can quote a row".to_owned()))),
        (None, Some("SCHEMA NAME" | "TABLE NAME" | "COLUMN NAME" | "DATATYPE NAME" | "CONSTRAINT NAME")) => Some(line.to_owned()),
        (None, Some("DETAIL" | "HINT")) => is_about_definitions.then(|| line.to_owned()),
        (None, _) => line.contains(": error: ").then(|| line.to_owned()),
    });
    reported.collect::<Vec<_>>().join("\n")
}
