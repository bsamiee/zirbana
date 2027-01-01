use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::{io, path::Path};

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::{PgConnection, types::Json};
use uuid::Uuid;
use zirbana_registry::PinnedImage;

use super::volume::{Current, DataVolume, data_directory, parent};
use super::{IsolatedServer, RecoveryEnd};
use crate::docker::archiving::{Program, Source};
use crate::docker::containers::{Storage, VOLUME};
use crate::docker::programs::Session;
use crate::docker::{Configuration, Container, Instance, answering, logins::RestoredLogins};
use crate::errors::PostgresError;
use crate::pgbackrest::{Archiving, BackupKind, BaseBackup, Recovery, StanzaLock};
use crate::roles::ValidLogins;
use crate::server::{execute, identifier, literal};

// --- [VALUES] --------------------------------------------------------------------------

const RETIRE: &str = r#"for former do [ ! -e "$former/global/pg_control" ] || mv "$former/global/pg_control" "$former/global/pg_control.old"; done"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecoveredServer {
    pub end: RecoveryEnd,
    pub logins: RecoveredLogins,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct RecoveredLogins {
    pub ended: BTreeSet<String>,
    pub passwordless: BTreeSet<String>,
    pub withheld: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnarchivedWal {
    Refuse,
    Abandon,
}

#[derive(Deserialize)]
struct Login {
    secret: Option<String>,
    until: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SuccessorProgress {
    Unfinished,
    Recovered { end: RecoveryEnd, logins: Option<RecoveredLogins> },
    Ready(RecoveredServer),
    Serving(RecoveredServer),
}

impl SuccessorProgress {
    const fn end(&self) -> Option<RecoveryEnd> {
        match self {
            Self::Unfinished => None,
            Self::Recovered { end, .. } | Self::Ready(RecoveredServer { end, .. }) | Self::Serving(RecoveredServer { end, .. }) => Some(*end),
        }
    }

    const fn is_serving(&self) -> bool { matches!(self, Self::Serving(_)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuccessorRecord {
    pub successor: Successor,
    pub progress: SuccessorProgress = SuccessorProgress::Unfinished,
    ends_source: bool = false,
}

impl SuccessorRecord {
    async fn keep(self, session: Session<'_>) -> Result<Self, PostgresError> {
        const KEEP: &str = r#"mkdir -p "$(dirname "$1")"; cat >"$1.next"; sync "$1.next"; mv "$1.next" "$1"; sync "$(dirname "$1")""#;
        let written = serde_json::to_string(&self).map_err(io::Error::from)?;
        session.run("sh", &["-ec", KEEP, "sh", &self.successor.record_path()], Some(format!("{written}\n").as_bytes())).await.map(|_| self)
    }

    async fn settle(self, session: Session<'_>, current: Option<&Current>) -> Result<Self, PostgresError> {
        const WRITTEN: &str = r#"[ ! -e "$1/global/pg_control" ] || find "$1/global/pg_control" -newer "$2""#;
        let is_running = current.is_some_and(|current| current.is_running);
        let progress = match self.progress.clone() {
            SuccessorProgress::Ready(server) if current.is_some_and(|current| current.directory == self.successor.directory()) => SuccessorProgress::Serving(server),
            SuccessorProgress::Ready(RecoveredServer { end, .. }) | SuccessorProgress::Recovered { end, .. } if is_running => SuccessorProgress::Recovered { end, logins: None },
            SuccessorProgress::Ready(server) => {
                let written = session.script(WRITTEN, &[&self.successor.former, &self.successor.record_path()]).await?;
                if written.is_empty() { SuccessorProgress::Ready(server) } else { SuccessorProgress::Recovered { end: server.end, logins: Some(server.logins) } }
            }
            progress @ (SuccessorProgress::Unfinished | SuccessorProgress::Recovered { .. } | SuccessorProgress::Serving(_)) => progress,
        };
        if progress == self.progress { Ok(self) } else { Self { progress, ..self }.keep(session).await }
    }
}

struct Observed<'run> {
    session: Session<'run>,
    current: Option<Current>,
    folders: BTreeSet<String>,
    records: Vec<SuccessorRecord>,
}

impl<'run> Observed<'run> {
    async fn of(volume: &DataVolume, session: Session<'run>, folder: &str) -> Result<Self, PostgresError> {
        const LIST: &str = r#"[ ! -d "$1" ] || find "$1" -mindepth 1 -maxdepth 1 \( -type d -printf '%p\n' -o -name '*.json' -exec cat {} \; \)"#;
        let listed = session.script(LIST, &[folder]).await?;
        let (current, runs) = (volume.current().await?, volume.runs().await?);
        let (records, folders): (Vec<&str>, Vec<&str>) = listed.lines().partition(|line| line.starts_with('{'));
        let settling =
            records.into_iter().map(async |record| PostgresError::decode::<SuccessorRecord>("record of a recovery", Deserializer::from_str(record))?.settle(session, current.as_ref()).await);
        let records = join_all(settling).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let (abandoned, folders): (Vec<&str>, Vec<&str>) = folders.into_iter().partition(|folder| DataVolume::is_abandoned(folder, &runs));
        session.run("rm", &[&["-rf", "--"], &*abandoned].concat(), None).await?;
        let replaced = records.iter().filter(|record| record.progress.is_serving()).map(|record| record.successor.former.as_str());
        let replaced = replaced.filter(|former| !runs.contains_key(*former) && current.as_ref().is_none_or(|current| current.directory != *former));
        session.script(RETIRE, &replaced.collect_vec()).await?;
        Ok(Self { session, current, folders: folders.into_iter().map(str::to_owned).collect(), records })
    }

    fn is_on(&self, directory: &str) -> bool { self.current.as_ref().is_some_and(|current| current.directory == directory) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Successor {
    id: Uuid,
    former: String,
    recovery: Recovery,
}

impl Successor {
    pub async fn of(server: &Instance<'_>, recovery: Recovery) -> Result<Self, PostgresError> {
        let (container, found) = (server.container(), recovery.backup().position.system);
        server.system.filter(|&expected| expected != found).map_or(Ok(()), |expected| Err(PostgresError::ClusterMismatch { expected, found }))?;
        let serving = container.docker.container(&container.primary_name()).await?;
        let former = serving.as_ref().and_then(data_directory).unwrap_or_else(|| container.data_directory.to_owned());
        Path::new(parent(&former))
            .starts_with(VOLUME)
            .ok_or_else(|| PostgresError::refused("server", format_args!("keeps its data in `{former}`, beside which its volume has no room for a folder")))?;
        Ok(Self { id: Uuid::now_v7(), former, recovery })
    }

    pub fn directory(&self) -> String { format!("{}/{}", parent(&self.former), self.id.simple()) }
    pub fn former_directory(&self) -> &str { &self.former }
    pub const fn recovery(&self) -> &Recovery { &self.recovery }

    pub async fn run(&self, server: &Instance<'_>, configuration: &Configuration, logins: &ValidLogins<'_>, lock: &impl StanzaLock) -> Result<RecoveredServer, PostgresError> {
        let is_archived = configuration.storage == Storage::Durable && configuration.archiving.is_some();
        is_archived.ok_or_else(|| self.refused("needs a server that keeps its data on a volume and archives them"))?;
        self.stage(server, lock.archiving()).await?;
        let recovered = self.prepare(server, lock.archiving(), logins, UnarchivedWal::Refuse).await?;
        self.install(server, async |successor: &Instance<'_>| successor.run(configuration).await.map(drop)).await?;
        self.archive(server, lock).await.map(|()| recovered)
    }

    fn record_path(&self) -> String { format!("{}.json", self.directory()) }

    // --- [RECOVERY]

    pub async fn stage(&self, server: &Instance<'_>, archiving: &Archiving) -> Result<RecoveryEnd, PostgresError> {
        const SETTLE: &[u8] = b"ALTER SYSTEM RESET restore_command;\nALTER SYSTEM RESET recovery_target_timeline;\nSELECT pg_current_xact_id();\n";
        let staging = async |observed: Observed<'_>, record: SuccessorRecord| {
            if let Some(end) = record.progress.end() {
                return Ok(end);
            }
            self.require_place(&observed, &self.former)?;
            let (session, record) = (observed.session, record.keep(observed.session).await?);
            let (recovery, postmaster, end) = self.recovery.replay(session, archiving, &self.directory(), &self.former, &[]).await?;
            postmaster.finish(async |session| session.psql(SETTLE, &[]).await).await?;
            let successor = Self { recovery, ..self.clone() };
            SuccessorRecord { successor, progress: SuccessorProgress::Recovered { end, logins: None }, ..record }.keep(session).await.map(|_| end)
        };
        self.advance(server, &self.directory(), staging).await
    }

    pub async fn with_recovered<T>(&self, server: &Instance<'_>, work: impl AsyncFnOnce(IsolatedServer<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let directory = self.directory();
        let reading = async |observed: Observed<'_>, SuccessorRecord { successor: Self { recovery, .. }, progress, .. }: SuccessorRecord| {
            (!progress.is_serving()).ok_or_else(|| self.serving())?;
            let end = progress.end().ok_or_else(|| self.unstaged())?;
            let postmaster = observed.session.serve(&directory, &recovery.backup().settings, &[]).await?;
            postmaster.finish(async |session| work(IsolatedServer { session, captured: Some(end.until) }).await).await
        };
        self.advance(server, &directory, reading).await
    }

    // --- [PREPARATION]

    pub async fn prepare(&self, server: &Instance<'_>, archiving: &Archiving, logins: &ValidLogins<'_>, unarchived: UnarchivedWal) -> Result<RecoveredServer, PostgresError> {
        let preparing = async |observed: Observed<'_>, record: SuccessorRecord| {
            let (end, admitted) = match &record.progress {
                SuccessorProgress::Unfinished => return Err(self.unstaged()),
                SuccessorProgress::Ready(server) | SuccessorProgress::Serving(server) => return Ok(server.clone()),
                SuccessorProgress::Recovered { end, logins } => (*end, logins.clone()),
            };
            self.require_place(&observed, &self.former)?;
            let session = observed.session;
            let (record, logins) = match admitted {
                Some(logins) => (record, logins),
                None => {
                    self.require_timeline(server, session, archiving, end.timeline).await?;
                    let current = self.current_logins(server).await?;
                    let logins = record.successor.set_logins(server, session, logins, current.as_ref()).await?;
                    let (ends_source, progress) = (record.ends_source || current.is_some(), SuccessorProgress::Recovered { end, logins: Some(logins.clone()) });
                    (SuccessorRecord { progress, ends_source, ..record }.keep(session).await?, logins)
                }
            };
            match self.end_source(server, session, archiving, unarchived).await {
                Err(refused) if record.ends_source => PostgresError::cleaned(Err(refused), self.resume_source(server).await),
                ended => ended,
            }?;
            let recovered = RecoveredServer { end, logins };
            SuccessorRecord { progress: SuccessorProgress::Ready(recovered.clone()), ..record }.keep(session).await.map(|_| recovered)
        };
        self.advance(server, &self.directory(), preparing).await
    }

    async fn require_timeline(&self, server: &Instance<'_>, session: Session<'_>, archiving: &Archiving, timeline: u32) -> Result<(), PostgresError> {
        let archived = Program::configured(session, archiving, &self.directory()).await?.reader(server.concurrency).timelines(self.recovery.backup().position.system).await?;
        let is_free = archived.last().is_none_or(|&newest| newest < timeline);
        is_free.ok_or_else(|| self.refused(format_args!("began timeline {timeline}, which another server has archived meanwhile. Undo it and recover again")))
    }

    async fn current_logins(&self, server: &Instance<'_>) -> Result<Option<BTreeMap<String, Login>>, PostgresError> {
        const LOGINS: &str =
            "SELECT jsonb_object_agg(rolname, jsonb_build_object('secret', rolpassword, 'until', coalesce(rolvaliduntil::text, 'infinity'))) FROM pg_catalog.pg_authid WHERE rolcanlogin";
        let reading = async |connection: &mut PgConnection| Ok(sqlx::query_scalar::<_, Json<BTreeMap<String, Login>>>(LOGINS).fetch_one(connection).await?.0);
        match server.with_cluster(server.administrator.database, reading).await {
            Err(lost) if lost.is_unreachable() => Ok(None),
            logins => logins.map(Some),
        }
    }

    async fn set_logins(&self, server: &Instance<'_>, session: Session<'_>, valid: &ValidLogins<'_>, current: Option<&BTreeMap<String, Login>>) -> Result<RecoveredLogins, PostgresError> {
        const CONFIGURATION: &str = r#"for file in postgresql.conf postgresql.auto.conf pg_hba.conf pg_ident.conf; do [ ! -e "$1/$file" ] || cp --archive "$1/$file" "$PGDATA"; done"#;
        session.script(CONFIGURATION, &[&self.former]).await?;
        let postmaster = session.serve(&self.directory(), &self.recovery.backup().settings, &[]).await?;
        let setting = async |session: Session<'_>| {
            let RestoredLogins { ended, withheld, unmanaged } = valid.restore(session, server.owner).await?;
            let statements = unmanaged.iter().filter_map(|(role, &can_login)| match current.and_then(|logins| logins.get(role)) {
                Some(Login { secret: Some(secret), until }) => Some(format!("ALTER ROLE {} LOGIN PASSWORD {} VALID UNTIL {}", identifier(role), literal(secret), literal(until))),
                Some(Login { secret: None, .. }) | None => can_login.then(|| format!("ALTER ROLE {} PASSWORD NULL", identifier(role))),
            });
            session.psql(statements.format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string().as_bytes(), &[]).await?;
            let is_unknown = |role: &str| current.is_none_or(|logins| !logins.contains_key(role));
            let passwordless = unmanaged.into_iter().filter(|(role, can_login)| *can_login && is_unknown(role)).map(|(role, _)| role).collect();
            Ok::<_, PostgresError>(RecoveredLogins { ended, passwordless, withheld: withheld.into_keys().collect() })
        };
        postmaster.finish(setting).await
    }

    async fn end_source(&self, server: &Instance<'_>, session: Session<'_>, archiving: &Archiving, unarchived: UnarchivedWal) -> Result<(), PostgresError> {
        const LAST_TRANSACTION: &str = "SELECT pg_current_xact_id() WHERE NOT pg_is_in_recovery()";
        const ENDED: &str = r#"
[ ! -e "$1/global/pg_control" ] || {
    LC_ALL=C pg_controldata "$1" | awk -F ': +' '$1 == "Database cluster state" { print $2 }'
    find "$1/pg_wal/archive_status" -name '*.ready' -printf '%f\n' | sort
}
"#;
        let source = server.container();
        drop(server.with_cluster(server.administrator.database, async |connection| Ok(execute(connection, LAST_TRANSACTION.to_owned()).await?)).await);
        source.docker.stop(&source.primary_name()).await?;
        let ended = session.script(ENDED, &[&self.former]).await?;
        let (state, waiting) = ended.split_once('\n').unwrap_or_default();
        let program = Program::configured(session, archiving, &self.former).await?;
        let pushing = waiting.lines().filter_map(|name| name.strip_suffix(".ready")).map(async |name| {
            let pushed = program.run("archive-push", &["--no-archive-async", &format!("{}/pg_wal/{name}", self.former)]).await;
            pushed.err().map(|failure| format!("would lose `{name}` of its WAL, as {}", Report::new(failure)))
        });
        let unpushed = stream::iter(pushing).buffer_unordered(server.concurrency.get()).collect::<Vec<_>>().await;
        let is_cut = !matches!(state, "" | "shut down");
        let losses = unpushed.into_iter().flatten().chain(is_cut.then(|| format!("ended in state `{state}`, so the end of its WAL is in no archive")));
        match unarchived {
            UnarchivedWal::Refuse => PostgresError::unless("former server", losses),
            UnarchivedWal::Abandon => Ok(()),
        }
    }

    // --- [EXCHANGE]

    pub async fn install<E: From<PostgresError>>(&self, server: &Instance<'_>, serve: impl AsyncFnOnce(&Instance<'_>) -> Result<(), E>) -> Result<(), E> {
        let directory = self.directory();
        let admitting = async |observed: Observed<'_>, record: SuccessorRecord| match record.progress {
            SuccessorProgress::Unfinished | SuccessorProgress::Recovered { .. } => Err(self.refused("is not prepared to serve, or its former server ran since. Prepare it again")),
            SuccessorProgress::Ready(_) => self.require_place(&observed, &self.former),
            SuccessorProgress::Serving(_) => self.require_place(&observed, &directory),
        };
        self.advance(server, &directory, admitting).await?;
        serve(&Container { data_directory: &directory, ..server.container() }.server(**server)).await?;
        let confirming = async |_: Observed<'_>, record: SuccessorRecord| record.progress.is_serving().ok_or_else(|| self.refused(format_args!("does not run on its data in `{directory}`")));
        Ok(self.advance(server, &directory, confirming).await?)
    }

    pub async fn archive(&self, server: &Instance<'_>, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        let directory = self.directory();
        self.advance(server, &directory, async |observed, _| observed.is_on(&directory).ok_or_else(|| self.refused("no longer serves"))).await?;
        let successor = Container { data_directory: &directory, ..server.container() }.server(**server);
        let begins_timeline = |backups: &[BaseBackup], source: &Source| {
            let is_followed = backups.iter().any(|backup| (backup.kind, backup.position.timeline) == (BackupKind::Full, source.writer.timeline));
            (!is_followed).then_some(BackupKind::Full)
        };
        successor.back_up_if(lock, begins_timeline).await.map(drop)
    }

    pub async fn undo(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let directory = self.directory();
        let undoing = async |observed: Observed<'_>, record: SuccessorRecord| {
            (!record.progress.is_serving() && !observed.is_on(&directory)).ok_or_else(|| self.serving())?;
            let session = observed.session;
            let SuccessorRecord { ends_source, .. } = SuccessorRecord { progress: SuccessorProgress::Unfinished, ..record }.keep(session).await?;
            session.run("rm", &["-rf", "--", &directory], None).await?;
            if ends_source && observed.is_on(&self.former) {
                self.resume_source(server).await?;
            }
            session.run("rm", &["-f", "--", &self.record_path()], None).await.map(drop)
        };
        self.advance(server, &directory, undoing).await
    }

    // --- [FORMER_DATA]

    pub async fn with_former<T>(&self, server: &Instance<'_>, work: impl AsyncFnOnce(IsolatedServer<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        const REVIVE: &str = r#"[ -e "$PGDATA/global/pg_control" ] || mv "$PGDATA/global/pg_control.old" "$PGDATA/global/pg_control""#;
        let reading = async |observed: Observed<'_>, record: SuccessorRecord| {
            self.require_replaced(&observed, &record)?;
            observed.folders.contains(&self.former).ok_or_else(|| self.refused("no longer has its former data"))?;
            let session = observed.session;
            session.script(REVIVE, &[]).await?;
            let postmaster = session.serve(&self.former, &record.successor.recovery.backup().settings, &[]).await?;
            let worked = postmaster.finish(async |session| work(IsolatedServer { session, .. }).await).await;
            PostgresError::cleaned(worked, session.script(RETIRE, &[&self.former]).await.map(drop))
        };
        self.advance(server, &self.former, reading).await
    }

    pub async fn forget(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let forgetting = async |observed: Observed<'_>, record: SuccessorRecord| {
            self.require_replaced(&observed, &record)?;
            observed.session.run("rm", &["-rf", "--", &self.former], None).await.map(drop)
        };
        self.advance(server, &self.directory(), forgetting).await
    }

    fn require_replaced(&self, observed: &Observed<'_>, record: &SuccessorRecord) -> Result<(), PostgresError> {
        record.progress.is_serving().ok_or_else(|| self.refused("has not replaced its former data"))?;
        (!observed.is_on(&self.former)).ok_or_else(|| self.refused("gave its place back to its former data"))
    }

    // --- [REFUSALS]

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("server recovered to {}", self.recovery.target()), reason) }
    fn unstaged(&self) -> PostgresError { self.refused("is not recovered yet") }
    fn serving(&self) -> PostgresError { self.refused("already serves") }

    fn require_place(&self, observed: &Observed<'_>, directory: &str) -> Result<(), PostgresError> {
        let other = observed.current.as_ref().map(|current| &current.directory).filter(|current| *current != directory);
        other.map_or(Ok(()), |other| Err(self.refused(format_args!("expects the server on `{directory}`, and `{other}` serves"))))
    }

    // --- [ADVANCE]

    async fn advance<T>(&self, server: &Instance<'_>, directory: &str, change: impl AsyncFnOnce(Observed<'_>, SuccessorRecord) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let container = server.container();
        let primary = container.primary_name();
        container.docker.recover(|name| name == primary).await?;
        let volume = DataVolume::of(&container, container.recovery_image(self.recovery.backup()).await?).await?.retained(container.name).await?;
        volume.end_run(directory).await?;
        let changing = async |session: Session<'_>| {
            let observed = Observed::of(&volume, session, parent(directory)).await?;
            let record = observed.records.iter().find(|record| record.successor.id == self.id).cloned();
            change(observed, record.unwrap_or_else(|| SuccessorRecord { successor: self.clone(), .. })).await
        };
        volume.with_directory(directory, changing).await
    }

    async fn resume_source(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let container = server.container();
        let Some(source) = container.docker.container(&container.primary_name()).await? else { return Ok(()) };
        container.docker.launch(&source.id).await?;
        answering(async || server.with_cluster(server.administrator.database, async |_| Ok(())).await).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn successors(&self, image: &PinnedImage) -> Result<Vec<SuccessorRecord>, PostgresError> {
        let container = self.container();
        let volume = DataVolume::of(&container, container.docker.acquire(image, None).await?.id.to_string()).await?;
        let folder = parent(container.data_directory);
        let listing = async |session: Session<'_>| {
            let Observed { folders, records, .. } = Observed::of(&volume, session, folder).await?;
            Ok::<_, PostgresError>(records.into_iter().filter(|record| !record.progress.is_serving() || folders.contains(&record.successor.former)).collect())
        };
        volume.with_directory(folder, listing).await
    }
}
