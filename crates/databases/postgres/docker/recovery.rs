use core::{mem::DropGuard, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

use itertools::{Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::AsyncWrite;
use zirbana_docker::DockerError;
use zirbana_terminal::process::CommandError;

use self::volume::DataVolume;
use super::containers::server;
use super::programs::{ISOLATION, Postmaster, Session};
use super::{Container, Instance, archiving::Program, capture::Dump, loading::JOBS, manifest::DIRECTORY};
use super::{preparation::Preparation, restoration::Restoration, restoration::Staged};
use crate::backup::Snapshot;
use crate::errors::PostgresError;
use crate::pgbackrest::{Archiving, BaseBackup, Recovery, Target};
use crate::replication::Lsn;
use crate::server::literal;

// --- [MODULES] -------------------------------------------------------------------------

mod successor;
mod volume;

// --- [VALUES] --------------------------------------------------------------------------

const RECOVERY: [(&str, &str); 7] = [
    ("hot_standby", "off"),
    ("lc_messages", "C"),
    ("log_destination", "stderr"),
    ("log_line_prefix", "%e "),
    ("log_min_messages", "fatal,startup:log"),
    ("logging_collector", "off"),
    ("recovery_target_action", "promote"),
];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTCOMES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[display("{reached} at {position} of timeline {timeline}{}", committed.map_or_default(|at| format!(", with every transaction up to {at}")))]
pub struct RecoveryEnd {
    pub timeline: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub position: Lsn,
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub committed: Option<Timestamp>,
    pub reached: Reached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Reached {
    #[display("the target")]
    Target,
    #[display("the end of the archived WAL")]
    EndOfWal,
}

// --- [ISOLATED_SERVER]

#[derive(Debug, Clone, Copy)]
pub struct IsolatedServer<'run> {
    session: Session<'run>,
    backup: &'run BaseBackup,
    captured: Timestamp,
    end: Option<RecoveryEnd>,
}

impl IsolatedServer<'_> {
    pub async fn read<T: DeserializeOwned>(&self, database: &str, sql: &str) -> Result<Vec<T>, PostgresError> { Session { database, ..self.session }.read_lines(sql.as_bytes(), &[]).await }

    pub async fn verify(&self, database: &str) -> Result<(), PostgresError> {
        const REMOVAL: &str = "SELECT to_jsonb('DROP EXTENSION amcheck'::text) WHERE NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'amcheck')";
        let removal = self.read::<String>(database, REMOVAL).await?.concat();
        let verified = self.session.check_relations(database).await;
        let removed = Session { database, ..self.session }.psql(removal.as_bytes(), &[]).await;
        verified.and(removed.map(drop))
    }

    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> { self.capture(database, &[]).await?.write(archive).await }

    async fn capture<'database>(&'database self, database: &'database str, sections: &'database [&'database str]) -> Result<Dump<'database>, PostgresError> {
        let Self { session, backup: BaseBackup { image, settings, position, .. }, captured, .. } = *self;
        let image = match image {
            Some(image) => image.clone(),
            None => session.docker.image_of(session.container).await?.portable(),
        };
        session.run("rm", &["-rf", "--", DIRECTORY], None).await?;
        let snapshot = Snapshot { database: database.to_owned(), captured, system: position.system, image, settings: settings.clone(), excluded: BTreeSet::new() };
        Ok(Dump { snapshot, session: Session { database, ..session }, jobs: JOBS, sections, .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ISOLATION]

impl Container<'_> {
    pub async fn with_recovered<T>(
        &self,
        archiving: &Archiving,
        recovery: &Recovery,
        database: Option<&str>,
        work: impl AsyncFnOnce(IsolatedServer<'_>, RecoveryEnd) -> Result<T, PostgresError>,
    ) -> Result<T, PostgresError> {
        let volume = DataVolume::of(self, self.recovery_image(recovery.backup()).await?).await?;
        let directory = DataVolume::isolated_directory(self.data_directory);
        let cancelled = volume.discard_when_cancelled(&directory);
        volume.discard_isolated(&directory).await?;
        let recovering = async |session: Session<'_>| {
            let (mut postmaster, end) = recovery.replay(session, archiving, (&directory, self.data_directory), database).await?;
            postmaster.during(async |session| work(recovery.isolated(session, end), end).await).await
        };
        let outcome = volume.with_directory(&directory, recovering).await;
        let discarded = volume.discard_isolated(&directory).await;
        drop(DropGuard::dismiss(cancelled));
        PostgresError::cleaned(outcome, discarded)
    }
}

// --- [TRANSFER]

impl Restoration {
    pub async fn stage_recovered(&self, server: &Instance<'_>, archiving: &Archiving, recovery: &Recovery, preparation: Option<&Preparation>) -> Result<Restoration<Staged>, PostgresError> {
        self.admit(server).await?;
        let database = self.database.as_str();
        let transferring = async |isolated: IsolatedServer<'_>, _: RecoveryEnd| self.stage_from(server, &isolated, database, preparation).await;
        match self.staged(server).await {
            Err(PostgresError::Refused { .. }) => server.container().with_recovered(archiving, recovery, Some(database), transferring).await,
            staged => staged,
        }
    }

    pub async fn stage_from(&self, server: &Instance<'_>, source: &IsolatedServer<'_>, database: &str, preparation: Option<&Preparation>) -> Result<Restoration<Staged>, PostgresError> {
        let contents = async || {
            let mut definitions = Vec::new();
            source.capture(database, &["--section=pre-data", "--section=post-data"]).await?.write(&mut definitions).await?;
            Ok((Cursor::new(definitions), Some(Session { database, ..source.session })))
        };
        self.stage_contents(server, contents, source.end, preparation).await
    }
}

// --- [REPLAY]

impl Recovery {
    async fn replay<'run>(&self, session: Session<'run>, archiving: &Archiving, (directory, source): (&str, &str), database: Option<&str>) -> Result<(Postmaster<'run>, RecoveryEnd), PostgresError> {
        let (Session { docker, container, .. }, BaseBackup { label, bytes, .. }) = (session, self.backup());
        docker.upload(container, &archiving.uploads(directory)?).await?;
        let description = Program { docker, container, stanza: &archiving.stanza }.run("info", &["--output=json", &format!("--set={label}")]).await?;
        let others = self.databases_beside(&description, database)?;
        let present = session.clone_data(source, &others).await?;
        session.require_space(directory, bytes.saturating_sub(present)).await?;
        let replaying = async {
            let (mut postmaster, end) = self.restore(session, archiving, directory, &others).await?;
            let Some(database) = database else { return Ok((postmaster, end)) };
            let identified = format!("SELECT json_build_array((SELECT oid::bigint FROM pg_database WHERE datname = {}))", literal(database));
            let [oid] = postmaster.during(async |session| session.read::<[Option<u32>; 1]>(identified.as_bytes()).await).await?;
            let oid = oid.ok_or_else(|| PostgresError::refused(format_args!("database `{database}`"), format_args!("was not on the server at {}", self.target())))?;
            let (own, others): (Vec<u32>, Vec<u32>) = others.iter().partition(|&&other| other == oid);
            match own.as_slice() {
                [] => Ok((postmaster, end)),
                _ => {
                    postmaster.stop().await?;
                    self.restore(session, archiving, directory, &others).await
                }
            }
        };
        session.within_space(replaying).await
    }

    async fn restore<'run>(&self, session: Session<'run>, archiving: &Archiving, directory: &str, excluded: &[u32]) -> Result<(Postmaster<'run>, RecoveryEnd), PostgresError> {
        const ENDED_BEFORE_TARGET: &str = "F0000";
        const END: &[u8] = b"SELECT json_build_array((pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id, pg_last_wal_replay_lsn(), pg_last_xact_replay_timestamp())";
        let (Session { docker, container, .. }, settings) = (session, &self.backup().settings);
        Program { docker, container, stanza: &archiving.stanza }.run("restore", &self.restore_options(excluded).iter().map(String::as_str).collect_vec()).await?;
        let archive = [("restore_command", archiving.restore_command())];
        let replay_all = async |committed: Option<Timestamp>| Ok::<_, PostgresError>((session.serve(directory, settings, &archive).await?, Reached::EndOfWal, committed));
        let (mut postmaster, reached, former) = match self.stop() {
            None => replay_all(None).await?,
            Some(stop) => match session.serve(directory, settings, &chain!(archive.clone(), stop).collect_vec()).await {
                Err(ended) if sqlstate(&ended) == Some(ENDED_BEFORE_TARGET) => replay_all(last_transaction(&ended)).await?,
                started => (started?, Reached::Target, None),
            },
        };
        let (timeline, position, committed) = postmaster.during(async |session| session.read::<(u32, Lsn, Option<Timestamp>)>(END).await).await?;
        let is_whole = reached == Reached::Target || position > self.reaches();
        is_whole.ok_or_else(|| PostgresError::refused("archive", format_args!("ends at {position}, and led past {} when this recovery was chosen", self.reaches())))?;
        Ok((postmaster, RecoveryEnd { timeline, position, committed: committed.max(former), reached }))
    }

    const fn isolated<'run>(&'run self, session: Session<'run>, end: RecoveryEnd) -> IsolatedServer<'run> {
        let captured = match (self.target(), end.committed) {
            (Target::Instant { at, .. }, _) | (Target::Newest | Target::Position(_), Some(at)) => at,
            (Target::Newest | Target::Position(_), None) => self.backup().completed,
        };
        IsolatedServer { session, backup: self.backup(), captured, end: Some(end) }
    }
}

impl<'run> Session<'run> {
    async fn clone_data(self, source: &str, excluded: &[u32]) -> Result<u64, PostgresError> {
        const TABLESPACES: &str = r#"[ ! -d "$1/pg_tblspc" ] || find "$1/pg_tblspc" -mindepth 1 -maxdepth 1 -printf '%f\n'"#;
        const CLONE: &str = r#"
source=$1; shift
[ -e "$PGDATA/PG_VERSION" ] || [ -e "$PGDATA/backup.manifest" ] || ! cp --reflink=always "$source/PG_VERSION" "$PGDATA" 2>/dev/null ||
    cp --archive --reflink=always "$source/." "$PGDATA" 2>/dev/null || :
rm -f "$PGDATA/postmaster.pid"
du --summarize --total --block-size=1 "$PGDATA" "$@" 2>/dev/null | tail --lines=1 | cut --fields=1
"#;
        let tablespaces = self.run("sh", &["-ec", TABLESPACES, "sh", source], None).await?;
        let tablespaces = String::from_utf8_lossy(&tablespaces);
        PostgresError::unless("server", tablespaces.lines().map(|oid| format!("has tablespace {oid}, into which a recovery would write too")))?;
        let excluded = excluded.iter().map(|oid| format!("{source}/base/{oid}")).collect_vec();
        let present = self.write_data(&chain!(["sh", "-ec", CLONE, "sh", source], excluded.iter().map(String::as_str)).collect_vec()).await?;
        Ok(String::from_utf8_lossy(&present).trim_ascii().parse().unwrap_or_default())
    }

    async fn within_space<T>(self, work: impl Future<Output = Result<T, PostgresError>>) -> Result<T, PostgresError> {
        const EXHAUSTED: &str = r#"
available() { df --output=avail --block-size=1 "$PGDATA" | tail --lines=1; }
reserve=$(($(available) / 10))
until [ $(($(available))) -lt "$reserve" ]; do sleep 0.5; done
"#;
        const RELEASE: &str = r#"kill -KILL -- -1; rm -rf -- "$PGDATA" || rm -rf -- "$PGDATA""#;
        tokio::select! {
            biased;
            outcome = work => return outcome,
            exhausted = self.run("sh", &["-ec", EXHAUSTED], None) => drop(exhausted?),
        }
        self.run("sh", &["-c", RELEASE], None).await?;
        Err(PostgresError::refused("server", "keeps the last tenth of the space its disk had left, and the recovery needs more. Enlarge the disk, or recover on another one"))
    }

    async fn serve(self, directory: &str, settings: &BTreeMap<String, String>, recovery: &[(&str, String)]) -> Result<Postmaster<'run>, PostgresError> {
        const OUT_OF_MEMORY: &str = "53200";
        let (command, files) = server(directory, settings, None, &[ISOLATION.as_slice(), &RECOVERY].concat());
        self.docker.upload(self.container, &files).await?;
        self.run("sh", &["-ec", r#"rm -f "$PGDATA/postmaster.pid""#], None).await?;
        let recovery = recovery.iter().map(|(name, value)| format!("{name}={value}")).collect_vec();
        let mut limits = self.recorded_limits().await?;
        loop {
            let options = chain!(&limits, &recovery).flat_map(|setting| ["-c".to_owned(), setting.clone()]);
            match Postmaster::start(self, &chain!(command.iter().cloned(), options).collect_vec(), Duration::MAX).await {
                Err(ended) if sqlstate(&ended) == Some(OUT_OF_MEMORY) => match self.recorded_limits().await? {
                    raised if raised != limits => limits = raised,
                    _ => break Err(ended),
                },
                started => break started,
            }
        }
    }

    async fn recorded_limits(self) -> Result<Vec<String>, PostgresError> {
        const LIMITS: &str = r#"LC_ALL=C pg_controldata "$PGDATA" | awk -F ' setting: +' '$1 ~ /^max_/ { sub(/xact/, "transaction", $1); print $1 "=" $2 }'"#;
        let limits = self.run("sh", &["-ec", LIMITS], None).await?;
        Ok(String::from_utf8_lossy(&limits).lines().map(str::to_owned).collect())
    }
}

fn server_log(ended: &PostgresError) -> Option<&str> {
    let PostgresError::Docker(failure) = ended else { return None };
    let DockerError::Exited { source: CommandError { diagnostic, .. }, .. } = &**failure else { return None };
    Some(diagnostic.as_str())
}

fn sqlstate(ended: &PostgresError) -> Option<&str> { server_log(ended)?.lines().find_map(|line| line.split_once(" FATAL:  ")).map(|(code, _)| code) }

fn last_transaction(ended: &PostgresError) -> Option<Timestamp> { server_log(ended)?.lines().rev().find_map(|line| line.split_once("last completed transaction was at log time ")?.1.parse().ok()) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::successor::{Ready, Recovered, RecoveredLogins, Serving, Successor, SuccessorStage, UnarchivedWal};
