use core::fmt;
use std::error::Report;

use bytesize::ByteSize;
use futures::future::join_all;
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use zirbana::names::Name;
use zirbana::reference::{Id, Kind};
use zirbana_postgres::docker::{Commit, Divergence};
use zirbana_postgres::replication::{LastPosition, Loss, Member, Position, Quorum, Role, Standby};
use zirbana_provisioning::record::{Record, Waiting};
use zirbana_state::{Document, StateFailure};

use super::messages::Messages;
use super::{automatic, sample, standbys};
use crate::DeploymentError;
use crate::operator::Operator;
use crate::state::replication::{Failover, Replication};
use crate::state::work::Staged;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DIVERGENCE]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<Messages>,
}

impl Diverged {
    pub(super) fn new(machine: &Id<{ Kind::Machine }>, Divergence { fork, end, commits, .. }: &Divergence, messages: Vec<Messages>) -> Self {
        Self { machine: machine.clone(), at: Timestamp::now(), fork: *fork, end: *end, commits: commits.clone(), messages }
    }

    pub(super) async fn keep(self, operator: &Operator<'_>, instance: &Name) -> Result<(), DeploymentError> {
        let keeping = kept(operator, instance).await?;
        let keeping = keeping.revise(|kept| {
            let others = kept.unwrap_or_default().into_iter().filter(|known| (&known.machine, known.end) != (&self.machine, self.end));
            Ok::<_, StateFailure>((others.chain([self.clone()]).collect(), ()))
        });
        Ok(keeping.await?)
    }
}

// --- [STATUS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "DatabaseServers")]
pub struct ClusterStatus {
    pub environment: Name,
    pub instance: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication: Option<Replication>,
    pub members: Vec<MemberStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failover: Option<OpenFailover>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub divergences: Vec<Diverged>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "DatabaseServer")]
pub struct MemberStatus {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub machine: Option<Id<{ Kind::Machine }>>,
    pub writes: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub position: Option<Position>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lag_bytes: Option<u64>,
    #[serde(skip_serializing_if = "core::ops::Not::not")]
    pub paused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub silent: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenFailover {
    pub stage: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting: Option<Waiting>,
}

impl ClusterStatus {
    pub(crate) async fn read(operator: &Operator<'_>, instance: &Name) -> Result<Self, DeploymentError> {
        let (state, container) = (operator.state().await?, operator.project.container_name(instance));
        let (stored, address) = (state.services.stored(instance)?, state.services.address(instance));
        let writer = state.writer(stored.name).ok().and_then(|writer| writer.machine);
        let reading = state.services.members(instance).map(async |server| {
            let sampling = async { sample::<Member>(&operator.docker(server.machine.map(Id::name), &state).await?, &container).await };
            (server.machine.cloned(), sampling.await)
        });
        let answers = join_all(reading).await;
        let writes = |machine: &Option<Id<{ Kind::Machine }>>| machine.as_ref() == writer;
        let written = answers.iter().find(|(machine, _)| writes(machine)).and_then(|(_, answer)| answer.as_ref().ok()).map(|member| member.position);
        let heard = || LastPosition::latest(answers.iter().filter_map(|(_, answer)| LastPosition::heard_by(answer.as_ref().ok()?))).map(|last| last.position());
        let known = written.or_else(heard);
        let members = answers.iter().map(|(machine, answer)| {
            let (writes, sampled) = (writes(machine), answer.as_ref().ok());
            let position = sampled.map(|Member { position, .. }| *position);
            let lag_bytes = known.zip(position).map(|(known, position)| known.lsn.bytes_since(position.lsn));
            let paused = sampled.is_some_and(|member| matches!(member.role, Role::Standby(Standby { is_paused: true, .. })));
            MemberStatus { machine: machine.clone(), writes, position, lag_bytes, paused, silent: answer.as_ref().err().map(|silent| Report::new(silent).to_string()) }
        });
        let open = state.record(&address.operation()).and_then(Record::open);
        let failover = open.and_then(|open| Some(OpenFailover { stage: open.receipt.as_ref()?.stage(), waiting: open.waiting.clone() }));
        let divergences = kept(operator, instance).await?.read().await?.unwrap_or_default();
        Ok(Self { environment: operator.name(), instance: instance.clone(), replication: state.replication(instance).cloned(), members: members.collect(), failover, divergences })
    }
}

// --- [PROMOTION]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "DatabaseSwitchover")]
pub struct Switchover {
    #[serde(flatten)]
    pub status: ClusterStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub successor: Option<Id<{ Kind::Machine }>>,
    pub planned: bool,
    pub max_lag: u64,
    pub applied: bool,
}

impl Switchover {
    pub(crate) async fn read(operator: &Operator<'_>, instance: &Name, (to, max_lag, applied): (Option<&Id<{ Kind::Machine }>>, Option<u64>, bool)) -> Result<Self, DeploymentError> {
        let (status, address) = (ClusterStatus::read(operator, instance).await?, operator.state().await?.services.address(instance));
        let planned = status.members.iter().any(|member| member.writes && member.silent.is_none());
        let declared = operator.environment.and_then(|named| automatic(standbys(named, &address)?));
        let standing = status.members.iter().filter(|member| !member.writes && !member.paused && to.is_none_or(|to| member.machine.as_ref() == Some(to)));
        let successor = standing.filter(|member| member.position.is_some()).min_by_key(|member| member.lag_bytes).and_then(|member| member.machine.clone());
        let successor = if applied { None } else { successor };
        Ok(Self { status, successor, planned, max_lag: if planned { 0 } else { max_lag.or(declared).unwrap_or_default() }, applied })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn kept(operator: &Operator<'_>, instance: &Name) -> Result<Document<Vec<Diverged>>, DeploymentError> {
    Ok(operator.store().await?.environment(&operator.name()).child("divergences").document(instance.as_ref()))
}

// --- [TEXT]

impl fmt::Display for MemberStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { machine, writes, position, lag_bytes, paused, silent } = self;
        let machine = machine.as_ref().map_or_else(|| "this computer".to_owned(), ToString::to_string);
        write!(out, "{machine} {}", if *writes { "writes" } else { "follows" })?;
        position.iter().try_for_each(|position| write!(out, ", at {}", position.lsn))?;
        lag_bytes.iter().filter(|_| !writes).try_for_each(|&bytes| write!(out, ", {} behind", ByteSize(bytes)))?;
        silent.iter().try_for_each(|silent| write!(out, ", and does not answer: {silent}"))?;
        if *paused { write!(out, ", with its replay paused") } else { Ok(()) }
    }
}

impl fmt::Display for ClusterStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, instance, replication, members, failover, divergences } = self;
        writeln!(out, "{instance} in {environment}")?;
        members.iter().try_for_each(|member| writeln!(out, "  {member}"))?;
        let quorum = |quorum: &Quorum| format!("each commit is on {} of {} before it succeeds", quorum.policy().synchronous(), quorum.policy().voters().iter().format(", "));
        let quorum = |held: &Replication| held.quorum.as_ref().filter(|held| held.policy().synchronous() > 0).map_or_else(|| "no commit is proven to wait for a standby".to_owned(), quorum);
        replication.iter().filter(|_| members.len() > 1).try_for_each(|held| writeln!(out, "  Timeline {}, and {}", held.timeline, quorum(held)))?;
        failover.iter().try_for_each(|OpenFailover { stage, waiting }| {
            writeln!(out, "  A failover is {stage}")?;
            waiting.iter().try_for_each(|Waiting { since, reason, .. }| writeln!(out, "    waits since {since}, as {reason}"))
        })?;
        replication.iter().flat_map(|held| &held.failovers).try_for_each(|Failover { former, divergence, loss, at, .. }| {
            let uncertain = if matches!(loss, Loss::AtLeast { .. }) { ". Writes after that are uncertain" } else { "" };
            writeln!(out, "  {former} was replaced at {at}. The new writer has its log up to {}, and lost {loss}{uncertain}", divergence.lsn)
        })?;
        divergences.iter().try_for_each(|Diverged { machine, at, commits, messages, .. }| {
            writeln!(out, "  {machine} came back at {at} with {} commits that no other member has", commits.len())?;
            commits.iter().try_for_each(|Commit { position, at, tables, .. }| writeln!(out, "    {at} at {position}: {}", tables.iter().format(", ")))?;
            messages.iter().try_for_each(|messages| writeln!(out, "    {messages}"))
        })
    }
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
