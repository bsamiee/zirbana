use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::{io, path::Path};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Itertools, chain};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Deserializer;
use sqlx::FromRow;
use uuid::Uuid;
use zirbana_registry::PinnedImage;

use super::volume::{Current, DataVolume, data_directory, parent};
use super::{IsolatedServer, RecoveryEnd};
use crate::docker::archiving::Program;
use crate::docker::containers::{Storage, VOLUME};
use crate::docker::programs::{OfflineServer, Session};
use crate::docker::restoration::{Planned, Reversible};
use crate::docker::{Configuration, Container, Instance, answering, logins::RestoredLogins};
use crate::errors::{Cause, PostgresError};
use crate::pgbackrest::{Archiving, BackupKind, Recovery, StanzaLock};
use crate::roles::ValidLogins;
use crate::server::{identifier, literal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovered {
    pub end: RecoveryEnd,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ready {
    pub end: RecoveryEnd,
    pub logins: RecoveredLogins,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Serving {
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

impl Reversible for Recovered {}

impl Reversible for Ready {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SuccessorStage {
    Planned(Successor),
    Recovered(Successor<Recovered>),
    Ready(Successor<Ready>),
    Serving(Successor<Serving>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnarchivedWal {
    Refuse,
    Abandon,
}

// --- [RECORDS]

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    successor: Successor,
    ends_source: bool,
    progress: Progress,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Progress {
    Unfinished,
    Recovered(Recovered),
    Admitted(Ready),
    Ready(Ready),
    Serving(Serving),
}

impl Progress {
    const fn end(&self) -> Option<RecoveryEnd> {
        match self {
            Self::Unfinished => None,
            Self::Recovered(Recovered { end }) | Self::Admitted(Ready { end, .. }) | Self::Ready(Ready { end, .. }) | Self::Serving(Serving { end, .. }) => Some(*end),
        }
    }
}

impl Record {
    async fn keep(self, session: Session<'_>) -> Result<Self, PostgresError> {
        const KEEP: &str = r#"mkdir -p "$(dirname "$1")"; cat >"$1.next"; sync "$1.next"; mv "$1.next" "$1"; sync "$(dirname "$1")""#;
        let written = serde_json::to_string(&self).map_err(io::Error::from)?;
        session.run("sh", &["-ec", KEEP, "sh", &self.successor.record_path()], Some(format!("{written}\n").as_bytes())).await.map(|_| self)
    }

    async fn settle(self, session: Session<'_>, current: Option<&Current>) -> Result<Self, PostgresError> {
        match self.progress {
            Progress::Ready(Ready { end, logins }) if current.is_some_and(|current| current.directory == self.successor.directory()) =>
                Self { progress: Progress::Serving(Serving { end, logins }), ..self }.keep(session).await,
            progress => Ok(Self { progress, ..self }),
        }
    }

    fn stage(self, current: Option<&Current>) -> SuccessorStage {
        let Self { successor, progress, .. } = self;
        match progress {
            Progress::Unfinished => SuccessorStage::Planned(successor),
            Progress::Recovered(recovered) => SuccessorStage::Recovered(successor.at(recovered)),
            Progress::Admitted(Ready { end, .. }) => SuccessorStage::Recovered(successor.at(Recovered { end })),
            Progress::Ready(Ready { end, .. }) if current.is_some_and(|current| current.is_running) => SuccessorStage::Recovered(successor.at(Recovered { end })),
            Progress::Ready(ready) => SuccessorStage::Ready(successor.at(ready)),
            Progress::Serving(serving) => SuccessorStage::Serving(successor.at(serving)),
        }
    }
}

struct Observed<'run> {
    session: Session<'run>,
    current: Option<Current>,
    folders: BTreeSet<String>,
    records: Vec<Record>,
}

impl<'run> Observed<'run> {
    async fn of(volume: &DataVolume, session: Session<'run>, folder: &str) -> Result<Self, PostgresError> {
        const LIST: &str = r#"[ ! -d "$1" ] || find "$1" -mindepth 1 -maxdepth 1 \( -type d -printf '%p\n' -o -name '*.json' -exec cat {} \; \)"#;
        const RETIRE: &str = r#"for former do [ ! -e "$former/global/pg_control" ] || mv "$former/global/pg_control" "$former/global/pg_control.old"; done"#;
        let listed = session.run("sh", &["-ec", LIST, "sh", folder], None).await?;
        let (current, runs) = (volume.current().await?, volume.runs().await?);
        let listed = String::from_utf8_lossy(&listed);
        let (records, folders): (Vec<&str>, Vec<&str>) = listed.lines().partition(|line| line.starts_with('{'));
        let settling = records.into_iter().map(async |record| PostgresError::decode::<Record>("record of a recovery", Deserializer::from_str(record))?.settle(session, current.as_ref()).await);
        let records = join_all(settling).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let abandoned = folders.iter().copied().filter(|folder| DataVolume::is_abandoned(folder, &runs));
        session.run("rm", &chain!(["-rf", "--"], abandoned).collect_vec(), None).await?;
        let replaced = records.iter().filter(|record| matches!(record.progress, Progress::Serving(_))).map(|record| record.successor.former.as_str());
        let replaced = replaced.filter(|former| !runs.contains_key(*former) && current.as_ref().is_none_or(|current| current.directory != *former));
        session.run("sh", &chain!(["-ec", RETIRE, "sh"], replaced).collect_vec(), None).await?;
        let folders = folders.into_iter().filter(|folder| !DataVolume::is_abandoned(folder, &runs)).map(str::to_owned).collect();
        Ok(Self { session, current, folders, records })
    }

    fn serves(&self, directory: &str) -> bool { self.current.as_ref().is_some_and(|current| current.directory == directory) }

    fn record(&self, id: Uuid) -> Option<&Record> { self.records.iter().find(|record| record.successor.id == id) }
}

#[derive(FromRow)]
struct Login {
    name: String,
    secret: Option<String>,
    until: String,
}

// --- [SUCCESSOR]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Successor<S = Planned> {
    id: Uuid,
    former: String,
    recovery: Recovery,
    pub stage: S,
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
        Ok(Self { id: Uuid::now_v7(), former, recovery, stage: Planned })
    }

    pub fn along(&self, recovery: Recovery) -> Self { Self { recovery, ..self.clone() } }

    pub async fn run(&self, server: &Instance<'_>, configuration: &Configuration, logins: &ValidLogins<'_>, lock: &impl StanzaLock) -> Result<Successor<Serving>, PostgresError> {
        let archiving = configuration.archiving.as_ref().ok_or_else(|| self.refused("has no archive to come from"))?;
        (configuration.storage == Storage::Durable).ok_or_else(|| self.refused("needs a server that keeps its data on a volume"))?;
        let ready = self.stage(server, archiving).await?.prepare(server, archiving, logins, UnarchivedWal::Refuse).await?;
        let serving = ready.install(server, async |successor: &Instance<'_>| successor.run(configuration).await.map(drop)).await?;
        serving.archive(server, archiving, lock).await.map(|()| serving)
    }

    pub async fn stage(&self, server: &Instance<'_>, archiving: &Archiving) -> Result<Successor<Recovered>, PostgresError> {
        const SETTLE: &[u8] = b"ALTER SYSTEM RESET restore_command;\nALTER SYSTEM RESET recovery_target_timeline;\nSELECT pg_current_xact_id();\n";
        let staged = |record: &Record| Some(record.successor.at(Recovered { end: record.progress.end()? }));
        let staging = async |observed: Observed<'_>| match observed.record(self.id).and_then(staged) {
            Some(recovered) => Ok(recovered),
            None => {
                self.require_former(&observed)?;
                let (session, ends_source) = (observed.session, observed.record(self.id).is_some_and(|record| record.ends_source));
                let record = Record { successor: self.clone(), ends_source, progress: Progress::Unfinished }.keep(session).await?;
                let (mut postmaster, end) = self.recovery.replay(session, archiving, (&self.directory(), &self.former), None).await?;
                postmaster.during(async |session| session.psql(SETTLE, &[]).await).await?;
                postmaster.stop().await?;
                Record { progress: Progress::Recovered(Recovered { end }), ..record }.keep(session).await.map(|_| self.at(Recovered { end }))
            }
        };
        self.advance(server, staging).await
    }
}

impl Successor<Recovered> {
    pub async fn with_recovered<T>(&self, server: &Instance<'_>, work: impl AsyncFnOnce(IsolatedServer<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let reading = async |observed: Observed<'_>| {
            match observed.record(self.id).map(|record| &record.progress) {
                Some(Progress::Recovered(_) | Progress::Admitted(_) | Progress::Ready(_)) => (),
                None | Some(Progress::Unfinished) => return Err(self.unstaged()),
                Some(Progress::Serving(_)) => return Err(self.serving()),
            }
            let mut postmaster = observed.session.serve(&self.directory(), &self.recovery.backup().settings, &[]).await?;
            let read = postmaster.during(async |session| work(self.recovery.isolated(session, self.stage.end)).await).await?;
            postmaster.stop().await.map(|()| read)
        };
        self.advance(server, reading).await
    }

    pub async fn prepare(&self, server: &Instance<'_>, archiving: &Archiving, logins: &ValidLogins<'_>, unarchived: UnarchivedWal) -> Result<Successor<Ready>, PostgresError> {
        let preparing = async |observed: Observed<'_>| {
            let (session, is_running) = (observed.session, observed.current.as_ref().is_some_and(|current| current.is_running));
            let record = observed.record(self.id).ok_or_else(|| self.unstaged())?;
            let (record, ready) = match &record.progress {
                Progress::Unfinished => return Err(self.unstaged()),
                Progress::Serving(Serving { end, logins }) => return Ok(Ready { end: *end, logins: logins.clone() }),
                Progress::Ready(ready) if !is_running => return Ok(ready.clone()),
                Progress::Admitted(ready) if !is_running => (record.clone(), ready.clone()),
                Progress::Recovered(Recovered { end }) | Progress::Admitted(Ready { end, .. }) | Progress::Ready(Ready { end, .. }) => {
                    self.require_former(&observed)?;
                    self.require_timeline(server, session, archiving, end.timeline).await?;
                    let current = self.current_logins(server).await?;
                    let ready = Ready { end: *end, logins: self.set_logins(server, session, logins, current.as_ref()).await? };
                    let record = Record { ends_source: record.ends_source || current.is_some(), progress: Progress::Admitted(ready.clone()), ..record.clone() };
                    (record.keep(session).await?, ready)
                }
            };
            self.require_former(&observed)?;
            match self.end_source(server, session, archiving, unarchived).await {
                Err(refused) if record.ends_source => PostgresError::cleaned(Err(refused), self.resume_source(server).await),
                ended => ended,
            }?;
            Record { progress: Progress::Ready(ready.clone()), ..record }.keep(session).await.map(|_| ready)
        };
        self.advance(server, preparing).await.map(|ready| self.at(ready))
    }

    async fn require_timeline(&self, server: &Instance<'_>, session: Session<'_>, archiving: &Archiving, timeline: u32) -> Result<(), PostgresError> {
        let Session { docker, container, .. } = session;
        docker.upload(container, &archiving.uploads(&self.directory())?).await?;
        let archived = Program { docker, container, stanza: &archiving.stanza }.reader(server.concurrency).timelines(self.recovery.backup().position.system).await?;
        let is_free = archived.last().is_none_or(|&newest| newest < timeline);
        is_free.ok_or_else(|| self.refused(format_args!("began timeline {timeline}, which another server has archived meanwhile. Undo it and recover again")))
    }

    // --- [LOGINS]

    async fn current_logins(&self, server: &Instance<'_>) -> Result<Option<BTreeMap<String, Login>>, PostgresError> {
        const LOGINS: &str = "SELECT rolname::text AS name, rolpassword AS secret, coalesce(rolvaliduntil::text, 'infinity') AS until FROM pg_catalog.pg_authid WHERE rolcanlogin";
        let reading = server.with_cluster(server.administrator.database, async |connection| Ok(sqlx::query_as::<_, Login>(LOGINS).fetch_all(connection).await?));
        match reading.await {
            Err(lost) if lost.query().map(Cause::from) == Some(Cause::Unreachable) => Ok(None),
            logins => Ok(Some(logins?.into_iter().map(|login| (login.name.clone(), login)).collect())),
        }
    }

    async fn set_logins(&self, server: &Instance<'_>, session: Session<'_>, valid: &ValidLogins<'_>, current: Option<&BTreeMap<String, Login>>) -> Result<RecoveredLogins, PostgresError> {
        const CONFIGURATION: &str = r#"for file in postgresql.conf postgresql.auto.conf pg_hba.conf pg_ident.conf; do [ ! -e "$1/$file" ] || cp --archive "$1/$file" "$PGDATA"; done"#;
        session.run("sh", &["-ec", CONFIGURATION, "sh", &self.former], None).await?;
        let mut postmaster = session.serve(&self.directory(), &self.recovery.backup().settings, &[]).await?;
        let setting = async |session: Session<'_>| {
            let RestoredLogins { ended, withheld, unmanaged } = valid.restore(session, server.owner).await?;
            let statements = unmanaged.iter().filter_map(|(role, &can_login)| match current.and_then(|logins| logins.get(role)) {
                Some(Login { secret: Some(secret), until, .. }) => Some(format!("ALTER ROLE {} LOGIN PASSWORD {} VALID UNTIL {}", identifier(role), literal(secret), literal(until))),
                Some(Login { secret: None, .. }) | None => can_login.then(|| format!("ALTER ROLE {} PASSWORD NULL", identifier(role))),
            });
            session.psql(statements.format_with("", |statement, write| write(&format_args!("{statement};\n"))).to_string().as_bytes(), &[]).await?;
            let is_unknown = |role: &str| current.is_none_or(|logins| !logins.contains_key(role));
            let passwordless = unmanaged.into_iter().filter(|(role, can_login)| *can_login && is_unknown(role)).map(|(role, _)| role).collect();
            Ok::<_, PostgresError>(RecoveredLogins { ended, passwordless, withheld: withheld.into_keys().collect() })
        };
        let logins = postmaster.during(setting).await?;
        postmaster.stop().await.map(|()| logins)
    }

    // --- [SOURCE]

    async fn end_source(&self, server: &Instance<'_>, session: Session<'_>, archiving: &Archiving, unarchived: UnarchivedWal) -> Result<(), PostgresError> {
        const ENDED: &str = r#"
[ ! -e "$1/global/pg_control" ] || {
    LC_ALL=C pg_controldata "$1" | awk -F ': +' '$1 == "Database cluster state" { print $2 }'
    find "$1/pg_wal/archive_status" -name '*.ready' -printf '%f\n' | sort
}
"#;
        let (Session { docker, container, .. }, source) = (session, server.container());
        drop(server.date_end().await);
        source.docker.stop(&source.primary_name()).await?;
        let ended = session.run("sh", &["-ec", ENDED, "sh", &self.former], None).await?;
        let ended = String::from_utf8_lossy(&ended);
        let (state, waiting) = ended.split_once('\n').unwrap_or_default();
        docker.upload(container, &archiving.uploads(&self.former)?).await?;
        let program = Program { docker, container, stanza: &archiving.stanza };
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
}

impl Successor<Ready> {
    pub async fn install<E: From<PostgresError>>(&self, server: &Instance<'_>, serve: impl AsyncFnOnce(&Instance<'_>) -> Result<(), E>) -> Result<Successor<Serving>, E> {
        let directory = self.directory();
        let admitting = async |observed: Observed<'_>| match (observed.record(self.id).map(|record| &record.progress), &observed.current) {
            (Some(Progress::Serving(_)), Some(current)) if current.directory == directory => Ok(()),
            (Some(Progress::Ready(_)), Some(Current { is_running: true, .. })) => Err(self.refused("would lose what its former server wrote since it was prepared. Prepare it again")),
            (Some(Progress::Ready(_)), _) => self.require_former(&observed),
            (Some(Progress::Serving(_)), _) => Err(self.refused("served before, and another server took its place")),
            (None | Some(Progress::Unfinished | Progress::Recovered(_) | Progress::Admitted(_)), _) => Err(self.refused("is not prepared to serve")),
        };
        self.advance(server, admitting).await?;
        serve(&Container { data_directory: &directory, ..server.container() }.server(**server)).await?;
        let confirming = async |observed: Observed<'_>| match observed.record(self.id).map(|record| &record.progress) {
            Some(Progress::Serving(serving)) => Ok(serving.clone()),
            None | Some(Progress::Unfinished | Progress::Recovered(_) | Progress::Admitted(_) | Progress::Ready(_)) => Err(self.refused(format_args!("does not run on its data in `{directory}`"))),
        };
        Ok(self.at(self.advance(server, confirming).await?))
    }
}

impl Successor<Serving> {
    pub async fn archive(&self, server: &Instance<'_>, archiving: &Archiving, lock: &impl StanzaLock) -> Result<(), PostgresError> {
        let directory = self.directory();
        self.advance(server, async |observed| observed.serves(&directory).ok_or_else(|| self.refused("no longer serves"))).await?;
        let successor = Container { data_directory: &directory, ..server.container() }.server(**server);
        successor.prepare_archive(lock).await?;
        if !successor.has_full_backup(&archiving.stanza).await? {
            successor.back_up(archiving, lock, Some(BackupKind::Full)).await?;
        }
        Ok(())
    }

    // --- [FORMER_DATA]

    pub async fn with_former<T>(&self, server: &Instance<'_>, work: impl AsyncFnOnce(IsolatedServer<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        const REVIVE: &str = r#"[ -e "$PGDATA/global/pg_control" ] || mv "$PGDATA/global/pg_control.old" "$PGDATA/global/pg_control""#;
        const RETIRE: &str = r#"mv "$PGDATA/global/pg_control" "$PGDATA/global/pg_control.old""#;
        let volume = self.volume(server).await?;
        volume.end_run(&self.former).await?;
        let admitting = async |observed: Observed<'_>| {
            self.require_replaced(&observed)?;
            observed.folders.contains(&self.former).ok_or_else(|| self.refused("no longer has its former data"))
        };
        self.advance(server, admitting).await?;
        let reading = async |session: Session<'_>| {
            session.run("sh", &["-ec", REVIVE], None).await?;
            let mut postmaster = session.serve(&self.former, &self.recovery.backup().settings, &[]).await?;
            let working = async |session: Session<'_>| {
                let captured = session.read::<Timestamp>(b"SELECT to_json(checkpoint_time) FROM pg_control_checkpoint()").await?;
                work(IsolatedServer { server: OfflineServer { session }, backup: self.recovery.backup(), captured, end: None }).await
            };
            let read = match postmaster.during(working).await {
                Ok(read) => postmaster.stop().await.map(|()| read),
                Err(failure) => Err(failure),
            };
            PostgresError::cleaned(read, session.run("sh", &["-ec", RETIRE], None).await.map(drop))
        };
        volume.with_directory(&self.former, reading).await
    }

    pub async fn forget(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let forgetting = async |observed: Observed<'_>| {
            self.require_replaced(&observed)?;
            observed.session.run("rm", &["-rf", "--", &self.former], None).await.map(drop)
        };
        self.advance(server, forgetting).await
    }

    fn require_replaced(&self, observed: &Observed<'_>) -> Result<(), PostgresError> {
        match observed.record(self.id).map(|record| &record.progress) {
            Some(Progress::Serving(_)) => (!observed.serves(&self.former)).ok_or_else(|| self.refused("gave its place back to its former data")),
            None | Some(Progress::Unfinished | Progress::Recovered(_) | Progress::Admitted(_) | Progress::Ready(_)) => Err(self.refused("has not replaced its former data")),
        }
    }
}

impl<S: Reversible> Successor<S> {
    pub async fn undo(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let undoing = async |observed: Observed<'_>| match observed.record(self.id) {
            None => (!observed.serves(&self.directory())).ok_or_else(|| self.serving()),
            Some(Record { progress: Progress::Serving(_), .. }) => Err(self.serving()),
            Some(record) => {
                let session = observed.session;
                let Record { ends_source, .. } = Record { progress: Progress::Unfinished, ..record.clone() }.keep(session).await?;
                session.run("rm", &["-rf", "--", &self.directory()], None).await?;
                let source = observed.current.as_ref().filter(|current| ends_source && current.directory == self.former);
                OptionFuture::from(source.map(|_| self.resume_source(server))).await.transpose()?;
                session.run("rm", &["-f", "--", &self.record_path()], None).await.map(drop)
            }
        };
        self.advance(server, undoing).await
    }
}

impl<S> Successor<S> {
    fn at<T>(&self, stage: T) -> Successor<T> {
        let Self { id, former, recovery, .. } = self;
        Successor { id: *id, former: former.clone(), recovery: recovery.clone(), stage }
    }

    // --- [PATHS]

    pub fn directory(&self) -> String { format!("{}/{}", parent(&self.former), self.id.simple()) }

    pub fn former_directory(&self) -> &str { &self.former }

    pub const fn recovery(&self) -> &Recovery { &self.recovery }

    fn record_path(&self) -> String { format!("{}.json", self.directory()) }

    // --- [REFUSALS]

    fn refused(&self, reason: impl Display) -> PostgresError { PostgresError::refused(format_args!("server recovered to {}", self.recovery.target()), reason) }

    fn unstaged(&self) -> PostgresError { self.refused("is not recovered yet") }

    fn serving(&self) -> PostgresError { self.refused("already serves") }

    fn require_former(&self, observed: &Observed<'_>) -> Result<(), PostgresError> {
        match &observed.current {
            Some(Current { directory, .. }) if *directory != self.former => Err(self.refused(format_args!("would replace `{}`, and `{directory}` serves", self.former))),
            Some(_) | None => Ok(()),
        }
    }

    // --- [ADVANCE]

    async fn volume(&self, server: &Instance<'_>) -> Result<DataVolume, PostgresError> {
        let container = server.container();
        DataVolume::of(&container, container.recovery_image(self.recovery.backup()).await?).await?.retained(container.name).await
    }

    async fn advance<T>(&self, server: &Instance<'_>, change: impl AsyncFnOnce(Observed<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let (container, directory) = (server.container(), self.directory());
        let primary = container.primary_name();
        container.docker.recover(|name| name == primary).await?;
        let volume = self.volume(server).await?;
        volume.end_run(&directory).await?;
        volume.with_directory(&directory, async |session| change(Observed::of(&volume, session, parent(&directory)).await?).await).await
    }

    async fn resume_source(&self, server: &Instance<'_>) -> Result<(), PostgresError> {
        let container = server.container();
        match container.docker.container(&container.primary_name()).await? {
            Some(source) if !source.is_active() => {
                container.docker.launch(&source.id).await?;
                answering(async || server.with_cluster(server.administrator.database, async |_| Ok(())).await).await
            }
            Some(_) | None => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn successors(&self, image: &PinnedImage) -> Result<Vec<SuccessorStage>, PostgresError> {
        let container = self.container();
        let volume = DataVolume::of(&container, container.docker.acquire(image, None).await?.id.to_string()).await?;
        if !volume.is_retained() {
            return Ok(Vec::new());
        }
        let folder = parent(container.data_directory);
        let listing = async |session: Session<'_>| {
            let Observed { current, folders, records, .. } = Observed::of(&volume, session, folder).await?;
            let is_open = |record: &Record| !matches!(record.progress, Progress::Serving(_)) || folders.contains(&record.successor.former);
            Ok::<_, PostgresError>(records.into_iter().filter(is_open).map(|record| record.stage(current.as_ref())).collect())
        };
        volume.with_directory(folder, listing).await
    }
}
