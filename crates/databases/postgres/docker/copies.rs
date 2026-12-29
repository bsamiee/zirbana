use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use bollard::models::ContainerCreateBody;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection as _, types::Json};
use tokio::io::{AsyncRead, AsyncWrite, duplex};
use zirbana_docker::{Docker, DockerError, projects::Namespace};
use zirbana_registry::PinnedImage;
use zirbana_terminal::process::CommandError;

use super::backup::{DIRECTORY, Dump, JOBS, Replica};
use super::programs::{Session, TemporaryServer, WORKING_DIRECTORY, limits, with_container};
use super::{Identity, containers::Storage, containers::upload};
use crate::backup::Snapshot;
use crate::connection::{Connection, Tls};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, Installation};
use crate::{roles::random_password, server::Server};

// --- [VALUES] --------------------------------------------------------------------------

const VERBOSE: [&str; 2] = ["-v", "VERBOSITY=verbose"];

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

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PREPARATION]

impl Preparation {
    async fn run(&self, database: Session<'_>) -> Result<Prepared, PostgresError> {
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
        let settings = [("anon.nosuperuser", "off"), ("event_triggers", "off"), ("lc_messages", "C"), ("role", ADMINISTRATOR)];
        let session = Session { settings: &[&limits, &settings], ..database };
        let arguments = VERBOSE.into_iter().chain(["-c", restricted.as_str()]).chain(names.iter().flat_map(|name| ["-f", name.as_str()])).collect_vec();
        session.psql(b"", &arguments).await?;
        database.read_lines(include_bytes!("copies/omit.sql"), &[VERBOSE, ["-v", &format!("omit={}", json!(omit))]].concat()).await
    }

    async fn clear(&self, database: Session<'_>) -> Result<Prepared, PostgresError> {
        let atomic = [VERBOSE.as_slice(), &["--single-transaction"]].concat();
        let cleared = database.read_lines(include_bytes!("copies/detach.sql"), &atomic).await?;
        let replies = stream::iter(&self.statements).then(|statement| database.read_lines(statement.as_bytes(), &atomic)).try_concat().await?;
        Ok(Prepared { cleared, replies })
    }
}

impl Server<'_> {
    pub async fn prepare_recovery(&self, target: &str, marker: &str, identity: Identity, preparation: &Preparation) -> Result<Prepared, PostgresError> {
        let copies = self.database_copies(&[target]).await?;
        let staged = copies.get(target).filter(|copy| copy.identity == identity && copy.limit == 0 && copy.comment.as_deref() == Some(marker));
        staged.ok_or_else(|| PostgresError::refused(target, "is no longer the database that was recovered under this name"))?;
        let preparing = async |administrator: Session<'_>| {
            let database = Session { database: target, ..administrator };
            let prepared = preparation.run(database).await?;
            let is_rewritten = !preparation.sanitize.is_empty() || prepared.cleared.iter().any(|cleared| matches!(cleared, Cleared::Rows(_)));
            let deriving = is_rewritten.then_some(include_str!("copies/derive.sql")).unwrap_or_default();
            database.psql(deriving.as_bytes(), &[]).await.map(|_| prepared)
        };
        self.with_client(preparing).await
    }
}

// --- [SANITIZED_ARCHIVES]

pub async fn sanitize(
    docker: &Docker,
    namespace: &Namespace,
    image: &str,
    (snapshot, archive): (&Snapshot, impl AsyncRead + Unpin + Send + 'static),
    preparation: &Preparation,
    output: &mut (impl AsyncWrite + Unpin),
) -> Result<(Snapshot, Prepared), PostgresError> {
    let sanitizing = async |administrator: Session<'_>| {
        let (copy, _) = administrator.restore(namespace, &snapshot.database, archive).await?;
        copy.sanitize(snapshot.clone(), preparation, output).await
    };
    let sanitized = TemporaryServer { image, settings: &snapshot.settings, storage: Storage::Unsynced }.with_server(docker, namespace, sanitizing).await;
    sanitized.map_err(PostgresError::without_rows)
}

impl Connection<'_> {
    pub async fn sanitize(
        &self,
        docker: &Docker,
        namespace: &Namespace,
        image: &PinnedImage,
        preparation: &Preparation,
        output: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(Snapshot, Prepared), PostgresError> {
        #[derive(Deserialize)]
        struct Exported {
            identity: String,
            captured: Timestamp,
            system: u64,
            bytes: u64,
            extensions: BTreeSet<String>,
        }
        const AUTHORITY: &str = "/tmp/authority.pem";
        let Self { user, password, database, .. } = *self;
        let source = Connection { address: self.address.filter(|address| !address.ip().is_loopback()), ..*self }.without_password(AUTHORITY);
        let source = source.map_err(|source| PostgresError::refused("server", format_args!("has an address no URL can hold: {source}")))?;
        let trusted = match self.tls {
            Tls::Verified { authority } => vec![upload(AUTHORITY, authority.as_str())],
            Tls::Disabled | Tls::Require | Tls::PublicRoots => Vec::new(),
        };
        let id = docker.acquire(image, None).await?.id.to_string();
        let sanitizing = async |client: Session<'_>| {
            docker.upload(client.container, &trusted).await?;
            let dumping = self.with_session(async |connection| {
                let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
                sqlx::raw_sql("SELECT set_config(name, '0', true) FROM pg_settings WHERE name IN ('idle_in_transaction_session_timeout', 'transaction_timeout')").execute(&mut *transaction).await?;
                let export = "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(), 'system', (pg_control_system()).system_identifier,
                    'bytes', pg_database_size(current_database()), 'extensions', ARRAY(SELECT extname FROM pg_extension))";
                let Json(exported) = sqlx::query_scalar::<_, Json<Exported>>(export).fetch_one(&mut *transaction).await?;
                let replica = Replica::read(&mut transaction, true).await?;
                let (parallel, format) = (format!("--jobs={JOBS}"), ["--format=directory", "--compress=zstd", "--no-sync", "--statistics", "--no-subscriptions"]);
                let arguments = [["--dbname", source.as_str()], ["--snapshot", exported.identity.as_str()], ["--file", DIRECTORY]].concat();
                Session { settings: &[], ..client }.run("pg_dump", &[format.as_slice(), &arguments, &[parallel.as_str()]].concat(), None).await?;
                Ok((exported, replica))
            });
            let (Exported { captured, system, bytes, extensions, .. }, replica) = dumping.await?;
            let installation = Installation::requested([(database, extensions.iter().map(String::as_str))]);
            let settings = installation.and_then(|installation| installation.parameters(&BTreeMap::<String, String>::new()));
            let settings = settings.map_err(|unusable| PostgresError::refused(format_args!("database `{database}`"), format_args!("cannot be copied to a server of its own: {unusable}")))?;
            let snapshot = Snapshot { database: database.to_owned(), captured, system, image: image.to_string(), settings: BTreeMap::new() };
            let loading = async |administrator: Session<'_>| {
                client.hand_over(administrator).await?;
                administrator.require_space(bytes).await?;
                let copy = replica.create(administrator, database, &BTreeSet::new()).await?;
                replica.load(copy, JOBS).await?;
                copy.sanitize(snapshot, preparation, output).await
            };
            let sanitized = TemporaryServer { image: &id, settings: &settings, storage: Storage::Unsynced }.with_server(docker, namespace, loading).await;
            sanitized.map_err(PostgresError::without_rows)
        };
        let body = ContainerCreateBody { image: Some(id.clone()), ..ContainerCreateBody::default() };
        with_container(docker, namespace, body, (user, Some(password)), sanitizing).await
    }
}

impl Session<'_> {
    async fn hand_over(self, receiver: Session<'_>) -> Result<(), PostgresError> {
        let (mut writer, reader) = duplex(1 << 16);
        let sending = async move { self.docker.download_archive(self.container, DIRECTORY, &mut writer).await };
        let (sent, received) = tokio::join!(sending, receiver.docker.upload_archive(receiver.container, WORKING_DIRECTORY, reader));
        PostgresError::all([sent.err(), received.err()].into_iter().flatten().map(PostgresError::from))?;
        self.run("rm", &["-r", DIRECTORY], None).await.map(drop)
    }

    async fn sanitize(self, snapshot: Snapshot, preparation: &Preparation, output: &mut (impl AsyncWrite + Unpin)) -> Result<(Snapshot, Prepared), PostgresError> {
        self.run("rm", &["-r", DIRECTORY], None).await?;
        let prepared = preparation.run(self).await?;
        self.psql(concat!(include_str!("copies/derive.sql"), include_str!("copies/reset_settings.sql")).as_bytes(), &[]).await?;
        let dump = Dump { snapshot: Snapshot { settings: BTreeMap::new(), ..snapshot }, session: self, exported: None, jobs: JOBS };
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
