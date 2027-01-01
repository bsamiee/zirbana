use core::{num::NonZero, time::Duration};
use std::collections::BTreeSet;

use backon::{ExponentialBuilder, Retryable};
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Deserialize;
use sqlx::{PgConnection, types::Json};
use tokio::io::{copy, empty, sink};
use zirbana_docker::containers::commands::Commands;
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::{Docker, DockerError, ProjectClient};
use zirbana_registry::PinnedImage;
use zirbana_terminal::process::{CommandError, ExitStatus, Process};

use super::Instance;
use super::containers::{DATA_DIRECTORY, upload};
use super::programs::{Session, with_container};
use crate::errors::PostgresError;
use crate::pgbackrest::{Archive, ArchiveError, Archiving, BackupKind, BaseBackup, Cluster, Fault, Reader, Stanza, StanzaLock, Writer};
use crate::replication;
use crate::server::{execute, poll};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(super) struct Program<'run> {
    pub(super) commands: &'run Commands<'run>,
    pub(super) stanza: &'run Stanza,
}

impl<'run> Program<'run> {
    pub(super) async fn configured(Session { commands, .. }: Session<'run>, archiving: &'run Archiving, data_directory: &str) -> Result<Self, PostgresError> {
        commands.client.upload(commands.container, &archiving.uploads(data_directory)?).await?;
        Ok(Self { commands, stanza: &archiving.stanza })
    }

    pub(super) fn reader(self, concurrency: NonZero<usize>) -> Reader<'run, impl AsyncFn(&'static str, &[&str]) -> Result<Vec<u8>, PostgresError>> {
        Reader { stanza: self.stanza, concurrency, run: async move |command, words: &[&str]| self.execute(command, words).await }
    }

    pub(super) async fn run(self, command: &'static str, arguments: &[&str]) -> Result<Vec<u8>, PostgresError> { self.reader(NonZero::<usize>::MIN).pgbackrest(command, arguments).await }
    pub(super) async fn clusters(self) -> Result<Vec<Cluster>, PostgresError> { self.reader(NonZero::<usize>::MIN).clusters().await }

    pub(super) fn refused(self, command: &'static str, failure: DockerError) -> PostgresError {
        match failure {
            DockerError::Exited { source: CommandError { status: ExitStatus::Exited(code), diagnostic, .. }, .. } => ArchiveError::new(self.stanza, command, Some(code), diagnostic).into(),
            failure => failure.into(),
        }
    }

    fn as_postgres(self) -> Commands<'run> { self.commands.clone().with(ExecConfig { env: Some(vec!["TZ=UTC".to_owned()]), user: Some("postgres".to_owned()), ..ExecConfig::default() }) }

    async fn execute(self, command: &'static str, words: &[impl AsRef<str>]) -> Result<Vec<u8>, PostgresError> {
        self.as_postgres().within(Duration::MAX).exec(words).await.map_err(|failure| self.refused(command, failure))
    }

    async fn prepare(self, source: &Source) -> Result<Vec<BaseBackup>, PostgresError> {
        const PATIENCE: Duration = Duration::from_secs(30);
        const ARCHIVE_HISTORY: &[u8] = br"
COPY (SELECT name FROM pg_ls_waldir() file WHERE name ~ '^[0-9A-F]{8}\.history$' AND size > 0
    AND NOT EXISTS (SELECT FROM pg_ls_archive_statusdir() status WHERE status.name IN (file.name || '.ready', file.name || '.done')))
TO PROGRAM 'set -e; cd pg_wal/archive_status; while read -r name; do : >$name.ready; done; sync .'";
        Session { commands: self.commands, .. }.psql(ARCHIVE_HISTORY, &[]).await?;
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

    async fn back_up(self, arguments: &[&str]) -> Result<(), PostgresError> {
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
        let stanza = format!("--stanza={}", self.stanza);
        let words = chain!(["bash", "-c", ATTENDED, "bash", "pgbackrest", COMMAND, &stanza], arguments.iter().copied());
        let end = async move |_: Docker, abandoned: Process<DockerError>| abandoned.output(empty()).await.map(drop);
        let mut backup = self.commands.client.guard(self.as_postgres().open(words).await?, "a backup that its caller left may go on in its container", end);
        let ended = copy(&mut *backup, &mut sink()).await;
        ended.map(drop).map_err(|failure| self.refused(COMMAND, failure.into()))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ArchiveClient<'run> {
    pub docker: &'run ProjectClient,
    pub image: &'run PinnedImage,
    pub network_mode: Option<&'run str> = None,
}

impl ArchiveClient<'_> {
    pub async fn archive(&self, archiving: &Archiving, known: Option<&Archive>) -> Result<Archive, PostgresError> {
        self.with_pgbackrest(archiving, async |program| program.reader(archiving.processes.into()).archive(known, None).await).await
    }

    pub async fn stanzas(&self, archiving: &Archiving) -> Result<Vec<Stanza>, PostgresError> {
        self.with_pgbackrest(archiving, async |program| program.reader(NonZero::<usize>::MIN).stanzas().await).await
    }

    pub async fn verify(&self, archiving: &Archiving, backup: Option<&BaseBackup>) -> Result<(), PostgresError> {
        const COMMAND: &str = "verify";
        let set = backup.map(|backup| format!("--set={}", backup.label));
        self.with_pgbackrest(archiving, async |program| {
            let report = program.run(COMMAND, &chain!(["--output=text"], set.as_deref()).collect_vec()).await?;
            let damaged = || ArchiveError { stanza: program.stanza.clone(), command: COMMAND, fault: Fault::Damaged, source: String::from_utf8_lossy(&report).into() };
            report.trim_ascii().is_empty().ok_or_else(|| damaged().into())
        })
        .await
    }

    pub async fn expire(&self, lock: &impl StanzaLock) -> Result<Vec<BaseBackup>, PostgresError> {
        self.with_pgbackrest(lock.archiving(), async |program| {
            let before = program.clusters().await?;
            program.run("expire", &[]).await?;
            let remaining = program.clusters().await?.into_iter().flat_map(|cluster| cluster.backups).map(|backup| backup.label).collect::<BTreeSet<_>>();
            Ok(before.into_iter().flat_map(|cluster| cluster.backups).filter(|backup| !remaining.contains(&backup.label)).collect())
        })
        .await
    }

    pub async fn remove(&self, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        self.with_pgbackrest(lock.archiving(), async |program| {
            program.run("stop", &[]).await?;
            program.run("stanza-delete", &[]).await.map(drop)
        })
        .await
    }

    async fn with_pgbackrest<T>(&self, archiving: &Archiving, run: impl AsyncFnOnce(Program<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let Self { docker, image, network_mode } = *self;
        let host = HostConfig { network_mode: network_mode.map(str::to_owned), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(docker.acquire(image, None).await?.id.to_string()), host_config: Some(host), ..ContainerCreateBody::default() };
        let running = async |session: Session<'_>| run(Program::configured(session, archiving, DATA_DIRECTORY).await?).await;
        with_container(docker, body, running).await
    }
}

#[derive(Deserialize)]
pub(super) struct Source {
    #[serde(flatten)]
    pub(super) writer: Writer,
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
    pub async fn archive(&self, stanza: &Stanza, known: Option<&Archive>) -> Result<Archive, PostgresError> {
        let writer = self.source().await?.map(|source| source.writer);
        self.program(stanza, async |program| program.reader(self.concurrency).archive(known, writer).await).await
    }

    pub async fn prepare_archive(&self, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        let Some(source) = self.source().await? else { return Ok(()) };
        self.program(&lock.archiving().stanza, async |program| program.prepare(&source).await).await.map(drop)
    }

    pub async fn back_up(&self, lock: &impl StanzaLock, kind: Option<BackupKind>) -> Result<Option<BaseBackup>, PostgresError> {
        self.back_up_if(lock, |backups, source| kind.or_else(|| lock.archiving().policy.next_backup(backups, source.time))).await
    }

    pub async fn archive_through(&self, instant: Timestamp, patience: Duration) -> Result<(), PostgresError> {
        const CLOSE: &str = "SELECT pg_switch_wal() WHERE NOT pg_is_in_recovery()";
        self.with_cluster(self.administrator.database, async |connection| {
            execute(&mut *connection, CLOSE.to_owned()).await?;
            let archiving = poll(patience, async || {
                let through = replication::archived_through(&mut *connection).await?;
                Ok(through.is_none_or(|through| through >= instant).ok_or(()))
            });
            archiving.await.map(drop)
        })
        .await
    }

    pub(super) async fn back_up_if(&self, lock: &impl StanzaLock, select: impl FnOnce(&[BaseBackup], &Source) -> Option<BackupKind>) -> Result<Option<BaseBackup>, PostgresError> {
        let Some(source) = self.source().await? else { return Ok(None) };
        let backing_up = async |program: Program<'_>| {
            let kind = match select(&program.prepare(&source).await?, &source) {
                None => return Ok(None),
                Some(BackupKind::Full) => "--type=full",
                Some(BackupKind::Differential) => "--type=diff",
                Some(BackupKind::Incremental) => "--type=incr",
            };
            let image = program.commands.client.image_of(program.commands.container).await?.portable();
            program.back_up(&[kind, &format!("--annotation=image={image}"), &format!("--annotation=settings={}", source.settings)]).await?;
            let taken = program.clusters().await?.pop().and_then(|mut cluster| cluster.backups.pop());
            taken.map(Some).ok_or_else(|| PostgresError::refused("archive", "does not list the base backup it took"))
        };
        self.program(&lock.archiving().stanza, backing_up).await
    }

    async fn program<T>(&self, stanza: &Stanza, run: impl AsyncFnOnce(Program<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        run(Program { commands: &self.container.docker.commands(&self.container.primary_name()), stanza }).await
    }

    async fn source(&self) -> Result<Option<Source>, PostgresError> {
        const QUERY: &str = concat!(
            "SELECT archiving || jsonb_build_object('settings', (",
            include_str!("recovery/settings.sql"),
            ")::text) FROM (",
            include_str!("../replication/archiving.sql"),
            ") answer(archiving) WHERE NOT pg_is_in_recovery()"
        );
        let reading = async |connection: &mut PgConnection| Ok(sqlx::query_scalar::<_, Json<Source>>(QUERY).fetch_optional(connection).await?.map(|Json(source)| source));
        self.with_cluster(self.administrator.database, reading).await
    }
}
