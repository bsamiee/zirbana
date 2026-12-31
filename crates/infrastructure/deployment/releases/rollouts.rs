use core::time::Duration;
use core::{fmt, iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_kubernetes::versions::{self, PodState};
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Next, Until, Withdrawal};
use zirbana_provisioning::record::{Awaited, Record, Request, Waiting};
use zirbana_rollouts::copies::{Split, Versions, Weight};
use zirbana_rollouts::rollout::{Analysis, Rollback, Rollout, Share, Strategy, Verdict};
use zirbana_state::{Scope, StateFailure};

use super::fleet::{Fleet, Selection};
use super::{Outcome, Unfinished};
use crate::accounts::Secrets;
use crate::application::Platform;
use crate::application::copies::{self, Converged, Convergence};
use crate::changes::execution::Executor;
use crate::definition::values::Unstarted;
use crate::errors::failure::{Failure, Suggestion};
use crate::errors::{Recovery, both, refused};
use crate::observation::comparison::Compared;
use crate::operator::{Claimed, Operator};
use crate::services::Administration;
use crate::services::external::ExternalRequest;
use crate::services::postgres::schemas::applied;
use crate::state::Snapshot;
use crate::state::controllers::{self, UnmetDemand, installed};
use crate::state::release::{Contents, ReleaseVersion, RolloutStage, Running};
use crate::state::replicas::{Member, Placed, Replicas, Service};
use crate::state::work::Infrastructure;
use crate::state::work::workloads::{Containers, Process, ProcessOutputs};
use crate::{DeploymentError, FailureClass, SuggestedCall};

// --- [VALUES] --------------------------------------------------------------------------

const LOOK: Duration = Duration::from_secs(5);

const HANDOVER: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub environment: Name,
    pub apps: BTreeMap<Name, AppStatus>,
    pub places: BTreeMap<ComputeTarget, Vec<CopyStatus>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unread: BTreeMap<ComputeTarget, Failure>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopyStatus {
    pub address: Address,
    pub release: Uuid,
    #[serde(flatten)]
    pub service: Service,
    pub wanted: usize,
    pub ready: usize,
    pub moved: bool,
    pub obstacle: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pods: BTreeMap<String, PodStatus>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PodStatus {
    pub node: Option<String>,
    #[serde(flatten)]
    pub condition: PodCondition,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum PodCondition {
    #[display("ready")]
    Ready,
    #[display("{obstacle}")]
    Unready { obstacle: String },
    #[display("ending")]
    Ending,
}

impl From<&PodState> for PodCondition {
    fn from(state: &PodState) -> Self {
        match state {
            PodState::Ready => Self::Ready,
            PodState::Unready(obstacle) => Self::Unready { obstacle: obstacle.to_string() },
            PodState::Ending => Self::Ending,
        }
    }
}

impl CopyStatus {
    fn new(process: &ProcessReference, replicas: &Replicas, member: &Member, release: Uuid) -> Self {
        let process = Address::from(process);
        Self {
            address: member.copies.number().map_or_else(|| process.clone(), |number| process.child(Segment::Replica(number))),
            release,
            service: member.service,
            wanted: member.copies.wanted(),
            ready: if member.service == Service::Serving { member.copies.ready() } else { 0 },
            moved: !replicas.places.is_empty() && !replicas.places.contains_key(&member.on),
            obstacle: None,
            pods: BTreeMap::new(),
        }
    }

    fn observed(self, rollout: Option<&versions::Rollout>) -> Self {
        let Some(versions::Rollout { available, obstacle, pods, .. }) = rollout else { return Self { ready: 0, obstacle: Some("the cluster has nothing of it".to_owned()), ..self } };
        let pods = pods.iter().map(|pod| (pod.name.clone(), PodStatus { node: pod.node.clone(), condition: PodCondition::from(&pod.state) }));
        Self { ready: *available as usize, obstacle: obstacle.as_ref().map(ToString::to_string), pods: pods.collect(), ..self }
    }
}

impl fmt::Display for CopyStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, release, service, wanted, ready, moved, obstacle, pods } = self;
        write!(out, "    {address} of release {release} ")?;
        match service {
            Service::Starting { until } => write!(out, "starts, with time until {until}"),
            Service::Serving => out.write_str("serves"),
            Service::Leaving { until } => write!(out, "finishes its connections and jobs, with time until {until}"),
            Service::Stopped => out.write_str("is stopped"),
        }?;
        write!(out, "{}, {ready} of {wanted} ready", if *moved { " at a former place of its process" } else { "" })?;
        obstacle.iter().try_for_each(|obstacle| write!(out, ": {obstacle}"))?;
        pods.iter().try_for_each(|(pod, PodStatus { node, condition })| match node {
            Some(node) => write!(out, "\n      {pod} on node {node}: {condition}"),
            None => write!(out, "\n      {pod} without a node: {condition}"),
        })
    }
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AppStatus {
    pub release: Option<Uuid>,
    pub rollout: Option<OpenRollout>,
    pub returned: Option<Returned>,
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub unmet: BTreeMap<Address, UnmetDemand>,
}

#[skip_serializing_none]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct OpenRollout {
    pub release: Uuid,
    pub stage: Option<Rollout>,
    pub waiting: Option<Waiting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema, derive_more::Display)]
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
        Self { release: request.release.unwrap_or(request.id), stage: rollout.clone(), waiting: request.waiting() }
    }

    pub fn is_paused(&self) -> bool { self.stage.as_ref().and_then(Rollout::analysis).is_some_and(|analysis| analysis.pause().is_some()) }

    fn stranded(&self) -> Option<&str> { self.waiting.as_ref().filter(|waiting| waiting.awaited == Awaited::NextRun).map(|waiting| waiting.reason.as_str()) }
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
        self.places.iter().try_for_each(|(on, copies)| {
            writeln!(out, "  {on}")?;
            copies.iter().try_for_each(|copy| writeln!(out, "{copy}"))
        })?;
        self.unread.iter().try_for_each(|(on, failure)| writeln!(out, "  {on} could not be read: {failure}"))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("waits for a person: {0}")]
pub(super) struct Paused(pub OpenRollout);

impl From<Paused> for DeploymentError {
    fn from(paused: Paused) -> Self { Self::raised(Recovery { class: FailureClass::Paused, next: Some(Suggestion::Here(SuggestedCall::ReleaseStatus)), .. }, paused) }
}

// --- [TAKEOVERS]

pub(crate) struct Takeover<'run, P> {
    pub claimed: Claimed<'run>,
    pub platform: &'run P,
    pub app: &'run Id<{ Kind::App }>,
}

impl<P: Platform> Takeover<'_, P> {
    // --- [STEPS]

    pub(crate) async fn proceed(&self, first: RolloutStage, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let ingress = Address::from(self.app).child(Segment::Ingress);
        let command = async |step: &mut Step<'_, Infrastructure, DeploymentError>, stage: RolloutStage| {
            let (split, is_gradual) = (stage.split(), stage.strategy.is_gradual());
            let is_watched = |stage: &RolloutStage| stage.rollout.as_ref().and_then(Rollout::analysis).is_some();
            let was_watched = is_watched(&stage);
            let is_shifting = stage.rollout.is_some() && !was_watched;
            let next = self.look(stage).await?;
            let has_shifted = is_shifting && matches!(&next, Next::Stage(next) if next.split() != split || is_watched(next));
            if has_shifted || was_watched && split != Split::Stable {
                step.settle_part(&ingress, Ok(Outputs::default()));
                is_gradual.then(|| step.patience = Some(Duration::ZERO));
            }
            Ok(next)
        };
        let (is_superseded, former) = (step.request.withdrawal == Some(Withdrawal::Superseded), first.former.clone());
        let leaving = async |former: BTreeMap<Address, Placed>| {
            let state = self.claimed.claim.current().await?;
            let placed = if state.versions(self.app).1.candidate.is_some() { BTreeMap::new() } else { former };
            let processes = if is_superseded { BTreeSet::new() } else { state.processes_of(self.app) };
            self.leave(&processes, &placed).await
        };
        match step.proceed(first, command, RolloutStage::undo).await {
            Ok(stage) => {
                let (outputs, settled) = self.complete(step, stage).await?;
                let left = leaving(BTreeMap::new()).await;
                left.unwrap_or_else(|error| tracing::warn!(app = %self.app, error = %Report::new(error), "the release is complete, and copies of the former version have not left yet"));
                settled.into_iter().chain([(ingress, Outputs::default())]).for_each(|(part, outputs)| step.settle_part(&part, Ok(outputs)));
                Ok(outputs)
            }
            Err(failure) if failure.pending().is_some() => Err(failure),
            Err(failure) => DeploymentError::cleaned(Err(failure), leaving(former).await),
        }
    }

    pub(crate) async fn resume(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let stage = step.request.receipt_of::<Contents>().cloned().ok_or_else(|| refused(&step.change.address, "has not begun. Run `apply` to go on with it"))?;
        self.proceed(stage, step).await
    }

    async fn look(&self, stage: RolloutStage) -> Result<Next<RolloutStage, RolloutStage>, DeploymentError> {
        let state = self.claimed.claim.current().await?;
        let (processes, (_, versions)) = (state.processes_of(self.app), state.versions(self.app));
        if stage.is_replaced {
            let replaced = versions.candidate.map(|version| version.release);
            let has_served = processes.is_empty() || replaced.is_some_and(|replaced| processes.iter().any(|process| state.serves(process, replaced)));
            return Ok(if has_served { Next::Complete(stage) } else { Next::Undone { reason: "a newer release replaced it before a copy of it served".to_owned() } });
        }
        let rollback = self.claimed.rollback_to(versions.stable).await;
        let is_changed = |recorded: &Rollback| mem::discriminant(recorded) != mem::discriminant(&rollback);
        if stage.rollout.as_ref().and_then(Rollout::rollback).is_some_and(is_changed) {
            return Ok(Next::Stage(stage.with_rollback(rollback)));
        }
        let is_leaving = state.record(&Address::from(self.app).child(Segment::Release)).and_then(Record::open).is_some_and(|open| open.action == Action::Remove);
        let Converged { workloads, waiting: awaited, failures } = match stage.rollout {
            None if !is_leaving => self.convergence(&processes, &stage.placed).compare().await?,
            None | Some(_) => self.handing_over(self.convergence(&processes, &stage.placed).converge()).await?,
        };
        DeploymentError::all(failures)?;
        let waiting = (!awaited.is_empty()).then(|| awaited.iter().format_with("; ", |(process, waiting), out| out(&format_args!("{process} {waiting}"))).to_string());
        if awaited.values().any(|waiting| matches!(waiting, copies::Waiting::Claimed(_))) {
            return Ok(Next::Wait { stage, until: Until::After(LOOK), reason: waiting.unwrap_or_default() });
        }
        let stage = RolloutStage { placed: BTreeMap::new(), ..stage };
        let is_held = awaited.values().any(copies::Waiting::holds);
        let until = if !is_held || awaited.values().any(copies::Waiting::passes) { Until::After(LOOK) } else { Until::NextRun };
        if is_leaving {
            let mut serving = workloads.iter().filter(|(_, workload)| workload.serving().total() > 0);
            return Ok(match serving.next() {
                Some((process, _)) => Next::Wait { stage, until, reason: waiting.unwrap_or_else(|| format!("a copy of {process} still serves")) },
                None => Next::Complete(stage),
            });
        }
        let (processes, workloads): (Vec<_>, Vec<_>) = workloads.into_iter().unzip();
        let (split, strategy, now) = (stage.split(), &stage.strategy, Timestamp::now());
        let next: Next<Rollout, ()> = match (stage.rollout.clone(), waiting.as_ref().filter(|_| is_held)) {
            (None, _) => match Rollout::begin(strategy, rollback, &workloads) {
                Some(rollout) => Next::Stage(rollout),
                None => return self.settle(stage).await,
            },
            (Some(rollout), Some(reason)) if rollout.analysis().is_none() && split != Split::Stable => Next::Wait { stage: rollout, until, reason: reason.clone() },
            (Some(rollout), waiting) => {
                let weight = workloads.iter().filter_map(|workload| workload.outlook(split).1.candidate).min();
                let updated = iter::zip(processes, &workloads).filter(|(_, workload)| workload.outlook(split).0.candidate > 0).map(|(process, _)| process).collect::<Vec<_>>();
                let comparing = rollout.analysis().map(async |analysis| self.claimed.verdict(&updated, &versions, analysis, weight, strategy).await);
                let verdict = OptionFuture::from(comparing).await;
                let is_starting = awaited.values().all(|waiting| matches!(waiting, copies::Waiting::Starting { .. }));
                let goes_on = |next: &Rollout| next.split() != Split::Stable && (is_starting || next.split() != split);
                match (rollout.clone().with_rollback(rollback).next(verdict, strategy, &workloads, LOOK, now).into(), waiting) {
                    (Next::Complete(()), Some(reason)) => Next::Wait { stage: rollout, until, reason: reason.clone() },
                    (Next::Stage(next), Some(reason)) if goes_on(&next) => Next::Wait { stage: rollout, until, reason: reason.clone() },
                    (Next::Wait { stage, .. }, Some(reason)) if stage.analysis().is_none() => Next::Wait { stage, until, reason: reason.clone() },
                    (next, _) => next,
                }
            }
        };
        let is_same = |rollout: &Rollout| stage.rollout.as_ref().is_some_and(|former| (former.split(), former.analysis()) == (rollout.split(), rollout.analysis()));
        Ok(match next {
            Next::Stage(rollout) if is_same(&rollout) => Next::Wait { reason: waiting.unwrap_or_else(|| rollout.to_string()), stage, until },
            Next::Stage(rollout) => Next::Stage(RolloutStage { rollout: Some(rollout), ..stage }),
            Next::Wait { stage: rollout, until, reason } => Next::Wait { stage: RolloutStage { rollout: Some(rollout), ..stage }, until, reason: waiting.filter(|_| !is_held).unwrap_or(reason) },
            Next::Complete(()) => Next::Complete(stage),
            Next::Undone { reason } => Next::Undone { reason },
        })
    }

    // --- [COPIES]

    fn convergence<'step>(&'step self, processes: &'step BTreeSet<ProcessReference>, placed: &'step BTreeMap<Address, Placed>) -> Convergence<'step, P> {
        Convergence { operator: &self.claimed, platform: self.platform, processes, placed: Some(placed), .. }
    }

    async fn handing_over<T>(&self, converging: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        let before = self.claimed.claim.current().await?;
        let converged = converging.await?;
        Box::pin(self.claimed.hand_over(self.platform, &before, &self.app.into())).await;
        Ok(converged)
    }

    async fn settle(&self, stage: RolloutStage) -> Result<Next<RolloutStage, RolloutStage>, DeploymentError> {
        let processes = self.claimed.claim.current().await?.processes_of(self.app);
        let Converged { waiting, failures, .. } = self.handing_over(self.convergence(&processes, &BTreeMap::new()).converge()).await?;
        let (unstarted, waiting): (Vec<_>, Vec<_>) = waiting.into_iter().partition_map(|(process, waiting)| match waiting {
            copies::Waiting::Former { source: Some(error), .. } => Either::Left(error.at(Address::from(&process))),
            waiting => Either::Right((process, waiting)),
        });
        DeploymentError::all(failures.into_iter().chain(unstarted))?;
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

    async fn leave(&self, processes: &BTreeSet<ProcessReference>, placed: &BTreeMap<Address, Placed>) -> Result<(), DeploymentError> {
        if processes.is_empty() && placed.is_empty() {
            return Ok(());
        }
        let (end, recorded) = (Instant::now() + HANDOVER, BTreeMap::new());
        let mut placed = placed;
        loop {
            let Converged { waiting, failures, .. } = self.handing_over(self.convergence(processes, placed).settle()).await?;
            DeploymentError::all(failures)?;
            let state = self.claimed.claim.current().await?;
            let is_placed = placed.iter().all(|(process, former)| state.replicas.get(process).is_none_or(|replicas| replicas.places == former.places));
            placed = if is_placed { &recorded } else { placed };
            let held = waiting.iter().find_map(|(process, waiting)| {
                let passes = matches!(waiting, copies::Waiting::Claimed(_));
                (passes || matches!(waiting, copies::Waiting::Running(_) | copies::Waiting::Silent(_))).then(|| (passes, format!("{process} {waiting}")))
            });
            match held.or_else(|| state.remaining(processes, &waiting).map(|reason| (true, reason))) {
                None => return Ok(()),
                Some((true, _)) if Instant::now() < end => self.claimed.run.pause(LOOK).await?,
                Some((_, reason)) if is_placed => {
                    tracing::warn!(app = %self.app, reason, "copies of the former version have not left yet");
                    return Ok(());
                }
                Some((_, reason)) => return Err(refused(&self.app.into(), format!("keeps the places of the release that failed until the next `apply`, as {reason}"))),
            }
        }
    }

    async fn complete(
        &self,
        step: &Step<'_, Infrastructure, DeploymentError>,
        RolloutStage { images, inputs, parts, .. }: RolloutStage,
    ) -> Result<(Outputs<Infrastructure>, Vec<(Address, Outputs<Infrastructure>)>), DeploymentError> {
        let (former, now) = (step.secrets_of::<Contents>(), Timestamp::now());
        let prepared = step.request.secrets_of::<Contents>().cloned().unwrap_or_default();
        let settled = parts.into_iter().map(|(process, request)| {
            let registration = prepared.get(&process).cloned();
            let outputs = match (process.kind(), request.action) {
                (Kind::Process, action) if action != Action::Remove => Outputs::confidential::<Process>(ProcessOutputs::Copies(Containers::default()), registration),
                _ => Outputs::default(),
            };
            (process, request, outputs)
        });
        let settled = settled.collect::<Vec<_>>();
        let state = self.claimed.state();
        let outputs = step.change.work_of::<Contents>().map_or_default(|_| {
            let registrations = prepared.into_iter().map(|(process, registration)| {
                let earlier = former.and_then(|registrations| registrations.get(&process));
                (process, registration.activated(earlier, now))
            });
            let running = Running { images, inputs, last_runs: state.runs_of(&self.app.into()) };
            Outputs::confidential::<Contents>(running, registrations.collect())
        });
        let declared = step.change.work_of::<Contents>().into_iter().flat_map(|contents| contents.app.processes());
        let declared = declared.map(|(process, _)| Address::from(&ProcessReference { app: self.app.clone(), process: process.clone() })).collect::<BTreeSet<_>>();
        let is_dropped = |address: &Address, record: &Record<Infrastructure>| {
            let is_own = matches!(address.segments(), [Segment::App(app), Segment::Process(_)] if app == self.app.name());
            is_own && !declared.contains(address) && matches!(record.outputs_of::<Process>(), Some(ProcessOutputs::Copies(_)))
        };
        let completing = self.claimed.claim.update(|state| {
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

impl Snapshot {
    fn processes_of(&self, app: &Id<{ Kind::App }>) -> BTreeSet<ProcessReference> {
        let (_, versions) = self.versions(app);
        let declared = versions.both().into_iter().flatten().flat_map(|version| version.contents.app.processes()).filter(|(_, process)| !process.run.is_task());
        let declared = declared.map(|(name, _)| ProcessReference { app: app.clone(), process: name.clone() }).collect::<BTreeSet<_>>();
        let recorded = self.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok()).filter(|process| process.app == *app);
        declared.into_iter().chain(recorded).collect()
    }

    fn remaining(&self, processes: &BTreeSet<ProcessReference>, waiting: &BTreeMap<ProcessReference, copies::Waiting>) -> Option<String> {
        processes.iter().find_map(|process| {
            let replicas = self.replicas.get(&Address::from(process)).filter(|replicas| !replicas.places.is_empty())?;
            let mut left = replicas.left().filter(|member| member.on.try_as_machine_ref().is_none_or(|machine| self.retains_work(machine.name())));
            left.next().map(|Member { on, service, .. }| match (service, waiting.get(process)) {
                (Service::Leaving { until }, _) => format!("a copy of {process} on {on} finishes its open connections or jobs, with time until {until}"),
                (_, Some(waiting)) => format!("a copy of {process} still serves on {on}, as the process {waiting}"),
                (_, None) => format!("a copy of {process} still serves on {on}"),
            })
        })
    }

    fn unfinished(&self, app: &Id<{ Kind::App }>, release: Uuid, is_led: bool) -> Option<Unfinished> {
        let address = Address::from(app).child(Segment::Release);
        let own = self.record(&address).into_iter().flat_map(Record::requests).filter(|request| request.release == Some(release)).last();
        let Some(request) = own else { return Some(Unfinished::Failed(refused(&address, "gave way to a newer release of the app"))) };
        match (&request.outcome, request.receipt_of::<Contents>()) {
            (None, Some(stage)) => {
                let rollout = OpenRollout::new(request, stage);
                let stranded = rollout.stranded().filter(|_| !is_led).map(|reason| Unfinished::Pending(DeploymentError::reported(FailureClass::Unavailable, reason)));
                Some(stranded.unwrap_or_else(|| Unfinished::Rolling(Box::new(rollout))))
            }
            (None, None) => Some(Unfinished::Failed(refused(&address, "has not begun. Run `apply` to go on with it"))),
            (Some(ended), _) => ended.result.as_ref().err().map(|reason| Unfinished::Failed(refused(&address, format!("went back to the former version: {reason}")))),
        }
    }
}

// --- [COMPARISON]

impl Operator<'_> {
    async fn verdict(
        &self,
        processes: &[ProcessReference],
        versions: &Versions<Option<ReleaseVersion<'_>>>,
        analysis: &Analysis,
        weight: Option<Weight>,
        strategy: &Strategy<quantities::Duration>,
    ) -> Verdict {
        let limits = strategy.bake.as_ref().map_or_default(|bake| *bake.limits());
        let unread = limits.compare([]);
        let share = weight.and_then(|weight| Share::try_from(f64::from(weight)).ok());
        let Some((candidate, share)) = versions.candidate.zip(share).filter(|_| matches!(unread, Verdict::Inconclusive(_))) else { return unread };
        let releases = Compared { stable: versions.stable.map(|version| version.release), candidate: candidate.release, share, since: analysis.since(), looked: None };
        self.compare(processes, &releases, &limits).await.unwrap_or_else(|error| {
            tracing::warn!(release = %candidate.release, error = %Report::new(error), "could not compare the releases");
            unread
        })
    }

    async fn endpoint_compatibility(&self, database: &Address, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, DeploymentError> {
        let operator = self.clone().with_secrets(Secrets::application(self.document, Some(self.environment), self.host).await?);
        let bound = ExternalRequest::declared(operator.view).find(|bound| bound.address == *database).ok_or_else(|| refused(database, "is bound to no endpoint any more"))?;
        bound.resolve(&operator, &Unstarted)?.compatibility(versions).await
    }
}

impl Claimed<'_> {
    async fn rollback_to(&self, stable: Option<ReleaseVersion<'_>>) -> Rollback {
        let state = self.state();
        let schemas = stable.into_iter().flat_map(|version| &version.contents.schemas).filter(|schema| applied(&state, &schema.owner) != Some(schema.digest.as_str()));
        let asking = schemas.map(async |schema| {
            let answer = async {
                let versions = BTreeSet::from([schema.digest.clone()]);
                if schema.instance.is_none() {
                    return Box::pin(self.endpoint_compatibility(&schema.owner, &versions)).await;
                }
                let (instance, database) = state.services.home(&schema.owner).ok_or_else(|| refused(&schema.owner, "stands on no server"))?;
                let asking = async |server: Administration<'_>| Ok::<_, DeploymentError>(server.schema_compatibility(database, &versions).await?);
                self.administer(self.claim.into(), instance, asking).await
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
}

// --- [LOOKS]

fn is_awaited(error: &DeploymentError) -> bool {
    let is_claimed = error.leaves(None).all(|(_, leaf)| matches!(leaf, DeploymentError::Store(StateFailure::Held { .. })));
    is_claimed || matches!(error.pending(), Some(Pending::Awaiting(_)))
}

impl Fleet<'_> {
    async fn advance(&self, app: &Id<{ Kind::App }>) -> Result<(), DeploymentError> {
        let owner = Address::from(app);
        let advancing = self.claimed(Scope::write([&owner]), format!("release {app}"), async |claimed| {
            let address = owner.child(Segment::Release);
            let Some(change) = claimed.state().record(&address).and_then(Record::open).map(|open| open.resumed(address)) else { return Ok(()) };
            let takeover = Takeover { claimed: *claimed, platform: self, app };
            Executor { claimed: claimed.context(), patience: Some(Duration::ZERO), .. }.perform(change, async |step| takeover.resume(step).await).await.map(drop)
        });
        match Box::pin(advancing).await {
            Err(error) if matches!(error.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected { .. }, .. })) => {
                tracing::warn!(%app, error = %Report::new(error), "a release went back to its former version");
                Ok(())
            }
            advanced => advanced,
        }
    }
}

impl Operator<'_> {
    pub(crate) async fn advance_rollouts(&self) -> Result<(), DeploymentError> { self.advance_apps(|_| true).await }

    async fn advance_apps(&self, includes: impl Fn(&Id<{ Kind::App }>) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let rolling = state.rolling_apps().filter(&includes).collect::<BTreeSet<_>>();
        let unsettled = self.unsettled_copies(&state)?.into_iter().filter(|process| includes(&process.app)).collect::<BTreeSet<_>>();
        let apps = rolling.iter().chain(unsettled.iter().map(|process| &process.app)).map(Address::from).collect::<BTreeSet<_>>();
        let looking = async |fleet: &Fleet<'_>| {
            let advanced = join_all(rolling.iter().map(async |app| fleet.advance(app).await)).await;
            let settled = OptionFuture::from((!unsettled.is_empty()).then(|| fleet.settle(&unsettled))).await;
            let settled = settled.map(|settled| settled.and_then(|Converged { failures, .. }| DeploymentError::all(failures)));
            let failed = [advanced, settled.into_iter().collect(), vec![fleet.sweep(&apps).await]].into_iter().flatten().filter_map(Result::err);
            DeploymentError::all(failed.filter(|error| !is_awaited(error)))
        };
        let looked = OptionFuture::from((!apps.is_empty()).then(|| Box::pin(self.fleet(&state, Selection::Apps(&apps), looking)))).await;
        let concluded = OptionFuture::from(state.releases.rolling().next().map(|_| self.conclude_releases())).await;
        both(looked.unwrap_or(Ok(())), concluded.unwrap_or(Ok(()))).map(drop)
    }

    async fn conclude_releases(&self) -> Result<(), DeploymentError> {
        let concluding = self.state().await?.rolled_out().into_iter().map(async |covered| {
            let committing = async |claimed: &Claimed<'_>| {
                let committing = claimed.claim.update(|state| {
                    let is_over = state.rolled_out().contains(&covered);
                    is_over.then(|| state.commit_release(&covered)).transpose()
                });
                committing.await.map(drop).map_err(DeploymentError::from)
            };
            self.claimed(Scope::write(&covered), "conclude the release", committing).await
        });
        DeploymentError::all(join_all(concluding).await.into_iter().filter_map(Result::err).filter(|error| !is_awaited(error)))
    }

    async fn is_led(&self) -> bool {
        let asking = self.run.bounded(async || Ok::<_, DeploymentError>(self.document.state.is_some() && installed(&self.partition().await?).await?));
        asking.await.unwrap_or_else(|error| {
            tracing::warn!(error = %Report::new(error), "could not ask whether a controller goes on with the release");
            false
        })
    }

    async fn attend(&self, apps: &BTreeSet<Id<{ Kind::App }>>, is_led: bool, mut look: impl FnMut(&Snapshot)) -> Result<(), DeploymentError> {
        loop {
            let state = self.state().await?;
            look(&state);
            let goes_on = |request: &Request<Infrastructure>, stage: &RolloutStage| {
                let rollout = OpenRollout::new(request, stage);
                request.withdrawal.is_some() || !rollout.is_paused() && (is_led || rollout.stranded().is_none())
            };
            let open = state.rollouts().filter(|(app, request, stage)| apps.contains(app) && goes_on(request, stage)).map(|(app, ..)| app).collect::<BTreeSet<_>>();
            if open.is_empty() {
                break Ok(());
            }
            match Box::pin(self.advance_apps(|app| open.contains(app))).await {
                Err(error) if error.class().is_transient() => tracing::warn!(error = %Report::new(error), "could not look how far the release is"),
                advanced => advanced?,
            }
            self.run.pause(LOOK).await?;
        }
    }

    pub(super) async fn follow_rollouts(&self, mut outcome: Outcome) -> Outcome {
        let rolling = |outcome: &Outcome| outcome.rolling().filter_map(|(address, _)| Id::try_from(&address.parent()?).ok()).collect::<BTreeSet<Id<{ Kind::App }>>>();
        let apps = rolling(&outcome);
        if let Some(release) = outcome.release.as_ref().map(|release| release.revision.id).filter(|_| !apps.is_empty()) {
            let is_led = self.is_led().await;
            let look = |state: &Snapshot| {
                for app in rolling(&outcome) {
                    let address = Address::from(&app).child(Segment::Release);
                    let Some(unfinished) = state.unfinished(&app, release, is_led) else {
                        outcome.unfinished.remove(&address);
                        outcome.released.insert(app.name().clone());
                        for launch in state.launches(&app) {
                            if let Some(machine) = launch.target.as_ref().and_then(ComputeTarget::try_as_machine_ref).and_then(|on| outcome.machines.get_mut(on.name())) {
                                machine.processes.push(launch);
                            }
                        }
                        continue;
                    };
                    outcome.unfinished.insert(address, unfinished);
                }
            };
            let attended = self.attend(&apps, is_led, look).await;
            outcome.failures.extend(attended.err());
        }
        let ending = (!outcome.removed.is_empty()).then(|| self.advance_apps(|app| outcome.removed.contains(app.name())));
        let ended = OptionFuture::from(ending).await.unwrap_or(Ok(()));
        ended.unwrap_or_else(|error| tracing::warn!(error = %Report::new(error), "copies of an app that was removed can run until the next `apply`"));
        outcome
    }
}

// --- [ANSWERS]

impl Operator<'_> {
    pub(crate) async fn release_status(&self, apps: &BTreeSet<Id<{ Kind::App }>>) -> Result<Status, DeploymentError> { self.run.bounded(async || self.read_status(apps).await).await }

    async fn read_status(&self, apps: &BTreeSet<Id<{ Kind::App }>>) -> Result<Status, DeploymentError> {
        let reading = async {
            let shared = self.document.state.as_ref().map(async |_| Ok::<_, DeploymentError>(controllers::Fleet::open(self.partition().await?).await?.unmet().await?));
            Ok::<_, DeploymentError>(OptionFuture::from(shared).await.transpose()?.unwrap_or_default())
        };
        let (state, unmet) = join(self.state(), reading).await;
        let (state, unmet) = both(state, unmet)?;
        let is_chosen = |app: &Id<{ Kind::App }>| apps.is_empty() || apps.contains(app);
        let reading = state.apps().filter(|(app, _)| is_chosen(app)).map(async |(app, record)| {
            let (split, versions) = state.versions(&app);
            let open = record.open().and_then(|request| Some((request, request.receipt_of::<Contents>()?)));
            let weight = if let Split::Both(weight) = split { Some(weight) } else { None };
            let watched = open.and_then(|(_, RolloutStage { rollout, strategy, .. })| Some((rollout.as_ref()?.analysis()?, strategy)));
            let serves = |process: &ProcessReference| versions.candidate.is_some_and(|candidate| state.serves(process, candidate.release));
            let updated = state.processes_of(&app).into_iter().filter(serves).collect::<Vec<_>>();
            let verdict = OptionFuture::from(watched.map(async |(analysis, strategy)| self.verdict(&updated, &versions, analysis, weight, strategy).await)).await;
            let (release, rollout) = (versions.stable.map(|version| version.release), open.map(|(request, stage)| OpenRollout::new(request, stage)));
            let short = unmet.iter().filter(|(process, _)| Address::from(&app).contains(process)).map(|(process, unmet)| (process.clone(), unmet.clone()));
            let returned = record.latest.as_ref().and_then(Returned::read);
            let status = AppStatus { release, rollout, returned, verdict, unmet: short.collect() };
            (app.name().clone(), status)
        });
        let apps = join_all(reading).await.into_iter().collect();
        let copied = state.replicas.iter().filter_map(|(workload, replicas)| Some((ProcessReference::try_from(workload).ok().filter(|process| is_chosen(&process.app))?, replicas))).collect_vec();
        let clusters = copied.iter().flat_map(|(_, replicas)| replicas.members.values()).filter_map(|member| member.on.try_as_cluster_ref()).collect::<BTreeSet<_>>();
        let reading = clusters.into_iter().map(async |cluster| {
            let reading = async { Ok::<_, DeploymentError>(self.namespace(cluster, &state).await?.versions().await?) };
            (ComputeTarget::from(cluster.clone()), reading.await)
        });
        let clusters = join_all(reading).await.into_iter().collect::<BTreeMap<_, _>>();
        let copies = copied.iter().flat_map(|(process, replicas)| {
            let releases = state.copy_releases(process);
            let status = |(name, member): (&String, &Member)| {
                let copy = CopyStatus::new(process, replicas, member, releases.get(name).copied().unwrap_or(member.release));
                let copy = match clusters.get(&member.on) {
                    Some(Ok(known)) => copy.observed(known.iter().find(|rollout| rollout.version.name() == name)),
                    Some(Err(_)) | None => copy,
                };
                (member.on.clone(), [copy])
            };
            replicas.members.iter().map(status).collect_vec()
        });
        let places = grouped(copies);
        let unread = clusters.into_iter().filter_map(|(on, known)| Some((on, Failure::from(known.err()?))));
        Ok(Status { environment: self.name().clone(), apps, places, unread: unread.collect() })
    }

    // --- [DECISIONS]

    pub(crate) async fn continue_release(&self, app: &Id<{ Kind::App }>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let promoting = self.decide(app, async |claimed, address| {
            let promoted = |stage: RolloutStage| {
                let rollout = stage.rollout.and_then(|rollout| rollout.promote(Timestamp::now())).ok_or(Fault::Irreversible)?;
                Ok::<_, Fault>(RolloutStage { rollout: Some(rollout), ..stage })
            };
            let promoted = claimed.claim.record(address, |record| record.revise(promoted)).await?;
            promoted.map_err(|fault| match fault {
                Fault::Irreversible => refused(address, "has no step to pass. It goes back to its former version, has not begun, or takes over as a whole already"),
                fault => unanswered(address, &fault),
            })
        });
        promoting.await
    }

    pub(crate) async fn abort_release(&self, app: &Id<{ Kind::App }>, reason: String) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let aborting = self.decide(app, async |claimed, address| {
            let rollback = claimed.rollback_to(claimed.state().versions(app).1.stable).await;
            let withdrawing = claimed.claim.record(address, |record| {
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

    async fn decide(&self, app: &Id<{ Kind::App }>, decision: impl AsyncFnOnce(&Claimed<'_>, &Address) -> Result<(), DeploymentError>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let (owner, apps) = (Address::from(app), BTreeSet::from([app.clone()]));
        let address = owner.child(Segment::Release);
        self.claimed(Scope::write([&owner]), format_args!("release {app}"), async |claimed| decision(claimed, &address).await).await?;
        let is_led = self.is_led().await;
        if !is_led {
            self.attend(&apps, is_led, |_| ()).await?;
        }
        let status = self.release_status(&apps).await?;
        let stranded = status.apps.values().filter(|_| !is_led).find_map(|app| app.rollout.as_ref()?.stranded()).map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason).at(address));
        Ok((status, stranded))
    }
}

fn unanswered(address: &Address, fault: &Fault) -> DeploymentError {
    match fault {
        Fault::Stale => refused(address, "has no version that takes over from another"),
        fault => refused(address, fault.to_string()),
    }
}
