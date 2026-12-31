use core::{num::NonZero, time::Duration};
use std::{collections::BTreeMap, error::Report};

use bollard::models::{ContainerCreateBody, HostConfig};
use futures::future::{OptionFuture, join_all};
use itertools::{Itertools, chain};
use sha2::{Digest, Sha256};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_terminal::process::ExitStatus;

use super::{LIMITS, Origin, ReplicatedServer, SETTINGS};
use crate::configuration;
use crate::docker::archiving::Program;
use crate::docker::containers::{CONFIG, upload};
use crate::docker::programs::{ISOLATION, Postmaster, Session, with_container};
use crate::errors::PostgresError;
use crate::installation::ADMINISTRATOR;
use crate::pgbackrest::{Archive, Archiving, Recovery, Stanza, Target, Writer};
use crate::replication::{AUTHORITY, DataDirectory, Lsn, Member, MemberName, Membership, Mode, Nonvoter, Position};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const REVISION: &str = "membership.revision";

const BUSY: u32 = 75;

const LOCK: &str = r#"
mkdir --parents "$(dirname "$PGDATA")"
exec 9>"$PGDATA.lock"
flock --timeout "$1" --conflict-exit-code "$2" 9
sleep infinity </dev/null >/dev/null 2>&1 &
"#;

// --- [CONTENTS]

const CONTROL: &str = r#"
[ -s "$PGDATA/PG_VERSION" ] || { [ ! -e "$PGDATA.staged" ] || echo 'Staged: yes'; exit 0; }
rm --recursive --force "$PGDATA.staged" "$PGDATA.former"
cd "$PGDATA"
[ ! -e standby.signal ] || [ ! -e timelines.passed ] || xargs --no-run-if-empty rm --force <timelines.passed
rm --force timelines.passed
pg_controldata --pgdata="$PGDATA"
[ ! -e "$PGDATA/standby.signal" ] || echo "Signal: $(cat "$PGDATA/standby.signal")"
"#;

const HISTORY: &str = r#"[ ! -e "$PGDATA/pg_wal/$1.history" ] || cat "$PGDATA/pg_wal/$1.history""#;

const END: &str = r#"pg_waldump --path="$PGDATA/pg_wal" --timeline="$1" --start="$2" --stats 2>/dev/null | head --lines=1"#;

const FLOOR: &str = r#"
configuration=$1; shift
for limit; do
    stated=$(gosu postgres postgres -C "${limit%=*}" --config-file="$configuration")
    [ "$stated" -ge "${limit#*=}" ] || echo "$limit"
done
"#;

const MARK: &str = r#"
signal=$PGDATA/standby.signal
case $1 in
writing) rm --force "$signal" ;;
*)
    echo "$1" >"$signal.next"
    chown postgres:postgres "$signal.next"
    sync "$signal.next"
    mv "$signal.next" "$signal"
    ;;
esac
sync "$PGDATA"
"#;

// --- [COPIES]

const SPACE: &str = r#"
df --output=avail --block-size=1 "$PGDATA" | tail --lines=1
du --summarize --block-size=1 "$PGDATA" | cut --fields=1
"#;

const REMOVE: &str = r#"
rm --recursive --force "$PGDATA.staged" "$PGDATA.former"
mkdir "$PGDATA.staged"
mv --no-target-directory "$PGDATA" "$PGDATA.former"
rm --recursive --force "$PGDATA.former"
"#;

const COPY: &str = r#"
rm --recursive --force "$PGDATA.staged"
install --directory --owner=postgres --group=postgres --mode=0700 "$PGDATA.staged"
gosu postgres pg_basebackup --dbname="$1" --pgdata="$PGDATA.staged" --checkpoint=fast
"#;

const RESTORE: &str = r#"
stanza=$1; shift
[ -e "$PGDATA.staged/PG_VERSION" ] || [ -e "$PGDATA.staged/backup.manifest" ] || rm --recursive --force "$PGDATA.staged"
install --directory --owner=postgres --group=postgres --mode=0700 "$PGDATA.staged"
rm --force "$PGDATA.staged/postmaster.pid"
gosu postgres pgbackrest --stanza="$stanza" --pg1-path="$PGDATA.staged" "$@" restore
"#;

const REWIND: &str = r#"
target=$1; shift
gosu postgres pg_rewind --target-pgdata="$target" "$@"
"#;

const SET_ASIDE: &str = r#"
rm --recursive --force "$PGDATA.staged"
mv --no-target-directory "$PGDATA" "$PGDATA.staged"
"#;

const FOLLOW: &str = r#"
cd "$PGDATA.staged"
rm --force recovery.signal last_position.json timelines.passed
gawk '!/^(primary_|recovery_target|restore_command)[a-z_]* *=/' postgresql.auto.conf >postgresql.auto.conf.next
cat postgresql.auto.conf.next >postgresql.auto.conf
rm postgresql.auto.conf.next
echo following >standby.signal
chown postgres:postgres standby.signal
sync --file-system .
"#;

const INSTALL: &str = r#"
rm --recursive --force "$PGDATA.former"
[ ! -e "$PGDATA" ] || mv --no-target-directory "$PGDATA" "$PGDATA.former"
mv --no-target-directory "$PGDATA.staged" "$PGDATA"
sync "$(dirname "$PGDATA")"
rm --recursive --force "$PGDATA.former"
"#;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Files {
    pub(super) uploads: [Upload; 2],
    pub(super) revision: String,
}

impl Files {
    pub(super) fn new(membership: &Membership, settings: &BTreeMap<String, String>) -> Self {
        let (settings, authority) = (configuration::lines(settings.iter().map(|(name, value)| (name.as_str(), value.as_str()))), membership.tls.authority().unwrap_or_default());
        let revision = hex::encode(Sha256::digest([settings.as_str(), authority].concat()));
        let settings = [settings, configuration::lines([(REVISION, revision.as_str())])].concat();
        Self { uploads: [upload(SETTINGS, settings), upload(AUTHORITY, authority)].map(|file| Upload { on_change: UploadChange::Keep, ..file }), revision }
    }
}

pub(super) enum Contents {
    Empty,
    Unfinished,
    Complete(DataDirectory),
}

#[derive(Clone, Copy)]
pub(super) struct Directory<'run> {
    server: &'run ReplicatedServer,
    docker: &'run ProjectClient,
    session: Session<'run>,
}

impl Directory<'_> {
    // --- [CONTENTS]

    pub(super) async fn read(self) -> Result<Contents, PostgresError> {
        let printed = self.run(CONTROL, &[]).await?;
        let facts = printed.lines().filter_map(|line| line.split_once(':')).map(|(name, value)| (name, value.trim())).collect::<BTreeMap<_, _>>();
        match (facts.is_empty(), facts.contains_key("Staged")) {
            (true, _) => return Ok(Contents::Empty),
            (false, true) => return Ok(Contents::Unfinished),
            (false, false) => (),
        }
        let point = |timeline: &str, lsn: &str| Some((facts.get(timeline)?.parse::<u32>().ok()?, facts.get(lsn)?.parse::<Lsn>().ok()?));
        let points = [point("Latest checkpoint's TimeLineID", "Latest checkpoint's REDO location"), point("Min recovery ending loc's timeline", "Minimum recovery ending location")];
        let known = facts.get("Database system identifier").and_then(|system| Some((system.parse::<u64>().ok()?, points.into_iter().flatten().max()?)));
        let (system, (timeline, start)) = known.ok_or_else(|| PostgresError::refused("data directory", "has an unreadable control file"))?;
        let mode = Mode::of_signal(facts.get("Signal").copied());

        let history = self.run(HISTORY, &[&format!("{timeline:08X}")]).await?;
        let ancestors = history.lines().filter_map(|line| {
            let (timeline, lsn) = line.split_whitespace().next_tuple()?;
            Some((timeline.parse::<u32>().ok()?, lsn.parse::<Lsn>().ok()?))
        });
        let ancestors = ancestors.collect();
        let written = OptionFuture::from((mode != Mode::Following).then(async || self.run(END, &[&timeline.to_string(), &start.to_string()]).await)).await.transpose()?;
        let end = written.and_then(|printed| printed.trim().trim_end_matches(':').rsplit_once(' ')?.1.parse::<Lsn>().ok());
        Ok(Contents::Complete(DataDirectory { position: Position { system, timeline, lsn: end.unwrap_or(start) }, ancestors, mode, is_running: false }))
    }

    pub(super) async fn mark(self, mode: Mode) -> Result<(), PostgresError> { self.run(MARK, &[&mode.to_string()]).await.map(drop) }

    pub(super) async fn limits(self, mode: Mode) -> Result<Upload, PostgresError> {
        let Self { server, docker, session } = self;
        let floor = match mode {
            Mode::Writing => String::new(),
            Mode::Waiting | Mode::Following | Mode::Diverged => {
                let configuration = docker.read_file(&server.container(docker).primary_name(), CONFIG, Limits { .. }).await?;
                let configuration = configuration.ok_or_else(|| DockerError::missing(format!("{CONFIG} of member {}", server.membership.name)))?;
                docker.upload(session.container, &[upload(CONFIG, configuration)]).await?;
                let recorded = session.recorded_limits().await?;
                self.run(FLOOR, &chain!([CONFIG], recorded.iter().map(String::as_str)).collect_vec()).await?
            }
        };
        Ok(upload(LIMITS, floor))
    }

    pub(super) async fn with_isolated<T>(self, run: impl AsyncFnOnce(Session<'_>) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let Self { server, docker, session } = self;
        let Files { uploads, .. } = Files::new(&server.membership, &server.membership.settings(Mode::Diverged));
        docker.upload(session.container, &chain!(uploads, [self.limits(Mode::Diverged).await?]).collect_vec()).await?;
        let options = chain!([("config_file", CONFIG)], ISOLATION).flat_map(|(name, value)| ["-c".to_owned(), format!("{name}={value}")]);
        let mut postmaster = Postmaster::start(session, &chain!(["postgres".to_owned()], options).collect_vec(), Duration::MAX).await?;
        let outcome = postmaster.during(run).await;
        PostgresError::cleaned(outcome, postmaster.stop().await)
    }

    // --- [COPIES]

    pub(super) async fn replace(self, _: Nonvoter<'_>, source: &(MemberName, Member)) -> Result<Origin, PostgresError> {
        let space = self.run(&format!("[ ! -e \"$PGDATA\" ] || {{ {SPACE} }}"), &[]).await?;
        let lacks_room = space.split_whitespace().filter_map(|bytes| bytes.parse::<u64>().ok()).next_tuple().is_some_and(|(available, used)| available <= used);
        if lacks_room {
            self.stop().await?;
            self.run(REMOVE, &[]).await?;
        }
        let origin = self.copy(source).await?;
        self.stop().await?;
        self.run(INSTALL, &[]).await.map(|_| origin)
    }

    pub(super) async fn finish(self, source: &(MemberName, Member)) -> Result<Origin, PostgresError> {
        let origin = self.copy(source).await?;
        self.run(INSTALL, &[]).await.map(|_| origin)
    }

    pub(super) async fn rewind(self, _: &Nonvoter<'_>, (name, source): &(MemberName, Member), own: Position) -> Result<Result<(), PostgresError>, PostgresError> {
        if own.timeline == source.position.timeline {
            return Ok(Err(PostgresError::refused("data directory", format_args!("was written on timeline {} beside `{name}`, and `pg_rewind` takes both for one", own.timeline))));
        }
        let membership = &self.server.membership;
        self.prepare(name).await?;
        let (origin, configuration) = (format!("--source-server={}", membership.conninfo_of(name)?), format!("--config-file={SETTINGS}"));
        let archive = membership.stanza.iter().flat_map(|_| [configuration.as_str(), "--restore-target-wal"]);
        let options = chain!([origin.as_str()], archive).collect_vec();
        let directory = self.server.data_directory.as_str();
        let attempt = async || self.run(REWIND, &chain!([directory, "--dry-run"], options.iter().copied()).collect_vec()).await;
        if attempt().await.is_err() {
            membership.reserve_wal(name).await?;
            if let Err(reason) = attempt().await {
                return Ok(Err(reason));
            }
        }
        let staged = format!("{directory}.staged");
        self.run(&[SET_ASIDE, REWIND, FOLLOW, INSTALL].concat(), &chain!([staged.as_str()], options).collect_vec()).await.map(|_| Ok(()))
    }

    async fn copy(self, (name, source): &(MemberName, Member)) -> Result<Origin, PostgresError> {
        self.prepare(name).await?;
        let archived = OptionFuture::from(self.server.membership.stanza.as_ref().map(async |stanza| Some((stanza, self.leading_backup(stanza, source).await?))));
        match archived.await.flatten() {
            Some((stanza, recovery)) => {
                let options = chain!([stanza.to_string()], recovery.restore_options(&[])).collect_vec();
                self.run(&[RESTORE, FOLLOW].concat(), &options.iter().map(String::as_str).collect_vec()).await.map(|_| Origin::Archive)
            }
            None => self.run(&[COPY, FOLLOW].concat(), &[&self.server.membership.conninfo_of(name)?]).await.map(|_| Origin::Member),
        }
    }

    async fn leading_backup(self, stanza: &Stanza, source: &Member) -> Option<Recovery> {
        let Session { docker, container, .. } = self.session;
        let Position { system, timeline, .. } = source.position;
        let writer = Writer { system, timeline, archived: None, archived_through: Some(source.time) };
        let read = Program { docker, container, stanza }.reader(NonZero::<usize>::MIN).archive(&Archive::default(), Some(writer)).await;
        let archive = read.inspect_err(|failure| tracing::warn!(error = %Report::new(failure), %stanza, "copies a member from another one, as its archive cannot be read")).ok()?;
        Target::Newest.resolve(&archive).ok().filter(|recovery| (recovery.backup().position.system, recovery.timeline()) == (system, timeline))
    }

    async fn prepare(self, source: &MemberName) -> Result<(), PostgresError> {
        let Self { server: server @ ReplicatedServer { membership, .. }, docker, session } = self;
        membership.reserve_wal(source).await?;
        let Files { uploads, .. } = Files::new(membership, &membership.settings(Mode::Following));
        let (primary, paths) = (server.container(docker).primary_name(), membership.stanza.iter().flat_map(|_| Archiving::FILES));
        let reading = paths.map(async |path| Ok::<_, DockerError>(docker.read_file(&primary, path, Limits { .. }).await?.map(|contents| upload(path, contents))));
        let archive = join_all(reading).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(docker.upload(session.container, &chain!(uploads, archive.into_iter().flatten()).collect_vec()).await?)
    }

    // --- [PROGRAMS]

    pub(super) async fn control_data(self) -> Result<String, PostgresError> { self.run(r#"pg_controldata --pgdata="$PGDATA""#, &[]).await }

    pub(super) async fn stop(self) -> Result<(), PostgresError> { Ok(self.docker.stop(&self.server.container(self.docker).primary_name()).await?) }

    async fn run(self, script: &str, arguments: &[&str]) -> Result<String, PostgresError> {
        let session = Session { settings: &[], ..self.session };
        Ok(String::from_utf8_lossy_owned(session.run("sh", &[&["-ec", script, "sh"], arguments].concat(), None).await?))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ReplicatedServer {
    pub(super) async fn exclusively<T>(&self, docker: &ProjectClient, patience: Duration, run: impl AsyncFnOnce(Directory<'_>) -> Result<T, PostgresError>) -> Result<Option<T>, PostgresError> {
        let name = self.container(docker).primary_name();
        let environment = [format!("PGDATA={}", self.data_directory), "LC_ALL=C".to_owned(), "TZ=UTC".to_owned()];
        let host = HostConfig { volumes_from: Some(vec![name.clone()]), network_mode: Some(docker.project.network().name), ..HostConfig::default() };
        let body = ContainerCreateBody { image: Some(docker.image_of(&name).await?.id.to_string()), env: Some(environment.into()), host_config: Some(host), ..ContainerCreateBody::default() };
        let locked = async |session: Session<'_>| {
            let locking = session.command("sh", &["-ec", LOCK, "sh", &patience.as_secs().to_string(), &BUSY.to_string()]);
            let lock = docker.capture(session.container, locking, None, session.limits).await?;
            match lock.status {
                ExitStatus::Exited(BUSY) => Ok(None),
                ExitStatus::Exited(_) | ExitStatus::Signalled(_) => {
                    lock.success("flock").map_err(DockerError::exited(session.container))?;
                    run(Directory { server: self, docker, session }).await.map(Some)
                }
            }
        };
        with_container(docker, body, (ADMINISTRATOR, None), locked).await
    }
}
