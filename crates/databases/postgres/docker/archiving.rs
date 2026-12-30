use core::{future::ready, iter, mem::DropGuard, num::NonZero, time::Duration};
use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use futures::stream::{self, StreamExt, TryStreamExt};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sqlx::types::Json;
use tokio::runtime::Handle;
use tokio::time::{Instant, sleep};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::{attachment::Attached, exec::Limits};
use zirbana_docker::{Docker, DockerError, Namespace};
use zirbana_registry::PinnedImage;
use zirbana_terminal::capture::Capture;
use zirbana_terminal::process::{CommandError, CommandOutput, ExitStatus};

use super::Instance;
use super::containers::{DATA_DIRECTORY, upload};
use super::programs::{Session, with_container};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::{Archive, ArchiveError, Archiving, BackupKind, BaseBackup, Cluster, Fault, Reader, ServerWal, Stanza, StanzaLock, Writer};
use crate::replication;
use crate::server::execute;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct Program<'run> {
    pub(super) docker: &'run Docker,
    pub(super) container: &'run str,
    pub(super) stanza: &'run Stanza,
}

impl<'run> Program<'run> {
    pub(super) async fn run(self, command: &'static str, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> { self.execute(command, &self.words(command, arguments)).await }

    pub(super) fn reader(self, concurrency: NonZero<usize>) -> Reader<'run, impl AsyncFn(&'static str, &[&str]) -> Result<Vec<u8>, PostgresError>> {
        Reader { stanza: self.stanza, concurrency, run: async move |command, words: &[&str]| self.execute(command, words).await }
    }

    pub(super) async fn clusters(self) -> Result<Vec<Cluster>, PostgresError> { self.reader(NonZero::<usize>::MIN).clusters().await }

    // --- [STANZA]

    async fn prepare(self, source: &Source) -> Result<Vec<BaseBackup>, PostgresError> {
        const PATIENCE: Duration = Duration::from_secs(30);
        let command = match self.clusters().await?.pop() {
            Some(Cluster { system, version, backups, .. }) if (system, &version) == (source.writer.system, &source.version) => return Ok(backups),
            Some(_) => "stanza-upgrade",
            None => "stanza-create",
        };
        let pauses = ExponentialBuilder::default().with_min_delay(Duration::from_millis(100)).with_jitter().without_max_times().with_total_delay(Some(PATIENCE));
        let is_locked = |failure: &PostgresError| matches!(failure, PostgresError::Archive(ArchiveError { fault: Fault::Locked, .. }));
        (|| self.run(command, &[])).retry(pauses).when(is_locked).await?;
        Ok(Vec::new())
    }

    async fn back_up(self, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> {
        const COMMAND: &str = "backup";
        const ATTENDED: &str = r#"
exec 3<&0
"$@" </dev/null 3<&- &
program=$!
{ read -r _ <&3; kill "$program"; } >/dev/null 2>&1 &
caller=$!
status=0
wait "$program" || status=$?
kill "$caller" 2>/dev/null
exit "$status"
"#;
        let Self { docker, container, .. } = self;
        let words = iter::chain(["bash", "-c", ATTENDED, "bash"].map(str::to_owned), self.words(COMMAND, arguments)).collect_vec();
        let Attached { id, output, input: _caller } = docker.attach_exec(container, ExecConfig { attach_stdin: Some(true), ..as_postgres(&words) }).await?;
        let (runtime, exec) = (Handle::current(), id.clone());
        let unattended = DropGuard::new(docker.clone(), move |docker: Docker| {
            docker.release_later(&runtime, async move |docker: Docker| drop(docker.exit_status(&exec).await));
        });
        let reading = output.map_err(DockerError::from).try_fold((Vec::new(), Capture::default()), |(mut stdout, mut stderr), frame| {
            match frame {
                LogOutput::StdErr { message } => stderr.push(&message),
                frame => stdout.extend_from_slice(frame.as_ref()),
            }
            ready(Ok((stdout, stderr)))
        });
        let (stdout, stderr) = reading.await?;
        let output = CommandOutput { status: ExitStatus::Exited(docker.exit_status(&id).await?), stdout, stderr: stderr.finish().into() };
        drop(DropGuard::dismiss(unattended));
        self.finished(COMMAND, output)
    }

    // --- [EXECUTION]

    async fn execute(self, command: &'static str, words: &[impl AsRef<str>]) -> Result<Vec<u8>, PostgresError> {
        let output = self.docker.capture(self.container, as_postgres(words), None, Limits { within: Duration::MAX, bytes: usize::MAX, .. }).await?;
        self.finished(command, output)
    }

    fn words(self, command: &str, arguments: &[&str]) -> Vec<String> {
        iter::chain(["pgbackrest".to_owned(), command.to_owned(), format!("--stanza={}", self.stanza)], arguments.iter().copied().map(str::to_owned)).collect()
    }

    fn finished(self, command: &'static str, output: CommandOutput) -> Result<Vec<u8>, PostgresError> {
        output.success(|| command.to_owned()).map_err(|error| {
            let (code, output) = match error {
                CommandError { status: ExitStatus::Exited(code), diagnostic, .. } => (Some(code), diagnostic),
                CommandError { status: ExitStatus::Signalled(_), .. } => (None, error.to_string()),
            };
            ArchiveError::new(self.stanza, command, code, output).into()
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveClient<'run> {
    pub docker: &'run Docker,
    pub namespace: &'run Namespace,
    pub image: &'run PinnedImage,
    pub archiving: &'run Archiving,
    pub network_mode: Option<&'run str> = None,
}

impl ArchiveClient<'_> {
    pub async fn archive(&self, known: &Archive) -> Result<Archive, PostgresError> {
        self.with_pgbackrest(async |program| program.reader(self.archiving.processes.into()).archive(known, None).await).await
    }

    pub async fn expire(&self, lock: &impl StanzaLock) -> Result<Vec<BaseBackup>, PostgresError> {
        self.archiving.admit(lock)?;
        self.with_pgbackrest(async |program| {
            let before = program.clusters().await?;
            program.run("expire", &[]).await?;
            let remaining = program.clusters().await?.into_iter().flat_map(|cluster| cluster.backups).map(|backup| backup.label).collect::<BTreeSet<_>>();
            Ok(before.into_iter().flat_map(|cluster| cluster.backups).filter(|backup| !remaining.contains(&backup.label)).collect())
        })
        .await
    }

    pub async fn stanzas(&self) -> Result<Vec<Stanza>, PostgresError> { self.with_pgbackrest(async |program| program.reader(NonZero::<usize>::MIN).stanzas().await).await }

    pub async fn remove(&self, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        self.archiving.admit(lock)?;
        self.with_pgbackrest(async |program| {
            program.run("stop", &[]).await?;
            program.run("stanza-delete", &[]).await.map(drop)
        })
        .await
    }

    pub async fn verify(&self, backup: Option<&BaseBackup>) -> Result<(), PostgresError> {
        const COMMAND: &str = "verify";
        let set = backup.map(|backup| format!("--set={}", backup.label));
        self.with_pgbackrest(async |program| {
            let report = program.run(COMMAND, &chain!(["--output=text"], set.as_deref()).collect_vec()).await?;
            report.trim_ascii().is_empty().ok_or_else(|| ArchiveError::damaged(program.stanza, COMMAND, String::from_utf8_lossy_owned(report)).into())
        })
        .await
    }

    async fn with_pgbackrest<T>(&self, run: impl AsyncFnOnce(Program<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let Self { docker, namespace, image, archiving, network_mode } = *self;
        let host = HostConfig { network_mode: network_mode.map(str::to_owned), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(docker.acquire(image, None).await?.id.to_string()), host_config: Some(host), ..ContainerCreateBody::default() };
        let running = async |session: Session<'_>| {
            docker.upload(session.container, &archiving.uploads(DATA_DIRECTORY)?).await?;
            run(Program { docker, container: session.container, stanza: &archiving.stanza }).await
        };
        with_container(docker, namespace, body, (ADMINISTRATOR, None), running).await
    }
}

#[derive(Deserialize)]
struct Source {
    #[serde(flatten)]
    writer: Writer,
    version: String,
    time: Timestamp,
    settings: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Archiving {
    pub(super) fn uploads(&self, data_directory: &str) -> Result<[Upload; 3], PostgresError> {
        Ok(self.files(data_directory)?.map(|(path, contents)| Upload { on_change: UploadChange::Replace, ..upload(path, contents.expose_secret()) }))
    }
}

impl Instance<'_> {
    pub async fn archive(&self, stanza: &Stanza, known: &Archive) -> Result<Archive, PostgresError> {
        let writer = self.source().await?.map(|source| source.writer);
        self.program(stanza, async |program| program.reader(self.concurrency).archive(known, writer).await).await
    }

    pub async fn prepare_archive(&self, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        let Some(source) = self.source().await? else { return Ok(()) };
        self.program(lock.stanza(), async |program| program.prepare(&source).await).await.map(drop)
    }

    pub async fn back_up(&self, archiving: &Archiving, lock: &impl StanzaLock, kind: Option<BackupKind>) -> Result<Option<BaseBackup>, PostgresError> {
        archiving.admit(lock)?;
        let Some(source) = self.source().await? else { return Ok(None) };
        let backing_up = async |program: Program<'_>| {
            let backups = program.prepare(&source).await?;
            let Some(kind) = kind.or_else(|| archiving.policy.next_backup(&backups, source.time)) else { return Ok(None) };
            let kind = match kind {
                BackupKind::Full => "--type=full",
                BackupKind::Differential => "--type=diff",
                BackupKind::Incremental => "--type=incr",
            };
            let image = program.docker.image_of(program.container).await?.portable();
            let [image, settings] = [format!("--annotation=image={image}"), format!("--annotation=settings={}", source.settings)];
            let output = program.back_up(&["--log-level-console=info", kind, &image, &settings]).await?;
            let output = String::from_utf8_lossy(&output);
            let mut backups = program.clusters().await?.into_iter().flat_map(|cluster| cluster.backups);
            let backup = backups.find(|backup| output.lines().any(|line| line.ends_with(&format!("new backup label = {}", backup.label))));
            backup.map(Some).ok_or_else(|| PostgresError::refused("archive", "does not list the base backup it took"))
        };
        self.program(&archiving.stanza, backing_up).await
    }

    pub async fn push_missing_wal(&self, stanza: &Stanza) -> Result<Vec<String>, PostgresError> {
        const QUERY: &str = "SELECT jsonb_build_object('system', system_identifier, 'current', pg_walfile_name(pg_current_wal_flush_lsn()), 'files', ARRAY(SELECT name FROM pg_ls_waldir()),
            'history', pg_read_file(format('pg_wal/%s.history', left(pg_walfile_name(pg_current_wal_flush_lsn()), 8)), true)) FROM pg_control_system() WHERE NOT pg_is_in_recovery()";
        let reading = self.with_cluster(self.administrator.database, None, async |connection| Ok(sqlx::query_scalar::<_, Json<ServerWal>>(QUERY).fetch_optional(connection).await?));
        let Some(Json(server)) = reading.await? else { return Ok(Vec::new()) };
        let pushing = async |program: Program<'_>| {
            let missing = program.reader(self.concurrency).missing_wal(&server).await?;
            let pushes = missing.iter().map(async |name| program.run("archive-push", &["--no-archive-async", &format!("{}/pg_wal/{name}", self.container.data_directory)]).await.err());
            let failures = stream::iter(pushes).buffer_unordered(self.concurrency.get()).collect::<Vec<_>>().await;
            PostgresError::all(failures.into_iter().flatten()).map(|()| missing)
        };
        self.program(stanza, pushing).await
    }

    pub async fn archive_through(&self, instant: Timestamp, patience: Duration) -> Result<(), PostgresError> {
        const CLOSE: &str = "SELECT pg_switch_wal() WHERE NOT pg_is_in_recovery()";
        self.with_cluster(self.administrator.database, None, async |connection| {
            execute(&mut *connection, CLOSE.to_owned()).await?;
            let began = Instant::now();
            while began.elapsed() < patience && replication::archived_through(&mut *connection).await?.is_some_and(|through| through < instant) {
                sleep(Duration::from_millis(250)).await;
            }
            Ok(())
        })
        .await
    }

    pub(super) async fn date_end(&self) -> Result<(), PostgresError> {
        const LAST_TRANSACTION: &str = "SELECT pg_current_xact_id() WHERE NOT pg_is_in_recovery()";
        match self.container.docker.container(&self.container.primary_name()).await? {
            Some(serving) if serving.is_active() => self.with_cluster(self.administrator.database, None, async |connection| Ok(execute(connection, LAST_TRANSACTION.to_owned()).await?)).await,
            Some(_) | None => Ok(()),
        }
    }

    pub(super) async fn has_full_backup(&self, stanza: &Stanza) -> Result<bool, PostgresError> {
        let Some(Source { writer, .. }) = self.source().await? else { return Ok(false) };
        let clusters = self.program(stanza, async |program| program.clusters().await).await?;
        let mut backups = clusters.iter().flat_map(|cluster| &cluster.backups);
        Ok(backups.any(|backup| backup.kind == BackupKind::Full && (backup.position.system, backup.position.timeline) == (writer.system, writer.timeline)))
    }

    async fn program<T>(&self, stanza: &Stanza, run: impl AsyncFnOnce(Program<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        run(Program { docker: self.container.docker, container: &self.container.primary_name(), stanza }).await
    }

    async fn source(&self) -> Result<Option<Source>, PostgresError> {
        const QUERY: &str = r#"SELECT jsonb_build_object('system', system_identifier, 'timeline', (pg_split_walfile_name(segment)).timeline_id,
            'archived', (SELECT max(left(name, 24) COLLATE "C") FROM pg_ls_archive_statusdir() WHERE name ~ '^[0-9A-F]{24}\.done$' AND starts_with(name, left(segment, 8))),
            'version', (current_setting('server_version_num')::int / 10000)::text, 'time', statement_timestamp(), 'settings', (SELECT jsonb_object_agg(name, setting)::text
            FROM pg_settings WHERE name IN ('max_connections', 'max_locks_per_transaction', 'max_prepared_transactions', 'max_wal_senders', 'max_worker_processes', 'shared_preload_libraries')))
            FROM pg_control_system(), LATERAL (SELECT pg_walfile_name(pg_current_wal_insert_lsn())) wal(segment) WHERE NOT pg_is_in_recovery()"#;
        self.with_cluster(self.administrator.database, None, async |connection| {
            let Some(Json(source)) = sqlx::query_scalar::<_, Json<Source>>(QUERY).fetch_optional(&mut *connection).await? else { return Ok(None) };
            let archived_through = replication::archived_through(connection).await?;
            Ok(Some(Source { writer: Writer { archived_through, ..source.writer }, ..source }))
        })
        .await
    }
}

fn as_postgres(words: &[impl AsRef<str>]) -> ExecConfig {
    ExecConfig { cmd: Some(words.iter().map(|word| word.as_ref().to_owned()).collect()), env: Some(vec!["TZ=UTC".to_owned()]), user: Some("postgres".to_owned()), ..ExecConfig::default() }
}
