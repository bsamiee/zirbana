use core::{fmt, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use itertools::{AllEqualValueError, Itertools, chain};
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};
use zirbana_docker::containers::{self, exec::Limits, files::FileUpdate};
use zirbana_docker::{DockerError, Project, ProjectClient};
use zirbana_terminal::process::{CommandError, ExitStatus};

use self::files::{Contents, Directory, Files};
use super::administration::with_either_login;
use super::containers::{STOPPING, readiness};
use super::{Container, Instance, programs::OfflineServer, programs::Session, rounded};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::pgbackrest::{ArchiveError, Segment};
use crate::replication::{
    DataDirectory, Election, Fence, KEEP_PASSED, LastPosition, Lsn, Member, MemberName, Membership, Mode, Nonvoter, Position, Promotion, Role, Standby, UNARCHIVED, UNDO_PASSING, Verdict,
    archiving_again,
};
use crate::roles::ValidLogins;
use crate::server::{DRAIN, literal, milliseconds, poll};
use crate::statistics::{Sample, WalReceiverStatus};

// --- [MODULES] -------------------------------------------------------------------------

mod commits;
mod files;
mod peers;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SETTINGS: &str = "/etc/postgresql.member.conf";

pub(super) const LIMITS: &str = "/etc/postgresql.limits.conf";

const SAVE_POSITION: &str = "COPY (
    SELECT jsonb_build_object('position', concat_ws('-', system_identifier, received_tli, latest_end_lsn), 'observed', latest_end_time)
    FROM pg_stat_wal_receiver, pg_control_system() WHERE status = 'streaming' AND last_msg_send_time <> last_msg_receipt_time
) TO PROGRAM 'read -r heard && echo \"$heard\" >last_position.next && mv last_position.next last_position.json || :'";

const DISCONNECT: &[u8] = b"COPY (SELECT pid FROM pg_stat_wal_receiver) TO PROGRAM 'xargs --no-run-if-empty kill'";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplicatedServer {
    pub project: Project,
    pub name: String,
    pub data_directory: String,
    pub membership: Membership,
}

// --- [TURNS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Turn {
    Empty,
    Busy,
    Recovering { mode: Mode },
    Copied { origin: Origin },
    Started { mode: Mode, verdict: Verdict, failure: Option<String> },
    Kept { mode: Mode, verdict: Verdict, reception: Option<Reception> },
}

impl Turn {
    pub const fn is_settled(&self, expected: Mode) -> bool {
        match expected {
            Mode::Writing => matches!(self, Self::Kept { mode: Mode::Writing, .. }),
            Mode::Following => matches!(self, Self::Kept { mode: Mode::Following, reception: Some(Reception::Streaming), .. }),
            Mode::Waiting | Mode::Diverged => false,
        }
    }

    const fn is_starting(&self) -> bool { matches!(self, Self::Busy | Self::Recovering { .. } | Self::Copied { .. } | Self::Started { failure: None, .. }) }

    pub const fn lacks_data(&self) -> bool { matches!(self, Self::Empty | Self::Kept { reception: Some(Reception::Outdated), .. }) }
}

impl fmt::Display for Turn {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => out.write_str("has no data"),
            Self::Busy => out.write_str("has its data changed by another program"),
            Self::Recovering { .. } => out.write_str("recovers"),
            Self::Copied { .. } => out.write_str("has its copy and starts"),
            Self::Started { failure: None, .. } => out.write_str("starts"),
            Self::Started { failure: Some(failure), .. } => write!(out, "starts again, as it ended with {failure}"),
            Self::Kept { reception: Some(Reception::Streaming), .. } => out.write_str("follows the writer"),
            Self::Kept { reception: Some(Reception::CatchingUp), .. } => out.write_str("catches up with the writer"),
            Self::Kept { reception: Some(Reception::Outdated), .. } => out.write_str("lacks changes that the writer and the archive no longer have"),
            Self::Kept { mode, verdict, reception: None } => write!(out, "is {mode}, as {verdict}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Reception {
    Streaming,
    CatchingUp,
    Outdated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Archive,
    Member,
}

enum Condition {
    Stopped(Option<String>),
    Recovering(Mode),
    Running(Box<Observed>),
}

#[derive(Deserialize)]
struct Observed {
    member: Member,
    signal: Option<String>,
    target_timeline: String,
    revision: Option<String>,
    sender: Option<String>,
    is_passing: bool,
}

impl Observed {
    fn data(&self) -> DataDirectory {
        let Member { position, ancestors, role, .. } = &self.member;
        let (mode, lsn) = match role {
            Role::Writer { .. } => (Mode::Writing, position.lsn),
            Role::Standby(Standby { replayed, .. }) => (self.signal.as_deref().map_or(Mode::Following, |signal| Mode::of_signal(Some(signal))), *replayed),
        };
        DataDirectory { position: Position { lsn, ..*position }, ancestors: ancestors.clone(), mode, is_running: true }
    }
}

// --- [REJOINING]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Divergence {
    pub ahead: MemberName,
    pub fork: Option<Position>,
    pub end: Position,
    pub commits: Vec<Commit>,
}

#[derive(Debug)]
pub enum Joined<T> {
    Following,
    Copied(Origin),
    Rewound(T),
    Replaced { inspected: T, origin: Origin, reason: PostgresError },
}

// --- [PROMOTION]

#[derive(Debug)]
pub struct Promoted {
    pub promotion: Promotion,
    pub logins: Result<BTreeSet<String>, PostgresError>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Instance<'_> {
    pub async fn promote(&self, election: &Election, fence: &impl Fence, valid: &ValidLogins<'_>, within: Duration) -> Result<Promoted, PostgresError> {
        let restoring = async |_: &Promotion| {
            Ok::<_, PostgresError>(match self.restore_logins(valid).await {
                Err(_) => self.restore_logins(valid).await,
                restored => restored,
            })
        };
        let promoting = with_either_login(valid.administrator, valid.former_administrator, async |login| {
            self.administered_by(login).with_session(ADMINISTRATOR, async |connection| Ok(election.clone().promote(fence, connection, within, &restoring).await)).await
        });
        promoting.await.flatten().map(|(promotion, logins)| Promoted { promotion, logins })
    }
}

impl ReplicatedServer {
    pub fn new(container: &Container<'_>, membership: Membership) -> Self {
        Self { project: container.docker.project.clone(), name: container.name.to_owned(), data_directory: container.data_directory.to_owned(), membership }
    }

    pub fn container<'server>(&'server self, docker: &'server ProjectClient) -> Container<'server> { Container { docker, name: &self.name, data_directory: &self.data_directory } }

    // --- [TURNS]

    pub async fn attend(&self, docker: &ProjectClient, every: Duration, mut report: impl AsyncFnMut(Result<Turn, PostgresError>)) -> ! {
        const SOON: Duration = Duration::from_secs(1);
        let docker = &docker.clone().with_request_timeout(STOPPING + self.membership.silence);
        let (mut turns, mut locks) = (interval(every), WriterLocks::default());
        turns.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            turns.tick().await;
            let turn = self.turn(docker, &mut locks).await;
            let is_starting = turn.as_ref().is_ok_and(Turn::is_starting);
            report(turn).await;
            if is_starting {
                turns.reset_after(every.min(SOON));
            }
        }
    }

    pub async fn turn(&self, docker: &ProjectClient, locks: &mut WriterLocks) -> Result<Turn, PostgresError> {
        let observed = match self.observe(docker).await? {
            Condition::Running(observed) => observed,
            Condition::Recovering(mode) => return Ok(Turn::Recovering { mode }),
            Condition::Stopped(failure) => return self.start(docker, locks, failure).await,
        };
        OptionFuture::from(observed.is_passing.then(|| self.settle_promotion(docker))).await.transpose()?;
        let data = observed.data();
        let (held, answers) = match data.mode {
            Mode::Writing => self.membership.hold(mem::take(locks)).await,
            Mode::Waiting | Mode::Following | Mode::Diverged => (WriterLocks::default(), self.membership.ask().await),
        };
        *locks = held;
        let verdict = data.judge(&answers);
        let (name, Member { limits, role, .. }) = (self.container(docker).primary_name(), &observed.member);
        let is_paused = matches!(role, Role::Standby(Standby { is_paused: true, .. }));
        let recorded = OptionFuture::from(is_paused.then(|| Session { docker, container: &name, .. }.recorded_limits())).await.transpose()?.unwrap_or_default();
        let is_short = recorded.iter().filter_map(|recorded| recorded.split_once('=')).any(|(limit, needed)| needed.parse::<u64>().ok() > limits.get(limit).copied());
        match data.next(&verdict) {
            mode if mode == data.mode && !is_short => {
                self.settle(docker, &observed, mode).await?;
                let writer = match &verdict {
                    Verdict::Behind { member } => answers.get_key_value(member).and_then(|(name, answer)| Some((name, answer.as_ref().ok().filter(|member| member.is_writer())?))),
                    Verdict::Latest | Verdict::Diverged { .. } | Verdict::Undecided { .. } => None,
                };
                let reception = OptionFuture::from(writer.map(|writer| self.receive(docker, &observed, writer, &answers))).await.transpose()?;
                Ok(Turn::Kept { mode, verdict, reception })
            }
            Mode::Writing | Mode::Waiting | Mode::Following | Mode::Diverged => self.start(docker, locks, None).await,
        }
    }

    async fn observe(&self, docker: &ProjectClient) -> Result<Condition, PostgresError> {
        const RECOVERING: &str = r#""$@" || { [ -e "$PGDATA/standby.signal" ] && echo "signal $(cat "$PGDATA/standby.signal")"; } || echo none"#;
        let name = self.container(docker).primary_name();
        let container = docker.container(&name).await?.ok_or_else(|| DockerError::missing(format!("container {name}")))?;
        if !container.is_active() {
            return Ok(Condition::Stopped(failure(docker, &container).await?));
        }
        let asking = ["sh", "-c", RECOVERING, "sh"].map(str::to_owned).into_iter().chain(readiness(PORT, ADMINISTRATOR)).collect();
        let answer = docker.capture(&name, ExecConfig { cmd: Some(asking), ..ExecConfig::default() }, None, Limits { .. }).await?;
        let answer = answer.success("pg_isready").map_err(DockerError::exited(&name))?;
        if !answer.is_empty() {
            return Ok(Condition::Recovering(Mode::of_signal(String::from_utf8_lossy(&answer).strip_prefix("signal"))));
        }
        let query = format!(
            "SELECT jsonb_build_object('member', ({}), 'signal', pg_read_file('standby.signal', true), 'target_timeline', current_setting('recovery_target_timeline'),
                'revision', current_setting('{}', true), 'sender', (SELECT concat_ws(':', sender_host, sender_port) FROM pg_stat_wal_receiver
                    WHERE last_msg_receipt_time > statement_timestamp() - 2 * current_setting('wal_receiver_timeout')::interval),
                'is_passing', (pg_stat_file('timelines.passed', true)).size IS NOT NULL)",
            Member::QUERY,
            files::REVISION
        );
        Ok(Condition::Running(Session { docker, container: &name, .. }.read(query.as_bytes()).await?))
    }

    async fn start(&self, docker: &ProjectClient, locks: &mut WriterLocks, failure: Option<String>) -> Result<Turn, PostgresError> {
        *locks = WriterLocks::default();
        let starting = self.exclusively(docker, Duration::ZERO, async |directory| {
            directory.stop().await?;
            let data = match directory.read().await? {
                Contents::Complete(data) => data,
                Contents::Unfinished => return Ok((Turn::Copied { origin: directory.finish(&self.source().await?).await? }, WriterLocks::default())),
                Contents::Empty => return Ok((Turn::Empty, WriterLocks::default())),
            };
            let (held, answers) = match data.mode {
                Mode::Writing | Mode::Waiting => self.membership.hold(WriterLocks::default()).await,
                Mode::Following | Mode::Diverged => (WriterLocks::default(), self.membership.ask().await),
            };
            let verdict = data.judge(&answers);
            let mode = data.next(&verdict);
            OptionFuture::from((mode != data.mode).then(|| directory.mark(mode))).await.transpose()?;
            let held = match mode {
                Mode::Writing => held,
                Mode::Waiting | Mode::Following | Mode::Diverged => WriterLocks::default(),
            };
            let name = self.container(docker).primary_name();
            let Files { uploads, .. } = Files::new(&self.membership, &self.membership.settings(mode));
            docker.upload(&name, &chain!(uploads, [directory.limits(mode).await?]).collect_vec()).await?;
            docker.launch(&name).await?;
            Ok((Turn::Started { mode, verdict, failure }, held))
        });
        let (turn, held) = starting.await?.unwrap_or_else(|| (Turn::Busy, WriterLocks::default()));
        *locks = held;
        Ok(turn)
    }

    async fn settle(&self, docker: &ProjectClient, observed: &Observed, mode: Mode) -> Result<(), PostgresError> {
        const SPACE: &str = r#"
df --output=avail --block-size=1 "$PGDATA" | tail --lines=1
du --summarize --block-size=1 "$PGDATA/pg_wal" | cut --fields=1
"#;
        let name = self.container(docker).primary_name();
        let session = Session { docker, container: &name, .. };
        if let Role::Writer { slots, .. } = &observed.member.role
            && let Some(since) = slots.get(UNARCHIVED)
        {
            let archiving = format!("{}; SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = '{UNARCHIVED}'", archiving_again(since.unwrap_or(Lsn(0))));
            session.psql(archiving.as_bytes(), &[]).await?;
        }
        let space = session.run("sh", &["-ec", SPACE], None).await?;
        let usable = String::from_utf8_lossy(&space).split_whitespace().map(str::parse::<u64>).sum::<Result<u64, _>>();
        let usable = usable.map_err(|_| PostgresError::refused("data directory", "does not tell the space it has left"))?;
        let keep = NonZero::new(usable / 2).map_or(0, rounded) >> 20;
        let own = [("max_slot_wal_keep_size".to_owned(), format!("{}MB", keep.max(1))), ("recovery_target_timeline".to_owned(), observed.target_timeline.clone())];
        let Files { uploads, revision } = Files::new(&self.membership, &self.membership.settings(mode).into_iter().chain(own).collect());
        if observed.revision.as_ref() == Some(&revision) {
            return Ok(());
        }
        docker.update_files(&name, &FileUpdate { uploads: uploads.into(), .. }).await?;
        session.psql(b"SELECT pg_reload_conf()", &[]).await.map(drop)
    }

    async fn settle_promotion(&self, docker: &ProjectClient) -> Result<(), PostgresError> {
        let settling = format!(
            "SELECT pg_try_advisory_lock(hashtextextended('promotion', 0)) AND (pg_stat_file('promote', true)).size IS NULL AND pg_sleep(1) IS NOT NULL
        AND NOT coalesce((SELECT promote_triggered FROM pg_stat_recovery), false) AS is_over, pg_is_in_recovery() AS is_standby \\gset
\\if :is_over
\\if :is_standby
{UNDO_PASSING};
\\else
{KEEP_PASSED};
\\endif
\\endif
"
        );
        Session { docker, container: &self.container(docker).primary_name(), .. }.psql(settling.as_bytes(), &[]).await.map(drop)
    }

    // --- [RECEPTION]

    async fn receive(
        &self,
        docker: &ProjectClient,
        observed: &Observed,
        (writer, answer): (&MemberName, &Member),
        answers: &BTreeMap<MemberName, Result<Member, PostgresError>>,
    ) -> Result<Reception, PostgresError> {
        let (Role::Standby(Standby { receiver, replayed, .. }), Role::Writer { slots, archived }) = (&observed.member.role, &answer.role) else { return Ok(Reception::CatchingUp) };
        let name = self.container(docker).primary_name();
        let session = Session { docker, container: &name, .. };
        match (receiver, observed.sender == self.membership.sender(writer)) {
            (Some(WalReceiverStatus::Streaming), true) => return session.psql(attending(answers, *archived).as_bytes(), &[]).await.map(|_| Reception::Streaming),
            (Some(WalReceiverStatus::Streaming), false) => return session.psql(DISCONNECT, &[]).await.map(|_| Reception::CatchingUp),
            _ => (),
        }
        let kept = slots.get(&self.membership.name.to_string()).copied().flatten();
        if kept.is_some_and(|kept| kept <= *replayed) {
            return Ok(Reception::CatchingUp);
        }
        let timelines = answer.ancestors.keys().copied().filter(|&ancestor| ancestor >= observed.member.position.timeline).chain([answer.position.timeline]);
        if !self.membership.is_wal_kept(writer, *replayed).await? && !self.is_archived(session, timelines, *replayed).await? {
            return Ok(Reception::Outdated);
        }
        OptionFuture::from(kept.is_none().then(|| self.membership.reserve_wal(writer))).await.transpose()?;
        Ok(Reception::CatchingUp)
    }

    async fn is_archived(&self, session: Session<'_>, timelines: impl Iterator<Item = u32>, since: Lsn) -> Result<bool, PostgresError> {
        const FIND: &str = r#"
stanza=$0 found=$(mktemp --directory --tmpdir wal.XXXXXX)
chown postgres "$found"
trap 'rm --recursive --force "$found"' EXIT
for segment do
    status=0
    gosu postgres pgbackrest --stanza="$stanza" --no-archive-async archive-get "$segment" "$found/$segment" || status=$?
    [ "$status" -eq 1 ] || exit "$status"
done
exit 1
"#;
        let Some(stanza) = &self.membership.stanza else { return Ok(false) };
        let segments = timelines.map(|timeline| Segment { timeline, number: Segment::number_of(since) }.to_string());
        let command = chain!(["sh", "-c", FIND].map(str::to_owned), [stanza.to_string()], segments).collect();
        let config = ExecConfig { cmd: Some(command), env: Some(vec!["TZ=UTC".to_owned()]), ..ExecConfig::default() };
        match session.docker.capture(session.container, config, None, session.limits).await?.success("archive-get") {
            Ok(_) => Ok(true),
            Err(CommandError { status: ExitStatus::Exited(1), .. }) => Ok(false),
            Err(CommandError { status: ExitStatus::Exited(code), diagnostic, .. }) => Err(ArchiveError::new(stanza, "archive-get", Some(code), diagnostic).into()),
            Err(failure @ CommandError { status: ExitStatus::Signalled(_), .. }) => Err(ArchiveError::new(stanza, "archive-get", None, failure.to_string()).into()),
        }
    }

    // --- [REJOINING]

    pub async fn join<T, E: From<PostgresError>>(
        &self,
        docker: &ProjectClient,
        nonvoter: Nonvoter<'_>,
        within: Duration,
        inspect: impl AsyncFnOnce(&Divergence, OfflineServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        (*nonvoter.member() == self.membership.name).ok_or_else(|| self.refused(format_args!("keeps its vote, as `{}` is the one that lost it", nonvoter.member())))?;
        let busy = || self.refused(format_args!("is being changed by another program. Repeat this once that one has ended"));
        let mut locks = WriterLocks::default();
        let joined = match self.settled(docker, within, &mut locks).await? {
            Turn::Kept { reception: Some(Reception::Streaming | Reception::CatchingUp), .. } => return Ok(Joined::Following),
            Turn::Empty | Turn::Recovering { mode: Mode::Following } | Turn::Kept { reception: Some(Reception::Outdated), .. } => {
                let source = self.source().await?;
                let copied = self.exclusively(docker, within, async |directory| directory.replace(nonvoter, &source).await).await?;
                Joined::Copied(copied.ok_or_else(busy)?)
            }
            Turn::Kept { verdict: Verdict::Diverged { member, fork }, .. } => {
                let source = self.source().await?;
                source.1.is_writer().ok_or_else(|| self.refused(format_args!("has no writer to follow. Elect one first")))?;
                let rejoining = async |directory: Directory<'_>| Ok(self.rejoin(directory, nonvoter, &source, (member, fork), inspect).await);
                self.exclusively(docker, within, rejoining).await?.ok_or_else(busy)??
            }
            Turn::Kept { verdict, .. } => return Err(self.refused(format_args!("has no writer to follow, as {verdict}")).into()),
            Turn::Recovering { .. } | Turn::Started { .. } | Turn::Copied { .. } | Turn::Busy => return Err(self.refused(format_args!("has not ended its recovery within {within:?}")).into()),
        };
        self.settled(docker, within, &mut locks).await?;
        Ok(joined)
    }

    pub async fn shutdown_checkpoint(&self, docker: &ProjectClient, within: Duration) -> Result<LastPosition, PostgresError> {
        let reading = self.exclusively(docker, within, async |directory| directory.control_data().await);
        LastPosition::of_shutdown(&reading.await?.ok_or_else(|| self.refused(format_args!("is being changed by another program. Repeat this once that one has ended")))?)
    }

    async fn rejoin<T, E: From<PostgresError>>(
        &self,
        directory: Directory<'_>,
        nonvoter: Nonvoter<'_>,
        source: &(MemberName, Member),
        (ahead, fork): (MemberName, Option<Position>),
        inspect: impl AsyncFnOnce(&Divergence, OfflineServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        directory.stop().await?;
        let Contents::Complete(data) = directory.read().await? else { return Err(self.refused(format_args!("has lost its data")).into()) };
        let written = fork.iter().flat_map(|fork| data.since(*fork)).collect_vec();
        let inspecting = directory.with_isolated(async |session| {
            let divergence = Divergence { ahead, fork, end: data.position, commits: commits::within(session, &written).await? };
            Ok(inspect(&divergence, OfflineServer { session }).await)
        });
        let inspected = inspecting.await??;
        Ok(match directory.rewind(&nonvoter, source, data.position).await? {
            Ok(()) => Joined::Rewound(inspected),
            Err(reason) => Joined::Replaced { inspected, origin: directory.replace(nonvoter, source).await?, reason },
        })
    }

    async fn source(&self) -> Result<(MemberName, Member), PostgresError> {
        let answers = self.membership.ask().await;
        let silent = answers.iter().filter_map(|(name, answer)| Some(format!(". `{name}` is silent: {}", answer.as_ref().err()?))).join("");
        let members = answers.into_iter().filter_map(|(name, answer)| Some((name, answer.ok()?))).collect_vec();
        let systems = members.iter().map(|(_, member)| member.position.system).all_equal_value();
        if let Err(AllEqualValueError(Some([expected, found]))) = systems {
            return Err(PostgresError::ClusterMismatch { expected, found });
        }
        let latest = members.into_iter().max_by_key(|(_, member)| (member.position.timeline, member.is_writer(), member.position.lsn));
        latest.ok_or_else(|| self.refused(format_args!("finds no other member to copy{silent}")))
    }

    // --- [SERVICE]

    pub(super) async fn serve(&self, docker: &ProjectClient, system: Option<u64>, within: Duration) -> Result<Turn, PostgresError> {
        let mut locks = WriterLocks::default();
        let settled = match self.settled(docker, within, &mut locks).await? {
            Turn::Empty if self.membership.others.is_empty() && system.is_none() => {
                docker.launch(&self.container(docker).primary_name()).await?;
                self.settled(docker, within, &mut locks).await?
            }
            settled => settled,
        };
        match settled {
            Turn::Kept { mode: Mode::Waiting, verdict: verdict @ Verdict::Undecided { .. }, .. } => Err(self.refused(format_args!("waits before it writes, as {verdict}"))),
            Turn::Empty | Turn::Kept { .. } | Turn::Recovering { mode: Mode::Following } => Ok(settled),
            Turn::Recovering { .. } | Turn::Started { .. } | Turn::Copied { .. } | Turn::Busy => Err(self.refused(format_args!("has not ended its recovery within {within:?}"))),
        }
    }

    pub(super) async fn admit_restart(&self, docker: &ProjectClient) -> Result<(), PostgresError> {
        let Condition::Running(observed) = self.observe(docker).await? else { return Ok(()) };
        let answers = OptionFuture::from(observed.member.is_writer().then(|| self.membership.ask())).await.unwrap_or_default();
        let silent = answers.into_iter().filter_map(|(name, answer)| Some(format!("writes, and would wait after a restart, as `{name}` is silent: {}", answer.err()?)));
        PostgresError::unless(format_args!("member `{}`", self.membership.name), silent)
    }

    async fn settled(&self, docker: &ProjectClient, within: Duration, locks: &mut WriterLocks) -> Result<Turn, PostgresError> {
        let settling = poll(within, async || {
            Ok(match self.turn(docker, locks).await? {
                pending @ (Turn::Busy | Turn::Copied { .. } | Turn::Recovering { .. } | Turn::Started { .. }) => Err(pending),
                settled @ (Turn::Empty | Turn::Kept { .. }) => Ok(settled),
            })
        });
        settling.await?.or_else(|pending| pending.ok_or_else(|| self.refused(format_args!("has not answered within {within:?}"))))
    }

    fn refused(&self, reason: fmt::Arguments<'_>) -> PostgresError { PostgresError::refused(format_args!("member `{}`", self.membership.name), reason) }
}

async fn failure(docker: &ProjectClient, container: &containers::Container) -> Result<Option<String>, PostgresError> {
    let Some(exit) = container.exit().filter(|exit| exit.status != 0) else { return Ok(None) };
    let log = docker.tail_logs(&container.name, 20, Limits { .. }).await?;
    let reason = log.lines().rfind(|line| ["FATAL:", "PANIC:"].iter().any(|severity| line.contains(severity)));
    Ok(Some(reason.map_or_else(|| exit.to_string(), str::to_owned)))
}

fn attending(answers: &BTreeMap<MemberName, Result<Member, PostgresError>>, archived: Option<Lsn>) -> String {
    let members = answers.iter().filter_map(|(name, answer)| Some((name.to_string(), answer.as_ref().ok()?.position.lsn)));
    let slots = chain!(members, archived.map(|lsn| (UNARCHIVED.to_owned(), lsn))).map(|(name, lsn)| format!("({}, '{lsn}'::pg_lsn)", literal(&name))).join(", ");
    format!(
        "{SAVE_POSITION};
        SELECT pg_terminate_backend(pid) FROM pg_stat_activity LEFT JOIN pg_roles ON pg_roles.oid = usesysid
        WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND usesysid IS NOT NULL AND rolcanlogin IS NOT TRUE
            AND (xact_start IS NULL OR xact_start < statement_timestamp() - interval '{drain}ms');
        WITH kept(name, lsn) AS (VALUES {slots})
        SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots LEFT JOIN kept ON name = slot_name
        WHERE slot_type = 'physical' AND NOT active AND CASE WHEN name IS NULL THEN slot_name = '{UNARCHIVED}' ELSE invalidation_reason IS NOT NULL END;
        WITH kept(name, lsn) AS (VALUES {slots})
        SELECT pg_create_physical_replication_slot(name, true) FROM kept WHERE NOT EXISTS (SELECT FROM pg_replication_slots WHERE slot_name = name);
        WITH kept(name, lsn) AS (VALUES {slots})
        SELECT pg_replication_slot_advance(slot_name, least(lsn, redo_lsn)) FROM pg_control_checkpoint(), kept JOIN pg_replication_slots ON slot_name = name
        WHERE slot_type = 'physical' AND NOT active AND restart_lsn < least(lsn, redo_lsn)",
        drain = milliseconds(DRAIN),
    )
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::commits::{Commit, Table};
pub use self::peers::WriterLocks;
