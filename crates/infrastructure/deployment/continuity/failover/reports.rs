use core::{fmt, iter};
use std::borrow::Cow;

use bytesize::ByteSize;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_postgres::docker::Commit;
use zirbana_postgres::replication::{LastPosition, Position, Quorum, Role, Standby};
use zirbana_provisioning::record::Waiting;
use zirbana_state::Document;

use super::follows;
use super::messages::Messages;
use crate::DeploymentError;
use crate::errors::failure::report;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::replication::{Failover, Replication};

// --- [TYPES] ---------------------------------------------------------------------------

#[report]
#[schemars(rename = "DatabaseServers")]
pub struct ClusterStatus {
    pub environment: Name,
    pub instance: Name,
    pub replication: Option<Replication> = None,
    pub members: Vec<MemberStatus>,
    pub failover: Option<OpenFailover> = None,
    pub divergences: Vec<Diverged> = Vec::new(),
}

impl fmt::Display for ClusterStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, replication, members, failover, divergences } = self;
        writeln!(out, "{instance} in {environment}")?;
        members.iter().try_for_each(|member| writeln!(out, "  {member}"))?;
        let quorum = |quorum: &Quorum| format!("each commit is on {} of {} before it succeeds", quorum.policy.synchronous(), quorum.policy.voters().iter().format(", "));
        let quorum = |held: &Replication| held.quorum.as_ref().filter(|held| held.policy.synchronous() > 0).map_or_else(|| "no commit is proven to wait for a standby".to_owned(), quorum);
        replication.iter().filter(|_| members.len() > 1).try_for_each(|held| writeln!(out, "  Timeline {}, and {}", held.timeline, quorum(held)))?;
        failover.iter().try_for_each(|OpenFailover { stage, waiting }| {
            writeln!(out, "  A failover is {stage}")?;
            waiting.iter().try_for_each(|Waiting { since, reason, .. }| writeln!(out, "    waits since {since}, as {reason}"))
        })?;
        replication
            .iter()
            .flat_map(|held| &held.failovers)
            .try_for_each(|Failover { former, divergence, loss, at, .. }| writeln!(out, "  {former} was replaced at {at}. The new writer has its log up to {}, and lost {loss}", divergence.lsn))?;
        divergences.iter().try_for_each(|Diverged { machine, at, commits, messages, .. }| {
            writeln!(out, "  {machine} came back at {at} with {} commits that no other member has", commits.len())?;
            commits.iter().try_for_each(|Commit { position, at, tables, .. }| writeln!(out, "    {at} at {position}: {}", tables.iter().format(", ")))?;
            messages.iter().try_for_each(|messages| writeln!(out, "    {messages}"))
        })
    }
}

#[report]
#[schemars(rename = "DatabaseServer")]
pub struct MemberStatus {
    pub machine: Id<{ Kind::Machine }>,
    pub writes: bool,
    #[schemars(with = "Option<String>")]
    pub position: Option<Position> = None,
    pub lag_bytes: Option<u64> = None,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub paused: bool,
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub streaming: bool,
    pub silent: Option<String> = None,
}

impl fmt::Display for MemberStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, writes, position, lag_bytes, paused, streaming, silent } = self;
        write!(out, "{machine} {}", if *writes { "writes" } else { "follows" })?;
        position.iter().try_for_each(|position| write!(out, ", at {}", position.lsn))?;
        lag_bytes.iter().filter(|_| !writes).try_for_each(|&bytes| write!(out, ", {} behind", ByteSize(bytes)))?;
        silent.iter().try_for_each(|silent| write!(out, ", and does not answer: {silent}"))?;
        match (paused, *writes || *streaming || silent.is_some()) {
            (true, _) => write!(out, ", with its replay paused"),
            (false, false) => write!(out, ", without a stream from the writer"),
            (false, true) => Ok(()),
        }
    }
}

#[report]
pub struct OpenFailover {
    pub stage: Cow<'static, str>,
    pub waiting: Option<Waiting> = None,
}

#[report(Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "DivergedMember")]
pub struct Diverged {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(with = "String")]
    pub at: Timestamp,
    #[schemars(with = "Option<String>")]
    pub fork: Option<Position>,
    #[schemars(with = "String")]
    pub end: Position,
    pub commits: Vec<Commit>,
    pub messages: Vec<Messages> = Vec::new(),
}

#[report]
#[schemars(rename = "DatabaseSwitchover")]
pub struct Switchover {
    #[serde(flatten)]
    pub status: ClusterStatus,
    pub successor: Option<Id<{ Kind::Machine }>> = None,
    pub planned: bool,
    pub max_lag: u64,
    pub applied: bool,
}

impl fmt::Display for Switchover {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { status, successor, planned, max_lag, applied } = self;
        write!(out, "{status}")?;
        if *applied {
            return Ok(());
        }
        match successor {
            Some(successor) if *planned => writeln!(out, "{successor} takes over from a writer that answers, and no commit is lost. Requests wait meanwhile, and open sessions end")?,
            Some(successor) => writeln!(out, "{successor} has the most of the log. The former writer is fenced first, and at most {} of its known log may be lost", ByteSize(*max_lag))?,
            None => writeln!(out, "No standby can take over now")?,
        }
        writeln!(out, "Nothing was changed. `--apply` carries it out")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub async fn database_servers(&self, instance: &Name) -> Result<ClusterStatus, DeploymentError> { self.run.bounded(async || self.read_servers(&self.state().await?, instance).await).await }

    pub async fn switch_over(&self, instance: &Name, to: Option<&Id<{ Kind::Machine }>>, max_lag: Option<u64>, is_applied: bool) -> Result<(Switchover, Option<DeploymentError>), DeploymentError> {
        let failure = if is_applied { Box::pin(self.promote(instance, to.cloned(), max_lag)).await.err() } else { None };
        let reading = async || {
            let state = self.state().await?;
            let (status, stated) = (self.read_servers(&state, instance).await?, max_lag.or_else(|| self.declared_lag(&state.services.address(instance))));
            let planned = status.members.iter().any(|member| member.writes && member.silent.is_none());
            let following = status.members.iter().filter(|member| !is_applied && !member.writes && !member.paused && to.is_none_or(|to| member.machine == *to));
            let successor = following.filter(|member| member.position.is_some() && (member.streaming || !planned)).min_by_key(|member| member.lag_bytes).map(|member| member.machine.clone());
            Ok::<_, DeploymentError>(Switchover { status, successor, planned, max_lag: stated.filter(|_| !planned).unwrap_or_default(), applied: is_applied })
        };
        Ok((self.run.bounded(reading).await?, failure))
    }

    pub(super) async fn record_divergence(&self, instance: &Name, diverged: Diverged) -> Result<(), DeploymentError> {
        let divergences = self.divergences(instance).await?;
        let recording = divergences.revise(|recorded| {
            let others = recorded.unwrap_or_default().into_iter().filter(|known| (&known.machine, known.end) != (&diverged.machine, diverged.end));
            (others.chain([diverged.clone()]).collect(), ())
        });
        Ok(recording.await?)
    }

    async fn read_servers(&self, state: &Snapshot, instance: &Name) -> Result<ClusterStatus, DeploymentError> {
        let address = state.services.stored(instance)?.instance.address(instance);
        let servers = state.services.members(instance).filter_map(|stored| Some((stored.machine?, stored))).collect::<Vec<_>>();
        let answers = self.member_answers(state, servers.iter().map(|&(_, stored)| stored)).await;
        let written = iter::zip(&servers, &answers).find(|((_, stored), _)| stored.writes(state)).and_then(|(_, answer)| answer.as_ref().ok()).map(|member| member.position);
        let heard = || LastPosition::latest(answers.iter().flatten().flat_map(|member| &member.last_positions)).map(|last| last.position);
        let known = written.or_else(heard);
        let members = iter::zip(&servers, &answers).map(|(&(machine, stored), answer)| {
            let sampled = answer.as_ref().ok();
            let position = sampled.map(|member| member.position);
            let lag_bytes = known.zip(position).map(|(known, position)| known.lsn.bytes_since(position.lsn));
            let paused = sampled.is_some_and(|member| matches!(member.role, Role::Standby(Standby { is_paused: true, .. })));
            MemberStatus {
                machine: machine.clone(),
                writes: stored.writes(state),
                position,
                lag_bytes,
                paused,
                streaming: sampled.is_some_and(follows),
                silent: answer.as_ref().err().map(ToString::to_string),
            }
        });
        let open = state.open(&address.operation());
        let failover = open.and_then(|open| Some(OpenFailover { stage: open.receipt.as_ref()?.stage().into(), waiting: open.waiting() }));
        let divergences = self.divergences(instance).await?.read().await?.unwrap_or_default();
        Ok(ClusterStatus { environment: self.name().clone(), instance: instance.clone(), replication: state.replication(instance).cloned(), members: members.collect(), failover, divergences })
    }

    async fn divergences(&self, instance: &Name) -> Result<Document<Vec<Diverged>>, DeploymentError> { Ok(self.partition().await?.child("divergences").document(instance.as_ref())) }
}
