use core::{fmt, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use itertools::{AllEqualValueError, Itertools, chain};
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};
use zirbana_docker::containers::{self, files::FileUpdate};
use zirbana_docker::{DockerError, Project, ProjectClient};
use zirbana_terminal::process::{CommandError, ExitStatus};

use self::files::{Directory, Files};
use super::administration::with_either_login;
use super::archiving::Program;
use super::containers::{READY, STOPPING, readiness};
use super::{Container, Instance, programs::OfflineServer, programs::Session, rounded};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::pgbackrest::Segment;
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

const DISCONNECT: &str = "COPY (SELECT pid FROM pg_stat_wal_receiver) TO PROGRAM 'xargs --no-run-if-empty kill'";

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Turn {
    #[display("has no data")]
    Empty,
    #[display("lacks changes that the writer and the archive no longer have")]
    Outdated,
    #[display("has its data changed by another program")]
    Busy,
    #[display("recovers")]
    Recovering {
        mode: Mode,
    },
    #[display("starts{}", failure.as_ref().map_or_default(|failure| format!(" again, as it ended with {failure}")))]
    Started {
        failure: Option<String>,
    },
    #[display("follows the writer")]
    Streaming,
    #[display("catches up with the writer")]
    CatchingUp,
    Kept(Verdict),
}

impl Turn {
    pub const fn is_settled(&self, expected: Mode) -> bool { matches!((self, expected), (Self::Kept(Verdict::Writing), Mode::Writing) | (Self::Streaming, Mode::Following)) }

    pub const fn lacks_data(&self) -> bool { matches!(self, Self::Empty | Self::Outdated) }

    const fn is_pending(&self) -> bool { matches!(self, Self::Busy | Self::Recovering { .. } | Self::Started { .. }) }
}

enum Condition {
    Stopped(Option<String>),
    Recovering(Mode),
    Running(Box<Running>),
}

#[derive(Deserialize)]
struct Running {
    member: Member,
    signal: Option<String>,
    target_timeline: String,
    revision: Option<String>,
    sender: Option<String>,
    wal_bytes: u64,
    is_passing: bool,
}

impl Running {
    fn data(&self) -> DataDirectory {
        let Self { member, signal, .. } = self;
        let mode = match (&member.role, signal) {
            (Role::Writer { .. }, _) => Mode::Writing,
            (Role::Standby(_), None) => Mode::Following,
            (Role::Standby(_), signal) => Mode::of_signal(signal.as_deref()),
        };
        DataDirectory { position: Position { lsn: member.replayed(), ..member.position }, ancestors: member.ancestors.clone(), mode, is_running: true }
    }

    async fn lacks_limits(&self, session: Session<'_>) -> Result<bool, PostgresError> {
        let Member { role: Role::Standby(Standby { is_paused: true, .. }), limits, .. } = &self.member else { return Ok(false) };
        let recorded = session.recorded_limits().await?;
        Ok(recorded.iter().filter_map(|recorded| recorded.split_once('=')).any(|(limit, needed)| needed.parse::<u64>().ok() > limits.get(limit).copied()))
    }

    fn upkeep(&self) -> String {
        let passing = self.is_passing.then(|| {
            format!(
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
            )
        });
        let unarchived = if let Role::Writer { slots, .. } = &self.member.role { slots.get(UNARCHIVED) } else { None };
        let archiving = unarchived.map(|since| {
            let again = archiving_again(since.unwrap_or(Lsn(0)));
            format!("{again};\nSELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots WHERE slot_name = '{UNARCHIVED}';\n")
        });
        chain!(passing, archiving).collect()
    }
}

// --- [REJOINING]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Archive,
    Member,
}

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
            self.administered_by(login).with_cluster(ADMINISTRATOR, async |connection| Ok(election.clone().promote(fence, connection, within, &restoring).await)).await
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

    pub async fn attend(&self, docker: &ProjectClient, every: Duration, nonvoter: Option<&Nonvoter>, mut report: impl AsyncFnMut(Result<Turn, PostgresError>)) -> ! {
        const SOON: Duration = Duration::from_secs(1);
        let docker = &docker.clone().with(|docker| docker.with_request_timeout(STOPPING + self.membership.silence));
        let (mut turns, mut locks) = (interval(every), WriterLocks::default());
        turns.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            turns.tick().await;
            let turn = self.turn(docker, &mut locks).await;
            let is_starting = turn.as_ref().is_ok_and(|turn| turn.is_pending() && !matches!(turn, Turn::Started { failure: Some(_) }));
            let replaced = nonvoter.filter(|_| turn.as_ref().is_ok_and(Turn::lacks_data));
            report(turn).await;
            if let Some(Err(failure)) = OptionFuture::from(replaced.map(|nonvoter| self.copy(docker, nonvoter, every))).await {
                report(Err(failure)).await;
            }
            if is_starting {
                turns.reset_after(every.min(SOON));
            }
        }
    }

    pub async fn turn(&self, docker: &ProjectClient, locks: &mut WriterLocks) -> Result<Turn, PostgresError> {
        let running = match self.observe(docker).await? {
            Condition::Running(running) => running,
            Condition::Recovering(mode) => return Ok(Turn::Recovering { mode }),
            Condition::Stopped(failure) => return self.start(docker, locks, failure).await,
        };
        let data = running.data();
        let (verdict, answers) = self.membership.judge(&docker.host().machine, &data, locks).await;
        let name = self.container(docker).primary_name();
        let session = Session { commands: &docker.commands(&name), .. };
        if verdict.mode() != data.mode || running.lacks_limits(session).await? {
            return self.start(docker, locks, None).await;
        }
        let loading = self.write_settings(docker, &running, data.mode).await?;
        let received = match &verdict {
            Verdict::Behind { ahead } => self.receive(session, &running, ahead, &answers).await?,
            Verdict::Writing | Verdict::Diverged { .. } | Verdict::Undecided { .. } => None,
        };
        let (turn, receiving) = received.unwrap_or_else(|| (Turn::Kept(verdict), String::new()));
        session.psql([running.upkeep().as_str(), loading, &receiving].concat().as_bytes(), &[]).await.map(|_| turn)
    }

    async fn observe(&self, docker: &ProjectClient) -> Result<Condition, PostgresError> {
        const RECOVERING: &str = r#""$@" || { [ -e "$PGDATA/standby.signal" ] && echo "signal $(cat "$PGDATA/standby.signal")"; } || echo none"#;
        let name = self.container(docker).primary_name();
        let container = docker.container(&name).await?.ok_or_else(|| DockerError::missing(format!("container {name}")))?;
        if !container.is_active() {
            return Ok(Condition::Stopped(failure(docker, &container).await?));
        }
        let answer = docker.commands(&name).exec(chain!(["sh", "-c", RECOVERING, "sh"].map(str::to_owned), readiness(PORT, ADMINISTRATOR))).await?;
        if !answer.is_empty() {
            return Ok(Condition::Recovering(Mode::of_signal(String::from_utf8_lossy(&answer).strip_prefix("signal"))));
        }
        let query = format!(
            "SELECT jsonb_build_object('member', ({}), 'signal', pg_read_file('standby.signal', true), 'target_timeline', current_setting('recovery_target_timeline'),
                'revision', current_setting('{}', true), 'sender', (SELECT concat_ws(':', sender_host, sender_port) FROM pg_stat_wal_receiver),
                'wal_bytes', (SELECT sum(size) FROM pg_ls_waldir()), 'is_passing', (pg_stat_file('timelines.passed', true)).size IS NOT NULL)",
            Member::QUERY,
            files::REVISION
        );
        Ok(Condition::Running(Session { commands: &docker.commands(&name), .. }.read(query.as_bytes()).await?))
    }

    async fn start(&self, docker: &ProjectClient, locks: &mut WriterLocks, failure: Option<String>) -> Result<Turn, PostgresError> {
        *locks = WriterLocks::default();
        let mut held = WriterLocks::default();
        let starting = self.exclusively(docker, Duration::ZERO, async |directory| {
            directory.stop().await?;
            let Some(data) = directory.read().await? else { return Ok(Turn::Empty) };
            let (verdict, _) = self.membership.judge(&docker.host().machine, &data, &mut held).await;
            let mode = verdict.mode();
            OptionFuture::from((mode != data.mode).then(|| directory.mark(mode))).await.transpose()?;
            let name = self.container(docker).primary_name();
            directory.configure(&name, mode).await?;
            docker.launch(&name).await?;
            Ok(Turn::Started { failure })
        });
        let turn = starting.await?.unwrap_or(Turn::Busy);
        *locks = held;
        Ok(turn)
    }

    async fn write_settings(&self, docker: &ProjectClient, running: &Running, mode: Mode) -> Result<&'static str, PostgresError> {
        let container = self.container(docker);
        let free = container.free_bytes().await?.ok_or_else(|| PostgresError::refused("data directory", "does not tell the space it has left"))?;
        let keep = NonZero::new(u64::midpoint(free, running.wal_bytes)).map_or(0, rounded) >> 20;
        let own = [("max_slot_wal_keep_size".to_owned(), format!("{}MB", keep.max(1))), ("recovery_target_timeline".to_owned(), running.target_timeline.clone())];
        let Files { uploads, revision } = Files::new(&self.membership, mode, own);
        if running.revision.as_ref() == Some(&revision) {
            return Ok("");
        }
        docker.update_files(&container.primary_name(), &FileUpdate { uploads: uploads.into(), .. }).await?;
        Ok("SELECT pg_reload_conf();\n")
    }

    // --- [RECEPTION]

    async fn receive(
        &self,
        session: Session<'_>,
        Running { member, sender, .. }: &Running,
        writer: &MemberName,
        answers: &BTreeMap<MemberName, Result<Member, PostgresError>>,
    ) -> Result<Option<(Turn, String)>, PostgresError> {
        let Role::Standby(Standby { receiver, replayed, .. }) = &member.role else { return Ok(None) };
        let Some(Ok(Member { role: Role::Writer { slots, archived, oldest }, position, ancestors, .. })) = answers.get(writer) else { return Ok(None) };
        if *receiver == Some(WalReceiverStatus::Streaming) {
            let is_heard = *sender == self.membership.sender(writer) && member.silence() == Some(Duration::ZERO);
            return Ok(Some(if is_heard { (Turn::Streaming, attending(answers, *archived)) } else { (Turn::CatchingUp, DISCONNECT.to_owned()) }));
        }
        let timelines = ancestors.keys().copied().filter(|&ancestor| ancestor >= member.position.timeline).chain([position.timeline]);
        let is_kept = oldest <= replayed || self.is_archived(session, timelines, *replayed).await?;
        let lacks_slot = slots.get(&self.membership.name.to_string()).copied().flatten().is_none();
        OptionFuture::from((is_kept && lacks_slot).then(|| self.membership.reserve_wal(&session.commands.client.host().machine, writer))).await.transpose()?;
        Ok(Some((if is_kept { Turn::CatchingUp } else { Turn::Outdated }, String::new())))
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
        let environment = ExecConfig { env: Some(vec!["TZ=UTC".to_owned()]), ..ExecConfig::default() };
        match session.commands.clone().with(environment).exec(chain!(["sh", "-c", FIND].map(str::to_owned), [stanza.to_string()], segments)).await {
            Ok(_) => Ok(true),
            Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(1), .. }, .. }) => Ok(false),
            Err(failure) => Err(Program { commands: session.commands, stanza }.refused("archive-get", failure)),
        }
    }

    // --- [REJOINING]

    pub async fn join<T, E: From<PostgresError>>(
        &self,
        docker: &ProjectClient,
        nonvoter: &Nonvoter,
        within: Duration,
        inspect: impl AsyncFnOnce(&Divergence, OfflineServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        let mut locks = WriterLocks::default();
        let joined = match self.settled(docker, within, &mut locks).await? {
            Turn::Streaming | Turn::CatchingUp => return Ok(Joined::Following),
            Turn::Empty | Turn::Outdated | Turn::Recovering { mode: Mode::Following } => Joined::Copied(self.copy(docker, nonvoter, within).await?),
            Turn::Kept(Verdict::Diverged { ahead, fork }) => {
                let source = self.source_for(docker, nonvoter).await?;
                source.1.is_writer().ok_or_else(|| self.refused(format_args!("has no writer to follow. Elect one first")))?;
                let rejoining = async |directory: Directory<'_>| Ok(self.rejoin(directory, &source, (ahead, fork), inspect).await);
                self.exclusively(docker, within, rejoining).await?.ok_or_else(|| self.busy())??
            }
            turn @ (Turn::Kept(Verdict::Writing | Verdict::Behind { .. } | Verdict::Undecided { .. }) | Turn::Recovering { .. } | Turn::Started { .. } | Turn::Busy) =>
                return Err(self.refused(format_args!("cannot follow a writer yet, and {turn}")).into()),
        };
        self.settled(docker, within, &mut locks).await?;
        Ok(joined)
    }

    pub async fn shutdown_checkpoint(&self, docker: &ProjectClient, within: Duration) -> Result<LastPosition, PostgresError> {
        let reading = self.exclusively(docker, within, async |directory| directory.control_data().await);
        LastPosition::of_shutdown(&reading.await?.ok_or_else(|| self.busy())?)
    }

    async fn copy(&self, docker: &ProjectClient, nonvoter: &Nonvoter, within: Duration) -> Result<Origin, PostgresError> {
        let source = self.source_for(docker, nonvoter).await?;
        self.exclusively(docker, within, async |directory| directory.replace(&source).await).await?.ok_or_else(|| self.busy())
    }

    async fn rejoin<T, E: From<PostgresError>>(
        &self,
        directory: Directory<'_>,
        source: &(MemberName, Member),
        (ahead, fork): (MemberName, Option<Position>),
        inspect: impl AsyncFnOnce(&Divergence, OfflineServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        directory.stop().await?;
        let diverged = directory.read().await?.filter(|data| data.mode == Mode::Diverged);
        let data = diverged.ok_or_else(|| self.refused(format_args!("has other data by now. Repeat this")))?;
        let written = fork.iter().flat_map(|fork| data.since(*fork)).collect_vec();
        let inspecting = directory.with_isolated(async |session| {
            let divergence = Divergence { ahead, fork, end: data.position, commits: commits::within(session, &written).await? };
            Ok(inspect(&divergence, OfflineServer { session }).await)
        });
        let inspected = inspecting.await??;
        Ok(match directory.rewind(source, data.position).await? {
            Ok(()) => Joined::Rewound(inspected),
            Err(reason) => Joined::Replaced { inspected, origin: directory.replace(source).await?, reason },
        })
    }

    async fn source_for(&self, docker: &ProjectClient, nonvoter: &Nonvoter) -> Result<(MemberName, Member), PostgresError> {
        (*nonvoter.member() == self.membership.name).ok_or_else(|| self.refused(format_args!("keeps its vote, as `{}` is the one that lost it", nonvoter.member())))?;
        self.source(docker).await
    }

    async fn source(&self, docker: &ProjectClient) -> Result<(MemberName, Member), PostgresError> {
        let answers = self.membership.ask(&docker.host().machine).await;
        let silent = answers.iter().filter_map(|(name, answer)| Some(format!(". `{name}` is silent: {}", answer.as_ref().err()?))).join("");
        let members = answers.into_iter().filter_map(|(name, answer)| Some((name, answer.ok()?))).collect_vec();
        let systems = members.iter().map(|(_, member)| member.position.system).all_equal_value();
        if let Err(AllEqualValueError(Some([expected, found]))) = systems {
            return Err(PostgresError::ClusterMismatch { expected, found });
        }
        let latest = members.into_iter().max_by_key(|(_, member)| member.precedence());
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
        match &settled {
            Turn::Kept(Verdict::Undecided { mode: Mode::Waiting, .. }) | Turn::Recovering { mode: Mode::Writing | Mode::Waiting | Mode::Diverged } | Turn::Started { .. } | Turn::Busy =>
                Err(self.refused(format_args!("does not serve within {within:?}, and {settled}"))),
            Turn::Empty | Turn::Outdated | Turn::Recovering { mode: Mode::Following } | Turn::Streaming | Turn::CatchingUp | Turn::Kept(_) => Ok(settled),
        }
    }

    pub(super) async fn admit_restart(&self, docker: &ProjectClient) -> Result<(), PostgresError> {
        let Condition::Running(running) = self.observe(docker).await? else { return Ok(()) };
        let answers = OptionFuture::from(running.member.is_writer().then(|| self.membership.ask(&docker.host().machine))).await.unwrap_or_default();
        let silent = answers.into_iter().filter_map(|(name, answer)| Some(format!("writes, and would wait after a restart, as `{name}` is silent: {}", answer.err()?)));
        PostgresError::unless(format_args!("member `{}`", self.membership.name), silent)
    }

    async fn settled(&self, docker: &ProjectClient, within: Duration, locks: &mut WriterLocks) -> Result<Turn, PostgresError> {
        let settling = poll(within, async || {
            let turn = self.turn(docker, locks).await?;
            Ok(if turn.is_pending() { Err(turn) } else { Ok(turn) })
        });
        settling.await?.or_else(|pending| pending.ok_or_else(|| self.refused(format_args!("has not answered within {within:?}"))))
    }

    fn busy(&self) -> PostgresError { self.refused(format_args!("is being changed by another program. Repeat this once that one has ended")) }

    fn refused(&self, reason: fmt::Arguments<'_>) -> PostgresError { PostgresError::refused(format_args!("member `{}`", self.membership.name), reason) }
}

async fn failure(docker: &ProjectClient, container: &containers::Container) -> Result<Option<String>, PostgresError> {
    let Some(exit) = container.exit().filter(|exit| exit.status != 0) else { return Ok(None) };
    let log = docker.tail_logs(&container.name, 20, READY).await?;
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
