use std::collections::BTreeSet;

use bytesize::ByteSize;
use futures::future::join;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use sqlx::{Connection, PgConnection, Postgres, Transaction, types::Json};
use tokio::io::AsyncWrite;

use super::manifest::{ArchivedDatabase, DIRECTORY, Replica, Scope, TRANSFER_SETTINGS, exclusions, transaction};
use super::programs::{Session, WORKING_DIRECTORY};
use super::{Instance, loading::JOBS};
use crate::backup::{Inventory, Snapshot};
use crate::{configuration, errors::PostgresError, replication, schema::versions::LOCK};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Dump<'session> {
    pub(super) snapshot: Snapshot,
    pub(super) session: Session<'session>,
    pub(super) exported: Option<String> = None,
    pub(super) jobs: usize = JOBS,
    pub(super) sections: &'session [&'session str] = &[],
    pub(super) scope: Scope = Scope { .. },
    pub(super) available: Option<&'session BTreeSet<String>> = None,
}

impl Dump<'_> {
    pub(super) async fn write(self, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        let Self { snapshot, session, exported, jobs, sections, scope, available } = self;
        let exported = exported.as_deref();
        let Description { major, bytes, max_wal_size, replica } = session.describe(exported, scope).await?;
        let (replica, missing) = match available {
            Some(available) => replica.narrowed(available)?,
            None => (replica, Vec::new()),
        };
        let omitted = exclusions(missing.iter().map(|extension| &extension.name));
        let arguments = exported.map_or_default(|identity| vec!["--snapshot", identity]).into_iter().chain(sections.iter().copied()).chain(omitted.iter().map(String::as_str)).collect_vec();
        let reserve = session.sharing_disk(max_wal_size);
        let (inventory, dumped) = join(session.inventory(1, exported), session.pg_dump(jobs, reserve, &arguments)).await;
        dumped?;
        let compressed_bytes = session.archived_bytes().await?;
        let manifest = ArchivedDatabase { snapshot, major, bytes, compressed_bytes, replica, inventory: inventory? }.without(&missing);
        manifest.write(archive).await?;
        session.commands.client.download_archive(session.commands.container, DIRECTORY, archive).await?;
        Ok(manifest.snapshot)
    }
}

#[derive(Deserialize)]
pub(super) struct Description {
    major: u16,
    bytes: u64,
    max_wal_size: u64,
    pub(super) replica: Replica,
}

#[derive(Deserialize)]
pub(super) struct Exported {
    pub(super) identity: String,
    pub(super) captured: Timestamp,
    pub(super) system: u64,
}

impl Exported {
    pub(super) async fn begin(connection: &mut PgConnection) -> Result<(Transaction<'_, Postgres>, Self), sqlx::Error> {
        const UNLIMITED: &str = "SELECT set_config(name, '0', true) FROM pg_settings WHERE name IN ('idle_in_transaction_session_timeout', 'transaction_timeout')";
        const EXPORT: &str = "SELECT jsonb_build_object('identity', pg_export_snapshot(), 'captured', transaction_timestamp(), 'system', (pg_control_system()).system_identifier)";
        let connection = LOCK.acquire(connection).await?.leak();
        let mut transaction = connection.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY").await?;
        sqlx::raw_sql(UNLIMITED).execute(&mut *transaction).await?;
        let Json(exported) = sqlx::query_scalar::<_, Json<Self>>(EXPORT).fetch_one(&mut *transaction).await?;
        Ok((transaction, exported))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin), taken: impl FnOnce(Timestamp)) -> Result<Snapshot, PostgresError> {
        let container = self.container;
        let image = container.docker.image_of(&container.primary_name()).await?.portable();
        let dumping = async |session: Session<'_>, connection: &mut PgConnection, exported: Exported| {
            let settings = configuration::current(connection).await?.configured;
            let Exported { identity, captured, system } = exported;
            taken(captured);
            let snapshot = Snapshot { database: database.to_owned(), captured, system, image, settings, .. };
            Dump { snapshot, session, exported: Some(identity), jobs: self.concurrency.get(), .. }.write(archive).await
        };
        self.with_exported(database, dumping).await
    }

    pub async fn inventory(&self, database: &str) -> Result<Inventory, PostgresError> {
        let reading = async |session: Session<'_>, _: &mut PgConnection, exported: Exported| session.inventory(self.concurrency.get(), Some(&exported.identity)).await;
        self.with_exported(database, reading).await
    }

    async fn with_exported<T>(&self, database: &str, read: impl AsyncFnOnce(Session<'_>, &mut PgConnection, Exported) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let options = self.options(database)?.options([("event_triggers", "off"), ("lock_timeout", "0"), ("search_path", "")]);
        let exporting = self.with_client(async |administrator| {
            let holding = self.administrator.with_options(options, async |connection| {
                let (mut transaction, exported) = Exported::begin(connection).await?;
                let unexpected = self.system.filter(|&expected| expected != exported.system);
                unexpected.map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found: exported.system }))?;
                read(Session { database, ..administrator }, &mut transaction, exported).await
            });
            holding.await
        });
        exporting.await
    }
}

impl Session<'_> {
    pub(super) async fn describe(self, exported: Option<&str>, Scope { is_template, has_settings }: Scope) -> Result<Description, PostgresError> {
        const DESCRIPTION: &str = concat!(
            "SELECT jsonb_build_object('major', current_setting('server_version_num')::int / 10000, 'bytes', pg_database_size(current_database()),
                'max_wal_size', pg_size_bytes(current_setting('max_wal_size')), 'replica', (",
            include_str!("manifest/replica.sql"),
            "))"
        );
        self.read(format!("{}{DESCRIPTION} \\bind {is_template} {has_settings} \\g\n", transaction(exported)).as_bytes()).await
    }

    async fn pg_dump(self, jobs: usize, reserve: u64, arguments: &[&str]) -> Result<(), PostgresError> {
        self.require_space(WORKING_DIRECTORY, reserve).await?;
        let parallel = format!("--jobs={jobs}");
        let excluded = format!("--exclude-schema={}", replication::SCHEMA.name);
        let format = ["--format=directory", &parallel, "--compress=zstd", "--no-sync", "--statistics", &excluded, "--file", DIRECTORY];
        let (command, settings) = ([&format, arguments].concat(), [self.settings, &[TRANSFER_SETTINGS]].concat());
        let dumped = self.within_space(WORKING_DIRECTORY, Some(reserve), Session { settings: &settings, ..self }.run("pg_dump", &command, None)).await?;
        dumped.map(drop).ok_or_else(|| PostgresError::refused("archive", format_args!("would leave its host less than {} free", ByteSize(reserve))))
    }

    async fn archived_bytes(self) -> Result<u64, PostgresError> {
        let usage = String::from_utf8_lossy_owned(self.run("du", &["--summarize", "--block-size=1", DIRECTORY], None).await?);
        usage.split('\t').next().and_then(|bytes| bytes.parse().ok()).ok_or_else(|| PostgresError::refused("archive", format_args!("has no size, as `du` prints {usage:?}")))
    }
}
