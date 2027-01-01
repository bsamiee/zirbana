use core::{iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Cursor;

use itertools::{Itertools, chain};
use jiff::Timestamp;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWrite;
use zirbana_docker::DockerError;
use zirbana_terminal::process::CommandError;

use self::volume::DataVolume;
use super::containers::server;
use super::programs::{ISOLATION, Postmaster, Session};
use super::{Container, Instance, archiving::Program, capture::Dump, manifest::DIRECTORY};
use super::{preparation::Preparation, restoration::Restoration, restoration::RestoredCopy};
use crate::backup::Snapshot;
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::{Archiving, Recovery};
use crate::replication::Lsn;

// --- [MODULES] -------------------------------------------------------------------------

mod successor;
mod volume;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
#[display("{reached} at {position} of timeline {timeline}, with every transaction up to {until}")]
pub struct RecoveryEnd {
    pub timeline: u32,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub position: Lsn,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub until: Timestamp,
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

#[derive(Debug, Clone, Copy)]
pub struct IsolatedServer<'run> {
    pub(super) session: Session<'run>,
    pub(super) captured: Option<Timestamp> = None,
}

impl IsolatedServer<'_> {
    pub async fn read<T: DeserializeOwned>(&self, database: &str, sql: &str) -> Result<Vec<T>, PostgresError> { Session { database, ..self.session }.read_lines(sql.as_bytes(), &[]).await }
    pub async fn databases(&self) -> Result<Vec<String>, PostgresError> { self.read(ADMINISTRATOR, "SELECT to_jsonb(datname::text) FROM pg_database WHERE datallowconn ORDER BY datname").await }

    pub async fn verify(&self, databases: &[&str]) -> Result<(), PostgresError> {
        const REMOVAL: &str = "SELECT to_jsonb('DROP EXTENSION amcheck'::text) WHERE NOT EXISTS (SELECT FROM pg_extension WHERE extname = 'amcheck')";
        let every = if databases.is_empty() { self.databases().await? } else { Vec::new() };
        for database in chain!(databases.iter().copied(), every.iter().map(String::as_str)) {
            let removal = self.read::<String>(database, REMOVAL).await?.concat();
            let verified = self.session.check_relations(database).await;
            let removed = Session { database, ..self.session }.psql(removal.as_bytes(), &[]).await;
            verified.and(removed.map(drop))?;
        }
        Ok(())
    }

    pub async fn dump(&self, database: &str, archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> { self.capture(database, &[], archive).await }

    async fn capture(&self, database: &str, sections: &[&str], archive: &mut (impl AsyncWrite + Unpin)) -> Result<Snapshot, PostgresError> {
        const ORIGIN: &str = concat!("SELECT json_build_array(checkpoint_time, system_identifier, (", include_str!("recovery/settings.sql"), ")) FROM pg_control_checkpoint(), pg_control_system()");
        let Self { session, captured } = *self;
        let (last_checkpoint, system, settings) = session.read::<(Timestamp, u64, BTreeMap<String, String>)>(ORIGIN.as_bytes()).await?;
        let image = session.commands.client.image_of(session.commands.container).await?.portable();
        session.run("rm", &["-rf", "--", DIRECTORY], None).await?;
        let snapshot = Snapshot { database: database.to_owned(), captured: captured.unwrap_or(last_checkpoint), system, image, settings, .. };
        Dump { snapshot, session: Session { database, ..session }, sections, .. }.write(archive).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ISOLATION]

impl Container<'_> {
    pub async fn with_recovered<T>(
        &self,
        archiving: &Archiving,
        recovery: &Recovery,
        databases: &[&str],
        work: impl AsyncFnOnce(IsolatedServer<'_>, RecoveryEnd) -> Result<T, PostgresError>,
    ) -> Result<T, PostgresError> {
        let volume = DataVolume::of(self, self.recovery_image(recovery.backup()).await?).await?;
        let recovering = async |session: Session<'_>, directory: &str| {
            let (_, mut postmaster, end) = recovery.replay(session, archiving, directory, self.data_directory, databases).await?;
            postmaster.during(async |session| work(IsolatedServer { session, captured: Some(end.until) }, end).await).await
        };
        volume.isolated(self.data_directory, recovering).await
    }
}

// --- [TRANSFER]

impl Instance<'_> {
    pub async fn stage_recovered(&self, restorations: &[&Restoration], archiving: &Archiving, recovery: &Recovery, preparation: Option<&Preparation>) -> Result<Vec<RestoredCopy>, PostgresError> {
        let mut copies = Vec::with_capacity(restorations.len());
        for restoration in restorations {
            copies.push(restoration.admit(self).await?);
        }
        let missing = iter::zip(restorations, &copies).filter(|(_, copy)| copy.is_none()).map(|(restoration, _)| restoration.database.as_str()).collect_vec();
        if missing.is_empty() {
            return Ok(copies.into_iter().flatten().collect());
        }
        let transferring = async |isolated: IsolatedServer<'_>, end: RecoveryEnd| {
            let mut copies = Vec::with_capacity(restorations.len());
            for restoration in restorations {
                let contents = async || {
                    let (database, mut definitions) = (restoration.database.as_str(), Vec::new());
                    isolated.capture(database, &["--section=pre-data", "--section=post-data"], &mut definitions).await?;
                    Ok((Cursor::new(definitions), Some(Session { database, ..isolated.session })))
                };
                copies.push(restoration.stage_contents(self, contents, Some(end), preparation).await?);
            }
            Ok(copies)
        };
        self.container().with_recovered(archiving, recovery, &missing, transferring).await
    }
}

// --- [REPLAY]

impl Recovery {
    async fn replay<'run>(&self, session: Session<'run>, archiving: &Archiving, directory: &str, source: &str, databases: &[&str]) -> Result<(Self, Postmaster<'run>, RecoveryEnd), PostgresError> {
        const RELEASE: &str = r#"kill -KILL -- -1; rm -rf -- "$PGDATA" || rm -rf -- "$PGDATA""#;
        let reader = Program::configured(session, archiving, directory).await?.reader(archiving.processes.into());
        let recovery = reader.available(self).await?;
        let others = reader.databases_beside(&recovery, databases).await?;
        let present = session.clone_data(source, &others).await?;
        session.require_space(directory, recovery.backup().bytes.saturating_sub(present)).await?;
        let replaying = async {
            let (mut postmaster, end) = recovery.restore(session, archiving, directory, &others).await?;
            let present = postmaster.during(async |session| session.read::<BTreeMap<String, u32>>(b"SELECT json_object_agg(datname, oid::bigint) FROM pg_database").await).await?;
            let absent = |name: &str| PostgresError::refused(format_args!("database `{name}`"), format_args!("was not on the server at {}", recovery.target()));
            let named = databases.iter().map(|name| present.get(*name).copied().ok_or_else(|| absent(name))).collect::<Result<BTreeSet<_>, _>>()?;
            let unnamed = others.iter().copied().filter(|other| !named.contains(other)).collect_vec();
            if unnamed.len() == others.len() {
                return Ok((postmaster, end));
            }
            postmaster.stop().await?;
            recovery.restore(session, archiving, directory, &unnamed).await
        };
        match session.within_space(directory, None, replaying).await? {
            Some((postmaster, end)) => Ok((recovery, postmaster, end)),
            None => {
                session.run("sh", &["-c", RELEASE], None).await?;
                Err(PostgresError::refused("server", "keeps the last tenth of the space its disk had left, and the recovery needs more. Enlarge the disk, or recover on another one"))
            }
        }
    }

    async fn restore<'run>(&self, session: Session<'run>, archiving: &Archiving, directory: &str, excluded: &[u32]) -> Result<(Postmaster<'run>, RecoveryEnd), PostgresError> {
        const ENDED_BEFORE_TARGET: &str = "F0000";
        const END: &[u8] = b"SELECT json_build_array((pg_split_walfile_name(pg_walfile_name(pg_current_wal_lsn()))).timeline_id, pg_last_wal_replay_lsn(), pg_last_xact_replay_timestamp())";
        let settings = &self.backup().settings;
        Program { commands: session.commands, stanza: &archiving.stanza }.run("restore", &self.restore_options(excluded).iter().map(String::as_str).collect_vec()).await?;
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
        let until = committed.max(former).map_or(self.until(), |committed| committed.max(self.until()));
        Ok((postmaster, RecoveryEnd { timeline, position, until, reached }))
    }
}

impl<'run> Session<'run> {
    pub(super) async fn recorded_limits(self) -> Result<Vec<String>, PostgresError> {
        const LIMITS: &str = r#"LC_ALL=C pg_controldata "$PGDATA" | awk -F ' setting: +' '$1 ~ /^max_/ { sub(/xact/, "transaction", $1); print $1 "=" $2 }'"#;
        Ok(self.script(LIMITS, &[]).await?.lines().map(str::to_owned).collect())
    }

    async fn clone_data(self, source: &str, excluded: &[u32]) -> Result<u64, PostgresError> {
        const TABLESPACES: &str = r#"[ ! -d "$1/pg_tblspc" ] || find "$1/pg_tblspc" -mindepth 1 -maxdepth 1 -printf '%f\n'"#;
        const CLONE: &str = r#"
source=$1; shift
[ -e "$PGDATA/PG_VERSION" ] || [ -e "$PGDATA/backup.manifest" ] || ! cp --reflink=always "$source/PG_VERSION" "$PGDATA" 2>/dev/null ||
    cp --archive --reflink=always "$source/." "$PGDATA" 2>/dev/null || :
rm -f "$PGDATA/postmaster.pid"
du --summarize --total --block-size=1 "$PGDATA" "$@" 2>/dev/null | tail --lines=1 | cut --fields=1
"#;
        let tablespaces = self.script(TABLESPACES, &[source]).await?;
        PostgresError::unless("server", tablespaces.lines().map(|oid| format!("has tablespace {oid}, into which a recovery would write too")))?;
        let excluded = excluded.iter().map(|oid| format!("{source}/base/{oid}")).collect_vec();
        let present = self.write_data(&chain!(["sh", "-ec", CLONE, "sh", source], excluded.iter().map(String::as_str)).collect_vec()).await?;
        Ok(String::from_utf8_lossy(&present).trim_ascii().parse().unwrap_or_default())
    }

    async fn serve(self, directory: &str, settings: &BTreeMap<String, String>, recovery: &[(&str, String)]) -> Result<Postmaster<'run>, PostgresError> {
        const OUT_OF_MEMORY: &str = "53200";
        const RECOVERY: [(&str, &str); 9] = [
            ("archive_command", ""),
            ("archive_mode", "on"),
            ("hot_standby", "off"),
            ("lc_messages", "C"),
            ("log_destination", "stderr"),
            ("log_line_prefix", "%e "),
            ("log_min_messages", "fatal,startup:log"),
            ("logging_collector", "off"),
            ("recovery_target_action", "promote"),
        ];
        let (command, files) = server(directory, settings, None, &[ISOLATION.as_slice(), &RECOVERY].concat());
        self.commands.client.upload(self.commands.container, &files).await?;
        self.script(r#"rm -f "$PGDATA/postmaster.pid""#, &[]).await?;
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
}

fn server_log(ended: &PostgresError) -> Option<&str> {
    let PostgresError::Docker(failure) = ended else { return None };
    let DockerError::Exited { source: CommandError { diagnostic, .. }, .. } = &**failure else { return None };
    Some(diagnostic.as_str())
}

fn sqlstate(ended: &PostgresError) -> Option<&str> { server_log(ended)?.lines().find_map(|line| line.split_once(" FATAL:  ")).map(|(code, _)| code) }
fn last_transaction(ended: &PostgresError) -> Option<Timestamp> { server_log(ended)?.lines().rev().find_map(|line| line.split_once("last completed transaction was at log time ")?.1.parse().ok()) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::successor::{RecoveredLogins, RecoveredServer, Successor, SuccessorProgress, SuccessorRecord, UnarchivedWal};
