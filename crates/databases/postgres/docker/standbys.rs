use core::{fmt, mem, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ExecConfig;
use futures::future::OptionFuture;
use itertools::{AllEqualValueError, Itertools, chain};
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};
use zirbana_docker::containers::{self, files::FileUpdate};
use zirbana_docker::{DockerError, ProjectClient};
use zirbana_terminal::process::{CommandError, ExitStatus};

use self::files::{Directory, Files};
use self::peers::WriterLocks;
use super::archiving::Program;
use super::containers::{READY, STOPPING, readiness};
use super::{Container, Instance, programs::Session, recovery::IsolatedServer, rounded};
use crate::errors::PostgresError;
use crate::installation::{ADMINISTRATOR, PORT};
use crate::pgbackrest::Segment;
use crate::replication::{
    DataDirectory, Election, Fence, KEEP_PASSED, LastPosition, Lsn, Member, MemberName, Membership, Mode, Position, Promotion, Quorum, Role, Standby, UNARCHIVED, UNDO_PASSING, Verdict,
    archiving_again,
};
use crate::roles::{Login, ValidLogins};
use crate::server::{DRAIN, Server, literal, milliseconds, poll};
use crate::statistics::{Sample, WalReceiverStatus};

// --- [MODULES] -------------------------------------------------------------------------

mod commits;
mod files;
mod peers;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SETTINGS: &str = "/etc/postgresql.member.conf";
pub(super) const LIMITS: &str = "/etc/postgresql.limits.conf";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct ReplicatedServer<'server> {
    container: Container<'server>,
    membership: &'server Membership,
    locks: WriterLocks,
}

impl ReplicatedServer<'_> {
    // --- [TURNS]

    pub async fn attend(self, every: Duration, mut report: impl AsyncFnMut(Result<Turn, PostgresError>)) -> ! {
        const SOON: Duration = Duration::from_secs(1);
        let docker = &self.container.docker.clone().with(|docker| docker.with_request_timeout(STOPPING + self.membership.silence));
        let (mut server, mut turns) = (Container { docker, ..self.container }.member(self.membership), interval(every));
        turns.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            turns.tick().await;
            let turn = server.turn().await;
            let is_starting = turn.as_ref().is_ok_and(|turn| turn.is_pending() && !matches!(turn, Turn::Started { failure: Some(_) }));
            let is_replaced = !self.membership.votes && turn.as_ref().is_ok_and(Turn::lacks_data);
            report(turn).await;
            if is_replaced && let Err(failure) = server.copy(every).await {
                report(Err(failure)).await;
            }
            if is_starting {
                turns.reset_after(every.min(SOON));
            }
        }
    }

    pub async fn turn(&mut self) -> Result<Turn, PostgresError> {
        let running = match self.observe().await? {
            Condition::Running(running) => running,
            Condition::Recovering(mode) => return Ok(Turn::Recovering { mode }),
            Condition::Stopped(failure) => return self.start(failure).await,
        };
        let (data, former) = (running.data(), mem::take(&mut self.locks));
        let (verdict, answers, locks) = self.judge(&data, Mode::Writing, former).await;
        self.locks = locks;
        let (docker, name) = (self.container.docker, self.container.primary_name());
        let session = Session { commands: &docker.commands(&name), .. };
        if verdict.mode() != data.mode || running.lacks_limits(session).await? {
            return self.start(None).await;
        }
        let loading = self.write_settings(&running, data.mode).await?;
        let received = match &verdict {
            Verdict::Behind { ahead } => self.receive(session, &running, ahead, &answers).await?,
            Verdict::Writing | Verdict::Diverged { .. } | Verdict::Undecided { .. } => None,
        };
        let (turn, receiving) = received.unwrap_or_else(|| (Turn::Kept(verdict), String::new()));
        session.psql([running.upkeep().as_str(), loading, &receiving].concat().as_bytes(), &[]).await.map(|_| turn)
    }

    async fn observe(&self) -> Result<Condition, PostgresError> {
        let (docker, name) = (self.container.docker, self.container.primary_name());
        let container = docker.container(&name).await?.ok_or_else(|| DockerError::missing(format!("container {name}")))?;
        if !container.is_active() {
            return Ok(Condition::Stopped(failure(docker, &container).await?));
        }
        if docker.commands(&name).run(readiness(PORT, ADMINISTRATOR)).await?.status != ExitStatus::Exited(0) {
            return Ok(Condition::Recovering(Mode::of_signal(self.read_data(&name, "standby.signal").await?.as_deref())));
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

    async fn read_data(&self, container: &str, file: &str) -> Result<Option<String>, PostgresError> {
        let Container { docker, data_directory, .. } = self.container;
        Ok(docker.read_file(container, &format!("{data_directory}/{file}")).await?.map(String::from_utf8_lossy_owned))
    }

    async fn start(&mut self, failure: Option<String>) -> Result<Turn, PostgresError> {
        let former = mem::take(&mut self.locks);
        let starting = self.exclusively(Duration::ZERO, async |directory| {
            directory.stop().await?;
            let Some(data) = directory.read().await? else { return Ok((Turn::Empty, WriterLocks::default())) };
            let (verdict, _, locks) = self.judge(&data, Mode::Waiting, former).await;
            let (name, mode) = (self.container.primary_name(), verdict.mode());
            directory.mark(mode).await?;
            directory.configure(&name, mode).await?;
            self.container.docker.launch(&name).await?;
            Ok((Turn::Started { failure }, locks))
        });
        let (turn, locks) = starting.await?.unwrap_or_else(|| (Turn::Busy, WriterLocks::default()));
        self.locks = locks;
        Ok(turn)
    }

    async fn write_settings(&self, running: &Running, mode: Mode) -> Result<&'static str, PostgresError> {
        let container = self.container;
        let free = container.free_bytes().await?.ok_or_else(|| PostgresError::refused("data directory", "does not tell the space it has left"))?;
        let keep = NonZero::new(u64::midpoint(free, running.wal_bytes)).map_or(0, rounded) >> 20;
        let own = [("max_slot_wal_keep_size".to_owned(), format!("{}MB", keep.max(1))), ("recovery_target_timeline".to_owned(), running.target_timeline.clone())];
        let Files { uploads, revision } = Files::new(self.membership, mode, own);
        if running.revision.as_ref() == Some(&revision) {
            return Ok("");
        }
        container.docker.update_files(&container.primary_name(), FileUpdate { uploads: uploads.into(), .. }).await?;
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
        const DISCONNECT: &str = "COPY (SELECT pid FROM pg_stat_wal_receiver) TO PROGRAM 'xargs --no-run-if-empty kill'";
        let Role::Standby(Standby { receiver, replayed, .. }) = &member.role else { return Ok(None) };
        let Some(Ok(Member { role: Role::Writer { slots, archived, oldest }, position, ancestors, .. })) = answers.get(writer) else { return Ok(None) };
        if *receiver == Some(WalReceiverStatus::Streaming) {
            let is_heard = *sender == self.membership.sender(writer) && member.silence() == Some(Duration::ZERO);
            return Ok(Some(if is_heard { (Turn::Streaming, attending(answers, *archived)) } else { (Turn::CatchingUp, DISCONNECT.to_owned()) }));
        }
        let timelines = ancestors.keys().copied().filter(|&ancestor| ancestor >= member.position.timeline).chain([position.timeline]);
        let is_kept = oldest <= replayed || self.is_archived(session, timelines, *replayed).await?;
        let lacks_slot = slots.get(&self.membership.name.to_string()).copied().flatten().is_none();
        OptionFuture::from((is_kept && lacks_slot).then(|| self.reserve_wal(writer))).await.transpose()?;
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
        &mut self,
        quorum: Option<&Quorum>,
        within: Duration,
        inspect: impl AsyncFnOnce(&Divergence, IsolatedServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        let is_voting = quorum.is_some_and(|quorum| quorum.policy.relies_on(&self.membership.name));
        let refused = || self.refused(format_args!("still votes, so it can be the only one with an acknowledged commit. Record the quorum without it before its data is replaced"));
        (!is_voting).ok_or_else(refused)?;
        let joined = match self.settled(within).await? {
            Turn::Streaming | Turn::CatchingUp => return Ok(Joined::Following),
            Turn::Empty | Turn::Outdated | Turn::Recovering { mode: Mode::Following } => Joined::Copied(self.copy(within).await?),
            Turn::Kept(Verdict::Diverged { ahead, fork }) => {
                let source = self.source().await?;
                source.1.is_writer().ok_or_else(|| self.refused(format_args!("has no writer to follow. Elect one first")))?;
                let rejoining = self.exclusively(within, async |directory| Ok(self.rejoin(directory, &source, (ahead, fork), inspect).await));
                rejoining.await?.ok_or_else(|| self.busy())??
            }
            turn @ (Turn::Kept(Verdict::Writing | Verdict::Behind { .. } | Verdict::Undecided { .. }) | Turn::Recovering { .. } | Turn::Started { .. } | Turn::Busy) =>
                return Err(self.refused(format_args!("cannot follow a writer yet, and {turn}")).into()),
        };
        self.settled(within).await?;
        Ok(joined)
    }

    pub async fn shutdown_checkpoint(&self, within: Duration) -> Result<LastPosition, PostgresError> {
        let reading = self.exclusively(within, async |directory| directory.control_data().await);
        LastPosition::of_shutdown(&reading.await?.ok_or_else(|| self.busy())?)
    }

    async fn copy(&self, within: Duration) -> Result<Origin, PostgresError> {
        let source = self.source().await?;
        self.exclusively(within, async |directory| directory.replace(&source).await).await?.ok_or_else(|| self.busy())
    }

    async fn rejoin<T, E: From<PostgresError>>(
        &self,
        directory: Directory<'_>,
        source: &(MemberName, Member),
        (ahead, fork): (MemberName, Option<Position>),
        inspect: impl AsyncFnOnce(&Divergence, IsolatedServer<'_>) -> Result<T, E>,
    ) -> Result<Joined<T>, E> {
        directory.stop().await?;
        let diverged = directory.read().await?.filter(|data| data.mode == Mode::Diverged);
        let data = diverged.ok_or_else(|| self.refused(format_args!("has other data by now. Repeat this")))?;
        let written = fork.iter().flat_map(|fork| data.since(*fork)).collect_vec();
        let inspecting = directory.with_isolated(async |session| {
            let divergence = Divergence { ahead, fork, end: data.position, commits: commits::within(session, &written).await? };
            Ok(inspect(&divergence, IsolatedServer { session, .. }).await)
        });
        let inspected = inspecting.await??;
        Ok(match directory.rewind(source, data.position).await? {
            Ok(()) => Joined::Rewound(inspected),
            Err(reason) => Joined::Replaced { inspected, origin: directory.replace(source).await?, reason },
        })
    }

    async fn source(&self) -> Result<(MemberName, Member), PostgresError> {
        let answers = self.ask().await;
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

    pub(super) async fn serve(mut self, system: Option<u64>, within: Duration) -> Result<Turn, PostgresError> {
        let settled = match self.settled(within).await? {
            Turn::Empty if self.membership.others.is_empty() && system.is_none() => {
                self.container.docker.launch(&self.container.primary_name()).await?;
                self.settled(within).await?
            }
            settled => settled,
        };
        match &settled {
            Turn::Kept(Verdict::Undecided { mode: Mode::Waiting, .. }) | Turn::Recovering { mode: Mode::Writing | Mode::Waiting | Mode::Diverged } | Turn::Started { .. } | Turn::Busy =>
                Err(self.refused(format_args!("does not serve within {within:?}, and {settled}"))),
            Turn::Empty | Turn::Outdated | Turn::Recovering { mode: Mode::Following } | Turn::Streaming | Turn::CatchingUp | Turn::Kept(_) => Ok(settled),
        }
    }

    pub(super) async fn admit_restart(&self) -> Result<(), PostgresError> {
        let Condition::Running(running) = self.observe().await? else { return Ok(()) };
        let answers = OptionFuture::from(running.member.is_writer().then(|| self.ask())).await.unwrap_or_default();
        let silent = answers.into_iter().filter_map(|(name, answer)| Some(format!("writes, and would wait after a restart, as `{name}` is silent: {}", answer.err()?)));
        PostgresError::unless(format_args!("member `{}`", self.membership.name), silent)
    }

    async fn settled(&mut self, within: Duration) -> Result<Turn, PostgresError> {
        let settling = poll(within, async || {
            let turn = self.turn().await?;
            Ok(if turn.is_pending() { Err(turn) } else { Ok(turn) })
        });
        settling.await?.or_else(|pending| pending.ok_or_else(|| self.refused(format_args!("has not answered within {within:?}"))))
    }

    fn busy(&self) -> PostgresError { self.refused(format_args!("is being changed by another program. Repeat this once that one has ended")) }
    fn refused(&self, reason: fmt::Arguments<'_>) -> PostgresError { PostgresError::refused(format_args!("member `{}`", self.membership.name), reason) }
}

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
        let mode = match &member.role {
            Role::Writer { .. } => Mode::Writing,
            Role::Standby(_) => signal.as_deref().map_or(Mode::Following, |signal| Mode::of_signal(Some(signal))),
        };
        DataDirectory { position: Position { lsn: member.replayed(), ..member.position }, ancestors: member.ancestors.clone(), mode }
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

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'server> Container<'server> {
    pub fn member(self, membership: &'server Membership) -> ReplicatedServer<'server> { ReplicatedServer { container: self, membership, locks: WriterLocks::default() } }
}

impl Instance<'_> {
    pub async fn promote(&self, election: &Election, fence: &impl Fence, valid: &ValidLogins<'_>, within: Duration) -> Result<(Promotion, Result<BTreeSet<String>, PostgresError>), PostgresError> {
        let restoring = async |_: &Promotion| {
            Ok::<_, PostgresError>(match self.restore_logins(valid).await {
                Err(_) => self.restore_logins(valid).await,
                restored => restored,
            })
        };
        let promoting = async |login: Login<'_>| Server::promote(&self.administered_by(login), election, fence, within, &restoring).await;
        match (promoting(valid.administrator).await, valid.former_administrator) {
            (Err(refused), Some(former)) if matches!(refused.code(), Some("28P01" | "28000")) => promoting(former).await,
            (promoted, _) => promoted,
        }
    }
}

async fn failure(docker: &ProjectClient, container: &containers::Container) -> Result<Option<String>, PostgresError> {
    let Some(exit) = container.exit().filter(|exit| exit.status != 0) else { return Ok(None) };
    let log = docker.tail_logs(&container.name, 20, READY).await?;
    let reason = log.lines().rfind(|line| ["FATAL:", "PANIC:"].iter().any(|severity| line.contains(severity)));
    Ok(Some(reason.map_or_else(|| exit.to_string(), str::to_owned)))
}

fn attending(answers: &BTreeMap<MemberName, Result<Member, PostgresError>>, archived: Option<Lsn>) -> String {
    const SAVE_POSITION: &str = "COPY (
    SELECT jsonb_build_object('position', concat_ws('-', system_identifier, received_tli, latest_end_lsn), 'observed', latest_end_time)
    FROM pg_stat_wal_receiver, pg_control_system() WHERE status = 'streaming' AND last_msg_send_time <> last_msg_receipt_time
) TO PROGRAM 'read -r heard && echo \"$heard\" >last_position.next && mv last_position.next last_position.json || :'";
    let members = answers.iter().filter_map(|(name, answer)| Some((name.to_string(), answer.as_ref().ok()?.position.lsn)));
    let slots = chain!(members, archived.map(|lsn| (UNARCHIVED.to_owned(), lsn))).map(|(name, lsn)| format!("({}, '{lsn}'::pg_lsn)", literal(&name))).join(", ");
    format!(
        "{SAVE_POSITION};
        SELECT pg_terminate_backend(pid) FROM pg_stat_activity LEFT JOIN pg_roles ON pg_roles.oid = usesysid
        WHERE backend_type = 'client backend' AND pid <> pg_backend_pid() AND usesysid IS NOT NULL AND rolcanlogin IS NOT TRUE
            AND (xact_start IS NULL OR xact_start < statement_timestamp() - interval '{drain}ms');
        SELECT CASE WHEN NOT active AND is_lost THEN pg_drop_replication_slot(slot_name) END,
            CASE WHEN slot_name IS NULL OR NOT active AND is_lost AND name IS NOT NULL THEN pg_create_physical_replication_slot(name, true) END,
            CASE WHEN NOT active AND NOT is_lost AND restart_lsn < target THEN pg_replication_slot_advance(slot_name, target) END
        FROM (VALUES {slots}) kept(name, lsn) FULL JOIN pg_replication_slots ON slot_name = name CROSS JOIN LATERAL (
            SELECT slot_type = 'physical' AND CASE WHEN name IS NULL THEN slot_name = '{UNARCHIVED}' ELSE invalidation_reason IS NOT NULL END,
                CASE WHEN slot_type = 'physical' AND name IS NOT NULL THEN least(lsn, (pg_control_checkpoint()).redo_lsn) END
        ) needed(is_lost, target)",
        drain = milliseconds(DRAIN),
    )
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use self::commits::{Commit, Table};
