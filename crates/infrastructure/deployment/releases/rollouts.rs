use core::time::Duration;
use core::{fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{FutureExt, OptionFuture, join, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::Serialize;
use serde_with::skip_serializing_none;
use tokio::time::{Instant, sleep};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_kubernetes::versions::{self, PodState};
use zirbana_monitoring::comparison::{Limits, Signal};
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until, Withdrawal};
use zirbana_provisioning::record::{Awaited, Record, Request, Waiting};
use zirbana_rollouts::copies::{Split, Versions, Weight};
use zirbana_rollouts::rollout::{Analysis, Gap, Rollback, Rollout, Share, Strategy, Verdict};
use zirbana_state::{Scope, StateFailure};

use super::apply::launches;
use super::retention;
use super::standing::{Selection, Standing};
use super::{Outcome, Unfinished};
use crate::accounts::Secrets;
use crate::application::copies::{self, Converged, converge, reap, serving, unsettled};
use crate::application::runtime::Platform;
use crate::changes::execution::Executor;
use crate::definition::target;
use crate::definition::values::{Unstarted, Values};
use crate::errors::failure::Suggestion;
use crate::errors::{Recovery, both, refused};
use crate::host::{Host, Run};
use crate::observation::comparison::{Compared, compare};
use crate::operator::Operator;
use crate::services::Administration;
use crate::services::external::ExternalRequest;
use crate::services::postgres::schemas::applied;
use crate::state::controllers::{Fleet, UnmetDemand, installed};
use crate::state::release::{Contents, ReleaseVersion, RolloutStage, Running};
use crate::state::replicas::{Member, Placed, Service};
use crate::state::work::workloads::{Command, Commands, Containers, Process, ProcessOutputs};
use crate::state::work::{Infrastructure, Resource, Settled};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass, SuggestedCall};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(5);

const HANDOVER: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub environment: Name,
    pub apps: BTreeMap<Name, AppStatus>,
    pub hosts: BTreeMap<ComputeTarget, BTreeMap<Address, BTreeSet<Uuid>>>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub clusters: BTreeMap<Id<{ Kind::Cluster }>, ClusterStatus>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub left: BTreeMap<ComputeTarget, BTreeSet<Address>>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ClusterStatus {
    Read { versions: Vec<VersionStatus> },
    Unread { reason: String },
}

#[skip_serializing_none]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct VersionStatus {
    pub process: Address,
    pub release: Uuid,
    pub wanted: usize,
    pub ready: u32,
    pub obstacle: Option<String>,
    pub copies: BTreeMap<String, CopyStatus>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopyStatus {
    pub node: Option<String>,
    #[serde(flatten)]
    pub state: CopyState,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum CopyState {
    #[display("ready")]
    Ready,
    #[display("{obstacle}")]
    Unready { obstacle: String },
    #[display("ending")]
    Ending,
}

impl From<&PodState> for CopyState {
    fn from(state: &PodState) -> Self {
        match state {
            PodState::Ready => Self::Ready,
            PodState::Unready(obstacle) => Self::Unready { obstacle: obstacle.to_string() },
            PodState::Ending => Self::Ending,
        }
    }
}

impl VersionStatus {
    fn new(process: &Address, member: &Member, found: Option<&versions::Rollout>) -> Self {
        let copies = found.into_iter().flat_map(|rollout| &rollout.pods).map(|pod| (pod.name.clone(), CopyStatus { node: pod.node.clone(), state: CopyState::from(&pod.state) }));
        Self {
            process: process.clone(),
            release: member.release,
            wanted: member.copies.wanted(),
            ready: found.map_or(0, |rollout| rollout.available),
            obstacle: found.map_or_else(|| Some("the cluster has nothing of it".to_owned()), |rollout| rollout.obstacle.as_ref().map(ToString::to_string)),
            copies: copies.collect(),
        }
    }
}

impl fmt::Display for VersionStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { process, release, wanted, ready, obstacle, copies } = self;
        write!(out, "    {process} of release {release} has {ready} of {wanted} copies ready")?;
        obstacle.iter().try_for_each(|obstacle| write!(out, ": {obstacle}"))?;
        writeln!(out)?;
        copies.iter().try_for_each(|(copy, CopyStatus { node, state })| match node {
            Some(node) => writeln!(out, "      {copy} on node {node}: {state}"),
            None => writeln!(out, "      {copy} without a node: {state}"),
        })
    }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppStatus {
    pub release: Option<Uuid>,
    pub rollout: Option<OpenRollout>,
    pub returned: Option<Returned>,
    pub verdict: Option<Verdict>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unmet: BTreeMap<Address, UnmetDemand>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenRollout {
    pub release: Uuid,
    pub stage: Option<Rollout>,
    pub waiting: Option<Waiting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("release {release} went back at {at}: {reason}")]
pub struct Returned {
    pub release: Uuid,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub reason: String,
}

impl Returned {
    fn read(request: &Request<Infrastructure>) -> Option<Self> {
        let ended = request.outcome.as_ref()?;
        Some(Self { release: request.release.unwrap_or(request.id), at: ended.at, reason: ended.result.as_ref().err()?.clone() })
    }
}

impl OpenRollout {
    pub(crate) fn new(request: &Request<Infrastructure>, RolloutStage { rollout, .. }: &RolloutStage) -> Self {
        Self { release: request.release.unwrap_or(request.id), stage: rollout.clone(), waiting: request.waiting.clone() }
    }

    #[must_use]
    pub fn is_paused(&self) -> bool { self.stage.as_ref().and_then(analysis).is_some_and(|analysis| analysis.pause().is_some()) }

    pub(crate) fn stranded(&self) -> Option<&str> { self.waiting.as_ref().filter(|waiting| waiting.awaited == Awaited::NextRun).map(|waiting| waiting.reason.as_str()) }
}

impl fmt::Display for OpenRollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { release, stage, waiting } = self;
        match stage {
            Some(stage) => write!(out, "release {release} {stage}"),
            None => write!(out, "release {release} begins"),
        }?;
        let is_told = |waiting: &&Waiting| stage.as_ref().is_some_and(|stage| stage.to_string() == waiting.reason);
        waiting.iter().filter(|waiting| !is_told(waiting)).try_for_each(|waiting| write!(out, ", and waits since {}: {}", waiting.since, waiting.reason))
    }
}

impl fmt::Display for Status {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "Releases of {}", self.environment)?;
        self.apps.iter().try_for_each(|(app, AppStatus { release, rollout, returned, verdict, unmet })| {
            match release {
                Some(release) => writeln!(out, "  {app} runs release {release}"),
                None => writeln!(out, "  {app} has no finished release"),
            }?;
            rollout.iter().try_for_each(|rollout| writeln!(out, "    {rollout}"))?;
            returned.iter().try_for_each(|returned| writeln!(out, "    {returned}"))?;
            verdict.iter().try_for_each(|verdict| writeln!(out, "    {verdict}"))?;
            unmet.iter().try_for_each(|(process, unmet)| writeln!(out, "    {process} is short {unmet}"))
        })?;
        let is_read = |host: &ComputeTarget| host.try_as_cluster_ref().is_some_and(|cluster| matches!(self.clusters.get(cluster), Some(ClusterStatus::Read { .. })));
        self.hosts.iter().filter(|(host, _)| !is_read(host)).try_for_each(|(host, processes)| {
            writeln!(out, "  {host}")?;
            processes.iter().try_for_each(|(process, releases)| writeln!(out, "    {process} of release {}", releases.iter().format(", ")))
        })?;
        self.clusters.iter().try_for_each(|(cluster, status)| match status {
            ClusterStatus::Read { versions } => {
                writeln!(out, "  {cluster}")?;
                versions.iter().try_for_each(|version| write!(out, "{version}"))
            }
            ClusterStatus::Unread { reason } => writeln!(out, "  {cluster} could not be read: {reason}"),
        })?;
        self.left.iter().try_for_each(|(on, processes)| writeln!(out, "  {on} still has copies of {}, which moved elsewhere", processes.iter().format(", ")))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("waits for a person: {0}")]
pub(super) struct Paused(pub OpenRollout);

impl From<Paused> for DeploymentError {
    fn from(paused: Paused) -> Self { Self::raised(Recovery { class: FailureClass::Paused, next: Some(Suggestion::Here(SuggestedCall::ReleaseStatus)), .. }, paused) }
}

// --- [TAKEOVERS]

#[derive(Debug, Clone, Copy)]
pub(crate) enum Attendance {
    Throughout,
    UntilServing,
    UntilWaiting,
}

pub(crate) struct Takeover<'run, P> {
    pub run: &'run Run,
    pub operator: &'run Operator<'run>,
    pub platform: &'run P,
    pub claim: &'run Claim,
    pub app: &'run Id<{ Kind::App }>,
}

impl<P: Platform> Takeover<'_, P> {
    // --- [STEPS]

    pub(crate) async fn proceed(&self, first: RolloutStage, step: &mut Step<'_, Infrastructure, DeploymentError>, attendance: Attendance) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let ingress = Address::from(self.app).child(Segment::Ingress);
        let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RolloutStage| {
            let (split, is_shifting, is_watched) = (stage.split(), matches!(stage.rollout, Some(Rollout::Shift(_))), matches!(stage.rollout, Some(Rollout::Analysis(_))));
            let next = self.look(stage).await?;
            let has_shifted = is_shifting && matches!(&next, Next::Stage(next) if next.split() != split || matches!(next.rollout, Some(Rollout::Analysis(_))));
            let is_serving = has_shifted || is_watched && split != Split::Stable;
            is_serving.then(|| step.settle_part(&ingress, Ok(Outputs::default())));
            let is_left = match attendance {
                Attendance::Throughout => false,
                Attendance::UntilServing => is_serving,
                Attendance::UntilWaiting => true,
            };
            is_left.then(|| step.limit_waits(Duration::ZERO));
            Ok(next)
        };
        let (is_superseded, former) = (step.request.withdrawal == Some(Withdrawal::Superseded), first.former.clone());
        match step.proceed(first, command, RolloutStage::undo).await {
            Ok(stage) => {
                let (outputs, settled) = self.complete(step, stage).await?;
                if !is_superseded && let Err(error) = self.leave().await {
                    tracing::warn!(app = %self.app, error = %Report::new(error), "the release is complete, and copies of the former version have not left yet");
                }
                settled.into_iter().chain([(ingress, Outputs::default())]).for_each(|(part, outputs)| step.settle_part(&part, Ok(outputs)));
                Ok(outputs)
            }
            Err(failure) if failure.pending().is_some() => Err(failure),
            Err(failure) => {
                let returned = self.return_to(&former).await;
                let left = OptionFuture::from((!is_superseded).then(|| self.leave())).await.unwrap_or(Ok(()));
                DeploymentError::cleaned(Err(failure), both(returned, left).map(drop))
            }
        }
    }

    pub(crate) async fn resume(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let stage = step.receipt().and_then(Contents::receipt).cloned().ok_or_else(|| refused(&step.change.address, "has not begun. Run `apply` to go on with it"))?;
        self.proceed(stage, step, Attendance::Throughout).await
    }

    async fn look(&self, stage: RolloutStage) -> Result<Next<RolloutStage, RolloutStage>, DeploymentError> {
        if stage.is_replaced {
            let state = self.claim.current().await?;
            let (processes, replaced) = (processes(&state, self.app), state.versions(self.app).1.candidate.map(|version| version.release));
            let has_served = processes.is_empty() || processes.iter().flat_map(|process| serving(&state, process)).any(|(_, release)| Some(release) == replaced);
            return Ok(if has_served { Next::Complete(stage) } else { Next::Undone { reason: "a newer release replaced it before a copy of it served".to_owned() } });
        }
        let state = self.claim.current().await?;
        let rollback = rollback(self.run, self.operator, self.claim, state.versions(self.app).1.stable).await;
        let is_changed = |recorded: &Rollback| mem::discriminant(recorded) != mem::discriminant(&rollback);
        if stage.rollout.as_ref().and_then(Rollout::rollback).is_some_and(is_changed) {
            return Ok(Next::Stage(stage.with_rollback(rollback)));
        }
        if let Some(waiting) = self.place(&stage.placed).await? {
            return Ok(Next::Wait { stage, until: Until::After(LOOK), reason: waiting.to_string() });
        }
        let stage = RolloutStage { placed: BTreeMap::new(), ..stage };
        let is_leaving = state.record(&Address::from(self.app).child(Segment::Release)).and_then(Record::open).is_some_and(|open| open.action == Action::Remove);
        let state = self.claim.current().await?;
        let processes = processes(&state, self.app);
        let Converged { fleet, waiting: awaited, failed } = match stage.rollout {
            None if !is_leaving => copies::compare(self.run, self.operator, self.platform, &processes).await?,
            None | Some(_) => self.converge(&processes).await?,
        };
        failures(failed)?;
        let waiting = Some(awaited.iter().format_with("; ", |(process, waiting), out| out(&format_args!("{process} {waiting}"))).to_string()).filter(|reason| !reason.is_empty());
        if awaited.values().any(|waiting| matches!(waiting, copies::Waiting::Claimed(_))) {
            return Ok(Next::Wait { stage, until: Until::After(LOOK), reason: waiting.unwrap_or_default() });
        }
        let is_held = awaited.values().any(copies::Waiting::holds);
        let is_passing = !is_held || awaited.values().any(copies::Waiting::passes);
        let until = if is_passing { Until::After(LOOK) } else { Until::NextRun };
        if is_leaving {
            let mut serving = fleet.iter().filter(|(_, workload)| workload.serving().total() > 0);
            return Ok(match serving.next() {
                Some((process, _)) => Next::Wait { stage, until, reason: waiting.unwrap_or_else(|| format!("a copy of {process} still serves")) },
                None => Next::Complete(stage),
            });
        }
        let (processes, fleet): (Vec<_>, Vec<_>) = fleet.into_iter().unzip();
        let state = self.claim.current().await?;
        let (_, versions) = state.versions(self.app);
        let (split, strategy, now) = (stage.split(), &stage.strategy, Timestamp::now());
        let next: Next<Rollout, ()> = match (stage.rollout.clone(), waiting.as_ref().filter(|_| is_held)) {
            (None, _) => match Rollout::begin(strategy, rollback, &fleet) {
                Some(rollout) => Next::Stage(rollout),
                None => return self.settle(stage).await,
            },
            (Some(Rollout::Shift(shift)), Some(reason)) if split != Split::Stable => Next::Wait { stage: shift.into(), until, reason: reason.clone() },
            (Some(Rollout::Shift(shift)), waiting) => match (shift.next(strategy, &fleet, LOOK, now).into(), waiting) {
                (Next::Wait { stage, .. }, Some(reason)) => Next::Wait { stage, until, reason: reason.clone() },
                (next, _) => next,
            },
            (Some(Rollout::Analysis(analysis)), waiting) => {
                let weight = fleet.iter().filter_map(|workload| workload.outlook(split).1.candidate).min();
                let updated = iter::zip(processes, &fleet).filter(|(_, workload)| workload.outlook(split).0.candidate > 0).map(|(process, _)| process).collect::<Vec<_>>();
                let verdict = verdict(self.operator, &updated, &versions, (&analysis, weight), strategy).await;
                let is_starting = awaited.values().all(|waiting| matches!(waiting, copies::Waiting::Starting { .. }));
                let goes_on = |next: &Rollout| next.split() != Split::Stable && (is_starting || next.split() != split);
                match (analysis.clone().next(verdict, rollback, strategy, &fleet, LOOK, now).into(), waiting) {
                    (Next::Complete(()), Some(reason)) => Next::Wait { stage: analysis.into(), until, reason: reason.clone() },
                    (Next::Stage(next), Some(reason)) if goes_on(&next) => Next::Wait { stage: analysis.into(), until, reason: reason.clone() },
                    (next, _) => next,
                }
            }
        };
        Ok(match next {
            Next::Stage(rollout) if stage.rollout.as_ref() == Some(&rollout) => Next::Wait { reason: waiting.unwrap_or_else(|| rollout.to_string()), stage, until },
            Next::Stage(rollout) => Next::Stage(RolloutStage { rollout: Some(rollout), ..stage }),
            Next::Wait { stage: rollout, until, reason } => Next::Wait { stage: RolloutStage { rollout: Some(rollout), ..stage }, until, reason: waiting.filter(|_| !is_held).unwrap_or(reason) },
            Next::Complete(()) => Next::Complete(stage),
            Next::Undone { reason } => Next::Undone { reason },
        })
    }

    // --- [COPIES]

    async fn place(&self, placed: &BTreeMap<Address, Placed>) -> Result<Option<copies::Waiting>, DeploymentError> {
        let placed = placed.iter().filter_map(|(process, Placed { desired, places })| Some((ProcessReference::try_from(process).ok()?, (*desired, places.iter().collect()))));
        let placed = placed.collect::<BTreeMap<_, _>>();
        Ok(OptionFuture::from((!placed.is_empty()).then(|| copies::place(self.run, self.operator, &placed))).await.transpose()?.flatten())
    }

    async fn return_to(&self, former: &BTreeMap<Address, Placed>) -> Result<(), DeploymentError> {
        let is_open = self.claim.current().await?.versions(self.app).1.candidate.is_some();
        let placing = OptionFuture::from((!is_open).then(|| self.place(former))).await.transpose()?.flatten();
        placing.map_or(Ok(()), |waiting| Err(refused(&self.app.into(), format!("keeps the places of the release that failed, as another command holds them: it {waiting}"))))
    }

    async fn converge(&self, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
        let before = self.claim.current().await?;
        let converged = converge(self.run, self.operator, self.platform, processes).await?;
        Box::pin(hand_over(self.run, self.operator, self.platform, (self.claim, &before), &self.app.into())).await;
        Ok(converged)
    }

    async fn settle(&self, stage: RolloutStage) -> Result<Next<RolloutStage, RolloutStage>, DeploymentError> {
        let processes = processes(&*self.claim.current().await?, self.app);
        let Converged { waiting, failed, .. } = self.converge(&processes).await?;
        let (unstarted, waiting): (Vec<_>, Vec<_>) = waiting.into_iter().partition_map(|(process, waiting)| match waiting {
            copies::Waiting::Former { source: Some(error), .. } => Either::Left((process, error)),
            waiting => Either::Right((process, waiting)),
        });
        failures(failed.into_iter().chain(unstarted).collect())?;
        let until = |waiting: &copies::Waiting| match waiting {
            copies::Waiting::Claimed(_) | copies::Waiting::Starting { .. } | copies::Waiting::Outdated { renewal: copies::Renewal::Starting, .. } => Some(Until::After(LOOK)),
            copies::Waiting::Silent(_) => Some(Until::NextRun),
            copies::Waiting::Unavailable { .. }
            | copies::Waiting::Short { .. }
            | copies::Waiting::Unprepared { .. }
            | copies::Waiting::Former { .. }
            | copies::Waiting::Outdated { .. }
            | copies::Waiting::Running(_) => None,
        };
        let moving = waiting.iter().filter_map(|(process, waiting)| Some((until(waiting)?, format!("{process} {waiting}"))));
        Ok(match moving.min_by_key(|(until, _)| *until == Until::NextRun) {
            Some((until, reason)) => Next::Wait { stage, until, reason },
            None => Next::Complete(stage),
        })
    }

    async fn leave(&self) -> Result<(), DeploymentError> {
        let (processes, patience) = (processes(&*self.claim.current().await?, self.app), Instant::now() + HANDOVER);
        loop {
            let converged = self.converge(&processes).await?;
            let reaped = reap(self.run, self.operator, self.platform, &processes).await?;
            both(failures(converged.failed), failures(reaped.failed))?;
            let waiting = iter::chain(reaped.waiting, converged.waiting).collect::<BTreeMap<_, _>>();
            let is_held = |waiting: &copies::Waiting| matches!(waiting, copies::Waiting::Claimed(_) | copies::Waiting::Running(_) | copies::Waiting::Silent(_));
            let held = waiting.iter().find(|(_, waiting)| is_held(waiting));
            let held = held.map(|(process, waiting)| (matches!(waiting, copies::Waiting::Claimed(_)), format!("{process} {waiting}")));
            let left = remaining(&*self.claim.current().await?, &processes, &waiting).map(|reason| (true, reason));
            match held.or(left) {
                Some((true, _)) if Instant::now() < patience => self.run.bounded(|| sleep(LOOK).map(Ok::<_, DeploymentError>)).await?,
                Some((_, reason)) => {
                    tracing::warn!(app = %self.app, reason, "copies of the former version have not left yet");
                    return Ok(());
                }
                None => return Ok(()),
            }
        }
    }

    async fn complete(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        RolloutStage { images, inputs, parts, .. }: RolloutStage,
    ) -> Result<(Outputs<Infrastructure>, Vec<(Address, Outputs<Infrastructure>)>), DeploymentError> {
        let (former, now) = (step.secrets_of::<Contents>(), Timestamp::now());
        let prepared = step.secrets().and_then(Contents::secrets).map_or_default(|commands| commands.registrations.clone());
        let settled = parts.into_iter().map(|(process, request)| {
            let registration = prepared.get(&process).cloned();
            let outputs = match (process.kind(), request.action) {
                (Kind::Process, action) if action != Action::Remove => Process::complete(ProcessOutputs::Copies(Containers::default()), Command { registration }),
                _ => Outputs::default(),
            };
            (process, request, outputs)
        });
        let settled = settled.collect::<Vec<_>>();
        let state = self.claim.state();
        let outputs = Contents::work(&step.change.work).map_or_default(|_| {
            let registrations = prepared.into_iter().map(|(process, registration)| {
                let earlier = former.and_then(|commands| commands.registrations.get(&process));
                (process, registration.activated(earlier, now))
            });
            let running = Running { images, inputs, last_runs: state.runs_of(&self.app.into()) };
            Contents::complete(running, Commands { registrations: registrations.collect() })
        });
        let declared = Contents::work(&step.change.work).into_iter().flat_map(|contents| contents.app.processes());
        let declared = declared.map(|(process, _)| Address::from(&ProcessReference { app: self.app.clone(), process: process.clone() })).collect::<BTreeSet<_>>();
        let is_dropped = |address: &Address, record: &Record<Infrastructure>| {
            let is_own = matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if app == self.app.name());
            is_own && !declared.contains(address) && matches!(record.outputs_of::<Process>(), Some(ProcessOutputs::Copies(_)))
        };
        let completing = self.claim.update(|state| {
            let mut release = state.record(&step.change.address).cloned().unwrap_or_default();
            release.complete(outputs.clone());
            state.settle(&step.change.address, release);
            settled.iter().for_each(|(process, request, outputs)| {
                let mut record = Record { latest: Some(request.clone()), ..state.record(process).cloned().unwrap_or_default() };
                record.complete(outputs.clone());
                state.settle(process, record);
            });
            state.records.retain(|address, record| !is_dropped(address, record));
            Ok::<_, StateFailure>(())
        });
        completing.await?;
        Ok((outputs, settled.into_iter().map(|(process, _, outputs)| (process, outputs)).collect()))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VERSIONS]

fn remaining(state: &Snapshot, processes: &BTreeSet<ProcessReference>, waiting: &BTreeMap<ProcessReference, copies::Waiting>) -> Option<String> {
    processes.iter().find_map(|process| {
        let replicas = state.replicas.get(&Address::from(process)).filter(|replicas| !replicas.places.is_empty())?;
        let mut left = replicas.left().filter(|member| member.on.try_as_machine_ref().is_none_or(|machine| state.retains_work(machine.name())));
        left.next().map(|Member { on, service, .. }| match (service, waiting.get(process)) {
            (Service::Leaving { until }, _) => format!("a copy of {process} on {on} finishes its open connections or jobs, with time until {until}"),
            (_, Some(waiting)) => format!("a copy of {process} still serves on {on}, as the process {waiting}"),
            (_, None) => format!("a copy of {process} still serves on {on}"),
        })
    })
}

pub(crate) fn processes(state: &Snapshot, app: &Id<{ Kind::App }>) -> BTreeSet<ProcessReference> {
    let (_, Versions { candidate, stable }) = state.versions(app);
    let declared = [candidate, stable].into_iter().flatten().flat_map(|version| version.contents.app.processes()).filter(|(_, process)| !process.run.is_task());
    let declared = declared.map(|(name, _)| ProcessReference { app: app.clone(), process: name.clone() });
    let recorded = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok()).filter(|process| process.app == *app);
    declared.chain(recorded).collect()
}

pub(crate) async fn hand_over(run: &Run, operator: &Operator<'_>, platform: &impl Platform, claimed: (&Claim, &Snapshot), owner: &Address) {
    let handed = copies::hand_over(run, operator, platform, claimed, owner).await.and_then(|Converged { failed, .. }| failures(failed));
    handed.unwrap_or_else(|error| tracing::warn!(%owner, error = %Report::new(error), "an address that it gave up has no program until the next `apply` or a controller publishes it"));
}

pub(crate) fn failures(failed: BTreeMap<ProcessReference, DeploymentError>) -> Result<(), DeploymentError> {
    DeploymentError::all(failed.into_iter().map(|(process, error)| error.at(Address::from(&process))))
}

// --- [COMPARISON]

async fn verdict(
    operator: &Operator<'_>,
    processes: &[ProcessReference],
    versions: &Versions<Option<ReleaseVersion<'_>>>,
    (analysis, weight): (&Analysis, Option<Weight>),
    strategy: &Strategy<quantities::Duration>,
) -> Verdict {
    let limits = strategy.bake.as_ref().map_or_default(|bake| *bake.limits());
    let Some(unread) = NEVec::try_from_vec(limited(&limits).map(Gap::Unread).collect()) else { return Verdict::Within(Vec::new()) };
    let share = weight.and_then(|weight| Share::try_from(f64::from(weight)).ok());
    let Some(((candidate, share), named)) = versions.candidate.zip(share).zip(operator.environment) else { return Verdict::Inconclusive(unread) };
    let releases = Compared { stable: versions.stable.map(|version| version.release), candidate: candidate.release, share, since: analysis.since(), looked: None };
    compare(operator, named, processes, &releases, &limits).await.unwrap_or_else(|error| {
        tracing::warn!(release = %candidate.release, error = %Report::new(error), "could not compare the releases");
        Verdict::Inconclusive(unread)
    })
}

const fn analysis(rollout: &Rollout) -> Option<&Analysis> { if let Rollout::Analysis(analysis) = rollout { Some(analysis) } else { None } }

fn limited(Limits { errors, latency, restarts, .. }: &Limits) -> impl Iterator<Item = Signal> {
    [(errors.is_some(), Signal::Errors), (latency.is_some(), Signal::Latency), (restarts.is_some(), Signal::Restarts)].into_iter().filter_map(|(is_limited, signal)| is_limited.then_some(signal))
}

// --- [LOOKS]

async fn advance(run: &Run, operator: &Operator<'_>, platform: &impl Platform, app: &Id<{ Kind::App }>) -> Result<(), DeploymentError> {
    let owner = Address::from(app);
    let advancing = async |claim: &Claim| {
        let address = owner.child(Segment::Release);
        let Some(change) = claim.state().record(&address).and_then(Record::open).map(|open| open.resumed(address)) else { return Ok(()) };
        let takeover = Takeover { run, operator, platform, claim, app };
        Executor { run, claim, patience: Some(Duration::ZERO), .. }.perform(change, async |step| takeover.resume(step).await).await.map(drop)
    };
    match Box::pin(operator.claimed(run, Scope::write([&owner]), format_args!("release {app}"), advancing)).await {
        Err(error) if matches!(error.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected(_), .. })) => {
            tracing::warn!(%app, error = %Report::new(error), "a release went back to its former version");
            Ok(())
        }
        advanced => advanced,
    }
}

fn is_awaited(error: &DeploymentError) -> bool {
    let is_claimed = error.leaves(None).all(|(_, leaf)| matches!(leaf, DeploymentError::Store(StateFailure::Held { .. })));
    is_claimed || matches!(error.pending(), Some(Pending::Awaiting(_)))
}

pub(crate) async fn tick(run: &Run, document: &Document, environment: &Name, host: &Host) -> Result<(), DeploymentError> {
    let operator = Operator::connecting(run, document, Some(target::environment(document, environment)?), host);
    turn(run, &operator, |_| true).await
}

async fn turn(run: &Run, operator: &Operator<'_>, includes: impl Fn(&Id<{ Kind::App }>) -> bool) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let rolling = state.rolling_apps().filter(|app| includes(app)).collect::<BTreeSet<_>>();
    let unsettled = unsettled(operator, &state)?.into_iter().filter(|process| includes(&process.app)).collect::<BTreeSet<_>>();
    let apps = rolling.iter().chain(unsettled.iter().map(|process| &process.app)).map(Address::from).collect::<BTreeSet<_>>();
    let looking = async |operator: &Operator<'_>, standing: &Standing<'_>| {
        let looked = advance_open(run, operator, standing, (&rolling, &unsettled)).await;
        both(looked, sweep_settled(run, operator, standing, &apps).await).map(drop)
    };
    let looked = OptionFuture::from((!apps.is_empty()).then(|| Box::pin(Standing::during(run, operator, &state, Selection::Apps(&apps), looking)))).await;
    let concluded = OptionFuture::from(state.releases.rolling().next().map(|_| conclude(run, operator))).await;
    both(looked.unwrap_or(Ok(())), concluded.unwrap_or(Ok(()))).map(drop)
}

async fn conclude(run: &Run, operator: &Operator<'_>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let concluding = state.rolled_out().into_iter().map(async |covered| {
        let committing = async |claim: &Claim| {
            let committing = claim.update(|state| {
                let is_over = state.rolled_out().contains(&covered);
                is_over.then(|| state.commit_release(&covered)).transpose()
            });
            committing.await.map(drop).map_err(DeploymentError::from)
        };
        operator.claimed(run, Scope::write(&covered), "conclude the release", committing).await
    });
    DeploymentError::all(join_all(concluding).await.into_iter().filter_map(Result::err).filter(|error| !is_awaited(error)))
}

pub(super) async fn follow(run: &Run, operator: &Operator<'_>, mut outcome: Outcome) -> Outcome {
    let Some(release) = outcome.release.as_ref().map(|release| release.revision.id).filter(|_| outcome.rolling().next().is_some()) else { return outcome };
    let leading = run.bounded(async || Ok::<_, DeploymentError>(operator.document.state.is_some() && installed(&operator.store().await?.environment(&operator.name())).await?)).await;
    let is_led = leading.unwrap_or_else(|error| {
        tracing::warn!(error = %Report::new(error), "could not ask whether a controller goes on with the release");
        false
    });
    loop {
        let stranded = outcome.rolling().filter(|_| !is_led).filter_map(|(address, rollout)| {
            let reason = rollout.stranded()?.to_owned();
            Some((address.clone(), Unfinished::Pending(DeploymentError::reported(FailureClass::Unavailable, reason))))
        });
        let stranded = stranded.collect::<Vec<_>>();
        outcome.unfinished.extend(stranded);
        let open = outcome.rolling().filter(|(_, rollout)| !rollout.is_paused()).filter_map(|(address, _)| Id::try_from(&address.parent()?).ok()).collect::<BTreeSet<Id<{ Kind::App }>>>();
        if open.is_empty() {
            break outcome;
        }
        let looking = async {
            let pausing = async || {
                sleep(LOOK).await;
                Ok::<_, DeploymentError>(())
            };
            run.bounded(pausing).await?;
            match Box::pin(turn(run, operator, |app| open.contains(app))).await {
                Err(error) if error.class().is_transient() => tracing::warn!(error = %Report::new(error), "could not look how far the release is"),
                looked => looked?,
            }
            run.bounded(async || operator.state().await).await
        };
        let state = match looking.await {
            Ok(state) => state,
            Err(error) => {
                outcome.failures.push(error);
                break outcome;
            }
        };
        for app in open {
            let address = Address::from(&app).child(Segment::Release);
            match course(&state, &app, release) {
                Some(unfinished) => drop(outcome.unfinished.insert(address, unfinished)),
                None => {
                    outcome.unfinished.remove(&address);
                    outcome.released.insert(app.name().clone());
                    for launch in launches(&state, &app) {
                        if let Some(machine) = launch.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).and_then(|on| outcome.machines.get_mut(on.name())) {
                            machine.processes.push(launch);
                        }
                    }
                }
            }
        }
    }
}

pub(super) async fn end_removed(run: &Run, operator: &Operator<'_>, Outcome { removed, .. }: &Outcome) {
    let ending = (!removed.is_empty()).then(|| turn(run, operator, |app| removed.contains(app.name())));
    let ended = OptionFuture::from(ending).await.unwrap_or(Ok(()));
    ended.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "copies of an app that was removed can run until the next `apply`"));
}

fn course(state: &Snapshot, app: &Id<{ Kind::App }>, release: Uuid) -> Option<Unfinished> {
    let address = Address::from(app).child(Segment::Release);
    let own = state.record(&address).into_iter().flat_map(Record::requests).filter(|request| request.release == Some(release)).last();
    let Some(request) = own else { return Some(Unfinished::Failed(refused(&address, "gave way to a newer release of the app"))) };
    match (&request.outcome, request.receipt.as_ref().and_then(Contents::receipt)) {
        (None, Some(stage)) => Some(Unfinished::Rolling(Box::new(OpenRollout::new(request, stage)))),
        (None, None) => Some(Unfinished::Failed(refused(&address, "has not begun. Run `apply` to go on with it"))),
        (Some(ended), _) => ended.result.as_ref().err().map(|reason| Unfinished::Failed(refused(&address, format!("went back to the former version: {reason}")))),
    }
}

async fn sweep_settled(run: &Run, operator: &Operator<'_>, standing: &Standing<'_>, apps: &BTreeSet<Address>) -> Result<(), DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let open = state.rolling_apps().chain(unsettled(operator, &state)?.into_iter().map(|process| process.app)).map(|app| Address::from(&app)).collect::<BTreeSet<_>>();
    let settled = apps - &open;
    let sweeping = (!settled.is_empty()).then(|| retention::sweep(run, operator, standing.engines(), &settled));
    OptionFuture::from(sweeping).await.unwrap_or(Ok(())).or_else(|error| if is_awaited(&error) { Ok(()) } else { Err(error) })
}

async fn advance_open(run: &Run, operator: &Operator<'_>, platform: &impl Platform, (rolling, unsettled): (&BTreeSet<Id<{ Kind::App }>>, &BTreeSet<ProcessReference>)) -> Result<(), DeploymentError> {
    let looked = join_all(rolling.iter().map(async |app| advance(run, operator, platform, app).await)).await;
    let settling = (!unsettled.is_empty()).then(async || {
        let converged = converge(run, operator, platform, unsettled).await.and_then(|Converged { failed, .. }| failures(failed));
        let reaped = reap(run, operator, platform, unsettled).await.and_then(|Converged { failed, .. }| failures(failed));
        [converged, reaped]
    });
    let settled = OptionFuture::from(settling).await;
    DeploymentError::all(looked.into_iter().chain(settled.into_iter().flatten()).filter_map(Result::err).filter(|error| !is_awaited(error)))
}

// --- [ANSWERS]

pub(crate) async fn status(operator: &Operator<'_>, apps: &BTreeSet<Id<{ Kind::App }>>) -> Result<Status, DeploymentError> {
    let reading = async {
        let shared = operator.document.state.as_ref().map(async |_| Ok::<_, DeploymentError>(Fleet::open(operator.store().await?.environment(&operator.name())).await?.unmet().await?));
        Ok::<_, DeploymentError>(OptionFuture::from(shared).await.transpose()?.unwrap_or_default())
    };
    let (state, unmet) = join(operator.state(), reading).await;
    let (state, unmet) = both(state, unmet)?;
    let is_chosen = |app: &Id<{ Kind::App }>| apps.is_empty() || apps.contains(app);
    let reading = state.apps().filter(|(app, _)| is_chosen(app)).map(async |(app, record)| {
        let (split, versions) = state.versions(&app);
        let open = record.open().and_then(|request| Some((request, Contents::receipt(request.receipt.as_ref()?)?)));
        let weight = if let Split::Both(weight) = split { Some(weight) } else { None };
        let watched = open.and_then(|(_, RolloutStage { rollout, strategy, .. })| Some((rollout.as_ref().and_then(analysis)?, strategy)));
        let serves = |process: &ProcessReference| versions.candidate.is_some_and(|candidate| serving(&state, process).into_iter().any(|(_, release)| release == candidate.release));
        let updated = processes(&state, &app).into_iter().filter(serves).collect::<Vec<_>>();
        let verdict = OptionFuture::from(watched.map(async |(analysis, strategy)| verdict(operator, &updated, &versions, (analysis, weight), strategy).await)).await;
        let (release, rollout) = (versions.stable.map(|version| version.release), open.map(|(request, stage)| OpenRollout::new(request, stage)));
        let short = unmet.iter().filter(|(process, _)| Address::from(&app).contains(process)).map(|(process, unmet)| (process.clone(), unmet.clone()));
        let returned = record.latest.as_ref().and_then(Returned::read);
        let status = AppStatus { release, rollout, returned, verdict, unmet: short.collect() };
        (app.name().clone(), status)
    });
    let apps = join_all(reading).await.into_iter().collect();
    let copied = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok()).filter(|process| is_chosen(&process.app));
    let placed = copied.flat_map(|process| serving(&state, &process).into_iter().map(|(on, release)| (on.clone(), (Address::from(&process), release))).collect::<Vec<_>>());
    let hosts = placed.into_group_map().into_iter().map(|(host, serving)| (host, serving.into_iter().into_grouping_map().collect::<BTreeSet<_>>().into_iter().collect()));
    let moved = state.replicas.iter().filter(|(workload, replicas)| !replicas.places.is_empty() && ProcessReference::try_from(*workload).is_ok_and(|process| is_chosen(&process.app)));
    let left = moved.flat_map(|(workload, replicas)| replicas.left().map(move |member| (member.on.clone(), workload.clone()))).into_grouping_map().collect::<BTreeSet<_>>();
    let clusters = clustered(operator, &state, is_chosen).await;
    Ok(Status { environment: operator.name(), apps, hosts: hosts.collect(), clusters, left: left.into_iter().collect() })
}

async fn clustered(operator: &Operator<'_>, state: &Snapshot, is_chosen: impl Fn(&Id<{ Kind::App }>) -> bool) -> BTreeMap<Id<{ Kind::Cluster }>, ClusterStatus> {
    let Some(environment) = operator.environment else { return BTreeMap::new() };
    let connections = operator.connections(environment);
    let copied = state.replicas.iter().filter(|(workload, _)| ProcessReference::try_from(*workload).is_ok_and(|process| is_chosen(&process.app)));
    let placed = copied.flat_map(|(process, replicas)| replicas.members.iter().filter_map(move |(name, member)| Some((member.on.try_as_cluster_ref()?.clone(), (process, name, member)))));
    let reading = placed.into_group_map().into_iter().map(async |(cluster, members)| {
        let found = async { Ok::<_, DeploymentError>(connections.namespace_on(&cluster, state, None).await?.versions().await?) };
        let status = match found.await {
            Ok(found) => {
                let versions = members.into_iter().map(|(process, name, member)| VersionStatus::new(process, member, found.iter().find(|rollout| rollout.version.name() == name)));
                ClusterStatus::Read { versions: versions.collect() }
            }
            Err(failure) => ClusterStatus::Unread { reason: Report::new(failure).to_string() },
        };
        (cluster, status)
    });
    join_all(reading).await.into_iter().collect()
}

pub(crate) async fn promote(run: &Run, operator: &Operator<'_>, app: &Id<{ Kind::App }>) -> Result<(), DeploymentError> {
    let promoting = decide(run, operator, app, async |claim, address| {
        let promoted = |stage: RolloutStage| {
            let rollout = stage.rollout.and_then(|rollout| rollout.promote(Timestamp::now())).ok_or(Fault::Irreversible)?;
            Ok::<_, Fault>(RolloutStage { rollout: Some(rollout), ..stage })
        };
        let promoted = claim.record(address, |record| record.revise(promoted)).await?;
        promoted.map_err(|fault| match fault {
            Fault::Irreversible => refused(address, "has no step to pass. It goes back to its former version, has not begun, or takes over as a whole already"),
            fault => unanswered(address, &fault),
        })
    });
    promoting.await
}

pub(crate) async fn abort(run: &Run, operator: &Operator<'_>, app: &Id<{ Kind::App }>, reason: String) -> Result<(), DeploymentError> {
    let aborting = decide(run, operator, app, async |claim, address| {
        let state = claim.state();
        let rollback = rollback(run, operator, claim, state.versions(app).1.stable).await;
        let withdrawing = claim.record(address, |record| {
            record.revise(|stage: RolloutStage| Ok::<_, Fault>(stage.with_rollback(rollback.clone())))?;
            record.withdraw::<RolloutStage, DeploymentError>(reason, RolloutStage::undo)
        });
        withdrawing.await?.map_err(|fault| match (fault, rollback) {
            (Fault::Irreversible, Rollback::Blocked(obstacles)) => refused(address, format!("cannot return to its former version: {}", obstacles.iter().format("; "))),
            (fault, _) => unanswered(address, &fault),
        })
    });
    aborting.await
}

async fn rollback(run: &Run, operator: &Operator<'_>, claim: &Claim, stable: Option<ReleaseVersion<'_>>) -> Rollback {
    let state = claim.state();
    let schemas = stable.into_iter().flat_map(|version| &version.contents.schemas).filter(|schema| applied(&state, &schema.owner) != Some(schema.digest.as_str()));
    let asking = schemas.map(async |schema| {
        let answer = async {
            let versions = BTreeSet::from([schema.digest.clone()]);
            if schema.instance.is_none() {
                return Box::pin(at_endpoint(operator, &schema.owner, &versions)).await;
            }
            let (instance, database) = state.services.home(&schema.owner).ok_or_else(|| refused(&schema.owner, "stands on no server"))?;
            let asking = async |server: Administration<'_>| Ok::<_, DeploymentError>(server.schema_compatibility(database, &versions).await?);
            operator.administer(run, claim.into(), instance, asking).await
        };
        match answer.await.map(|mut answers| answers.remove(&schema.digest)) {
            Ok(Some(Compatibility::Compatible { .. })) => None,
            Ok(Some(Compatibility::Incompatible(obstacles))) => Some(format!("it does not work with {} any more: {}", schema.owner, obstacles.iter().format(", "))),
            Ok(Some(Compatibility::Unrecorded) | None) => Some(format!("nobody recorded what it uses in {}", schema.owner)),
            Err(error) => Some(format!("{} could not say whether it still works with it: {}", schema.owner, Report::new(error))),
        }
    });
    NEVec::try_from_vec(join_all(asking).await.into_iter().flatten().collect()).map_or(Rollback::Possible, Rollback::Blocked)
}

async fn at_endpoint(operator: &Operator<'_>, database: &Address, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, DeploymentError> {
    let held = Secrets::application(operator.document, operator.environment, operator.host).await?;
    let values = Values { document: operator.document, environment: operator.environment, secrets: &held.names };
    let bound = ExternalRequest::declared(values.view()).find(|bound| bound.address == *database).ok_or_else(|| refused(database, "is bound to no endpoint any more"))?;
    bound.compatibility(values, &Unstarted, versions).await
}

async fn decide(run: &Run, operator: &Operator<'_>, app: &Id<{ Kind::App }>, decision: impl AsyncFnOnce(&Claim, &Address) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
    let owner = Address::from(app);
    operator.claimed(run, Scope::write([&owner]), format_args!("release {app}"), async |claim| decision(claim, &owner.child(Segment::Release)).await).await
}

fn unanswered(address: &Address, fault: &Fault) -> DeploymentError {
    match fault {
        Fault::Stale => refused(address, "has no version that takes over from another"),
        fault => refused(address, fault.to_string()),
    }
}
