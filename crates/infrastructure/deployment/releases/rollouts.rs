use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, mem};
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::image::Digest;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::quantities;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_kubernetes::versions::{self, PodStatus};
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Action;
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::procedure::{Awaited, Next, Until, Withdrawal};
use zirbana_provisioning::record::{Record, Request, Waiting};
use zirbana_rollouts::copies::{Split, Versions, Weight};
use zirbana_rollouts::rollout::{self, Hold, Rollback, Rollout, Share, Strategy, Verdict};
use zirbana_state::Scope;

use super::fleet::{Fleet, Selection};
use super::{Outcome, Unfinished};
use crate::accounts::Secrets;
use crate::application::Platform;
use crate::application::copies::{self, Converged, Convergence, Part};
use crate::changes::execution::Executor;
use crate::definition::values::Unstarted;
use crate::errors::{both, refused};
use crate::observation::comparison::Compared;
use crate::operator::{Claimed, Operator};
use crate::services::Administration;
use crate::services::external::ExternalRequest;
use crate::services::postgres::schemas::applied;
use crate::state::Snapshot;
use crate::state::controllers::{self, UnmetDemand, installed};
use crate::state::release::{Contents, ReleaseVersion, RolloutStage, Running, release_id};
use crate::state::replicas::{Member, Placed, Replicas, Service};
use crate::state::work::registration::Registration;
use crate::state::work::workloads::Process;
use crate::state::work::{self, Infrastructure};
use crate::{Classified, DeploymentError, FailureClass, SuggestedCall};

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
    pub unread: BTreeMap<ComputeTarget, DeploymentError>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CopyStatus {
    pub address: Address,
    pub id: String,
    pub release: Uuid,
    #[schemars(with = "Option<String>")]
    pub image: Option<Digest>,
    pub port: Option<NonZero<u16>>,
    #[schemars(with = "Option<String>")]
    pub endpoint: Option<SocketAddr>,
    #[serde(flatten)]
    pub service: Service,
    pub wanted: usize,
    pub ready: usize,
    pub moved: bool,
    pub obstacle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pods: Vec<PodStatus>,
}

impl CopyStatus {
    fn observed(self, known: &[versions::Rollout]) -> Self {
        let Some(versions::Rollout { available, progress, pods, .. }) = known.iter().find(|rollout| rollout.version.name == self.id) else {
            return Self { ready: 0, obstacle: Some("the cluster has nothing of it".to_owned()), ..self };
        };
        Self { ready: *available as usize, obstacle: (*progress != versions::Progress::Ready).then(|| progress.to_string()), pods: pods.clone(), ..self }
    }
}

impl fmt::Display for CopyStatus {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, release, image, endpoint, service, wanted, ready, moved, obstacle, pods, .. } = self;
        write!(out, "{address} of release {release} ")?;
        match service {
            Service::Starting { until } => write!(out, "starts, with time until {until}"),
            Service::Serving => out.write_str("serves"),
            Service::Leaving { until } => write!(out, "finishes its connections and jobs, with time until {until}"),
            Service::Stopped => out.write_str("is stopped"),
        }?;
        write!(out, "{}, {ready} of {wanted} ready", if *moved { " at a former place of its process" } else { "" })?;
        endpoint.iter().try_for_each(|endpoint| write!(out, " at {endpoint}"))?;
        image.iter().try_for_each(|image| write!(out, " ({image})"))?;
        obstacle.iter().try_for_each(|obstacle| write!(out, ": {obstacle}"))?;
        pods.iter().try_for_each(|PodStatus { name, node, state, .. }| match node {
            Some(node) => write!(out, "\n      {name} on node {node}: {state}"),
            None => write!(out, "\n      {name} without a node: {state}"),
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
    fn read(request: &Request<Infrastructure>) -> Option<Self> { Some(Self { release: release_id(request), at: request.ended()?, reason: request.rejection()?.to_owned() }) }
}

impl OpenRollout {
    pub(crate) fn new(request: &Request<Infrastructure>, RolloutStage { rollout, .. }: &RolloutStage) -> Self {
        Self { release: release_id(request), stage: rollout.clone(), waiting: request.waiting() }
    }

    pub fn is_paused(&self) -> bool { self.stage.as_ref().and_then(Rollout::pause).is_some() }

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
            copies.iter().try_for_each(|copy| writeln!(out, "    {copy}"))
        })?;
        self.unread.iter().try_for_each(|(on, failure)| writeln!(out, "  {on} could not be read: {failure}"))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("waits for a person: {0}")]
pub(super) struct Paused(pub OpenRollout);

impl Classified for Paused {
    fn class(&self) -> FailureClass { FailureClass::Paused }

    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> { Some(SuggestedCall::ReleaseStatus(environment?.clone().into())) }
}

// --- [TAKEOVERS]

impl copies::Awaited {
    fn until(self) -> Until { if self <= Self::Removal { Until::After(LOOK) } else { Until::NextRun } }
}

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
            let shared = |stage: &RolloutStage| stage.rollout.as_ref().map(|rollout| (rollout.since().is_some(), rollout.split()));
            let (former, is_gradual) = (shared(&stage), stage.strategy.is_gradual());
            let next = self.look(stage).await?;
            let has_shifted = former.is_some_and(|former| former.0 || matches!(&next, Next::Stage(next) if shared(next) != Some(former)));
            if has_shifted {
                step.settle_part(&ingress, Ok(Outputs::default()));
                is_gradual.then(|| step.patience = Some(Duration::ZERO));
            }
            Ok(next)
        };
        let (is_superseded, former) = (step.request.withdrawal() == Some(&Withdrawal::Superseded), first.former.clone());
        let leaving = async |former: BTreeMap<Address, Placed>| {
            let state = self.claimed.claim.current().await?;
            let placed = if state.versions(self.app).1.candidate.is_some() { BTreeMap::new() } else { former };
            let processes = if is_superseded { BTreeSet::new() } else { state.processes_of(self.app) };
            self.leave(&processes, &placed).await
        };
        match step.proceed(first, command, RolloutStage::undo).await {
            Ok(stage) => {
                let mut settled = self.complete(step, stage).await?;
                let outputs = settled.remove(&step.change.address).unwrap_or_default();
                let left = leaving(BTreeMap::new()).await;
                left.unwrap_or_else(|error| tracing::warn!(app = %self.app, %error, "the release is complete, and copies of the former version have not left yet"));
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
            let has_served = processes.is_empty() || replaced.is_some_and(|replaced| processes.iter().any(|process| state.process(process).is_some_and(|process| process.serves(replaced))));
            return Ok(if has_served { Next::Complete(stage) } else { Next::Undone { reason: "a newer release replaced it before a copy of it served".to_owned() } });
        }
        let rollback = self.claimed.rollback_to(versions.stable).await;
        let is_changed = |recorded: &Rollback| mem::discriminant(recorded) != mem::discriminant(&rollback);
        if stage.rollout.as_ref().and_then(Rollout::rollback).is_some_and(is_changed) {
            return Ok(Next::Stage(stage.with_rollback(rollback)));
        }
        let is_leaving = state.open(&Address::from(self.app).child(Segment::Release)).is_some_and(|open| open.action == Action::Remove);
        let Converged { workloads, waiting: awaited, failures } = match stage.rollout {
            None if !is_leaving => self.convergence(&processes, &stage.placed).compare().await?,
            None | Some(_) => self.handing_over(self.convergence(&processes, &stage.placed).converge()).await?,
        };
        DeploymentError::all(failures)?;
        let waiting = (!awaited.is_empty()).then(|| awaited.iter().format_with("; ", |(process, waiting), out| out(&format_args!("{process} {waiting}"))).to_string());
        let holding = awaited.values().filter(|waiting| waiting.part == Part::Present).map(|waiting| waiting.awaited).collect::<BTreeSet<_>>();
        let until = holding.first().map_or(Until::After(LOOK), |awaited| awaited.until());
        if holding.contains(&copies::Awaited::Holder) {
            return Ok(Next::Wait { stage, until, reason: waiting.unwrap_or_default() });
        }
        let stage = RolloutStage { placed: BTreeMap::new(), ..stage };
        if is_leaving {
            let mut serving = workloads.iter().filter(|(_, workload)| workload.serving().total() > 0);
            return Ok(match serving.next() {
                Some((process, _)) => Next::Wait { stage, until, reason: waiting.unwrap_or_else(|| format!("a copy of {process} still serves")) },
                None => Next::Complete(stage),
            });
        }
        let next = match &stage.rollout {
            None => match Rollout::begin(&stage.strategy, rollback, workloads.values()) {
                Some(rollout) => rollout::Next::Stage(rollout),
                None => return self.settle(stage).await,
            },
            Some(rollout) => {
                let split = rollout.split();
                let updated = workloads.iter().filter(|(_, workload)| workload.outlook(split).copies.candidate > 0).map(|(process, _)| process.clone()).collect::<Vec<_>>();
                let comparing = rollout.since().map(async |since| self.claimed.verdict(&updated, &versions, since, split.share(workloads.values()), &stage.strategy).await);
                let verdict = OptionFuture::from(comparing).await;
                let hold = holding.last().map(|awaited| if *awaited == copies::Awaited::Time { Hold::Starting } else { Hold::Obstructed });
                rollout.clone().with_rollback(rollback).next(&stage.strategy, workloads.values(), hold, verdict, Timestamp::now())
            }
        };
        let (rollout, until) = match next {
            rollout::Next::Stage(rollout) => return Ok(Next::Stage(RolloutStage { rollout: Some(rollout), ..stage })),
            rollout::Next::Wait { stage, until: rollout::Until::Change } => (stage, until),
            rollout::Next::Wait { stage, until: rollout::Until::Time(left) } => (stage, Until::After(left.min(LOOK))),
            rollout::Next::Wait { stage, until: rollout::Until::Person } => (stage, Until::Action),
            rollout::Next::Complete => return Ok(Next::Complete(stage)),
            rollout::Next::Undone(cause) => return Ok(Next::Undone { reason: cause.to_string() }),
        };
        Ok(Next::Wait { reason: waiting.unwrap_or_else(|| rollout.to_string()), stage: RolloutStage { rollout: Some(rollout), ..stage }, until })
    }

    // --- [COPIES]

    const fn convergence<'step>(&'step self, processes: &'step BTreeSet<ProcessReference>, placed: &'step BTreeMap<Address, Placed>) -> Convergence<'step, P> {
        Convergence { platform: self.platform, processes, placed: Some(placed), .. }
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
        let unstarted = waiting.iter().filter(|(_, waiting)| (waiting.part, waiting.awaited) == (Part::Former, copies::Awaited::Repair));
        DeploymentError::all(failures.into_iter().chain(unstarted.map(|(process, waiting)| waiting.reason.clone().at(Address::from(process)))))?;
        let is_moving = |waiting: &copies::Waiting| waiting.part != Part::Former && matches!(waiting.awaited, copies::Awaited::Holder | copies::Awaited::Time | copies::Awaited::Answer);
        Ok(match waiting.iter().filter(|(_, waiting)| is_moving(waiting)).min_by_key(|(_, waiting)| waiting.awaited) {
            Some((process, waiting)) => Next::Wait { stage, until: waiting.awaited.until(), reason: format!("{process} {waiting}") },
            None => Next::Complete(stage),
        })
    }

    async fn leave(&self, processes: &BTreeSet<ProcessReference>, placed: &BTreeMap<Address, Placed>) -> Result<(), DeploymentError> {
        let (end, recorded, owners) = (Instant::now() + HANDOVER, BTreeMap::new(), processes.iter().map(Address::from).collect::<BTreeSet<_>>());
        let mut placed = placed;
        loop {
            let waiting = self.handing_over(self.convergence(processes, placed).settle()).await?.waiting()?;
            let state = self.claimed.claim.current().await?;
            let is_placed = placed.iter().all(|(process, former)| state.replicas.get(process).is_none_or(|replicas| replicas.places == former.places));
            placed = if is_placed { &recorded } else { placed };
            let held = waiting.iter().find(|(_, waiting)| matches!(waiting.awaited, copies::Awaited::Holder | copies::Awaited::Removal | copies::Awaited::Answer));
            let held = held.map(|(process, waiting)| (waiting.awaited == copies::Awaited::Holder, format!("{process} {waiting}")));
            let is_former = |process: &Address, replicas: &Replicas, member: &Member| owners.contains(process) && !replicas.places.is_empty() && replicas.is_former(member, None);
            let reasons = waiting.iter().format_with("", |(process, waiting), text| text(&format_args!(", as {process} {waiting}"))).to_string();
            match held.or_else(|| state.left_copies(is_former).next().map(|left| (true, format!("{left}{reasons}")))) {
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

    async fn complete(&self, step: &Step<'_, Infrastructure, DeploymentError>, stage: RolloutStage) -> Result<BTreeMap<Address, Outputs<Infrastructure>>, DeploymentError> {
        let RolloutStage { running, parts, .. } = stage;
        let (contents, state, now) = (step.change.work_of::<Contents>(), self.claimed.state(), Timestamp::now());
        let registrations = step.request.secrets_of::<Contents>().cloned().unwrap_or_default().into_iter().map(|(process, registration)| {
            let former = state.secrets::<Process>(&process).and_then(Option::as_ref);
            let activated = Registration { registered: now, ..registration }.continued(former);
            (process, activated)
        });
        let registrations = registrations.collect::<BTreeMap<_, _>>();
        let settled = parts.into_iter().map(|(process, request)| {
            let is_copied = process.kind() == Kind::Process && request.action != Action::Remove;
            let outputs = if is_copied { Outputs::confidential::<Process>(None, registrations.get(&process).cloned()) } else { Outputs::default() };
            (process, (Some(request), outputs))
        });
        let outputs = contents.map_or_default(|_| Outputs::of::<Contents>(Running { last_runs: state.runs_of(&self.app.into()), ..running }));
        let settled = settled.chain([(step.change.address.clone(), (None, outputs))]).collect::<BTreeMap<_, _>>();
        let declared = contents.into_iter().flat_map(|contents| contents.app.processes()).map(|(process, _)| process).collect::<BTreeSet<_>>();
        let is_dropped = |address: &Address, record: &Record<Infrastructure>| {
            let is_own = matches!(address.segments(), [Segment::App(app), Segment::Process(process)] if app == self.app.name() && !declared.contains(process));
            is_own && matches!(record.outputs_of::<Process>(), Some(None))
        };
        let completing = self.claimed.claim.update(|state| {
            for (address, (request, outputs)) in &settled {
                let mut record = state.record(address).cloned().unwrap_or_default();
                record.latest = request.clone().or(record.latest);
                record.complete(outputs.clone());
                state.settle(address, record);
            }
            for (process, registration) in &registrations {
                if let Some(work::Secrets::Process(held)) = state.records.get_mut(process).and_then(Record::outputs_mut).map(|outputs| &mut outputs.secrets) {
                    *held = Some(registration.clone());
                }
            }
            state.records.retain(|address, record| !is_dropped(address, record));
        });
        completing.await?;
        Ok(settled.into_iter().map(|(address, (_, outputs))| (address, outputs)).collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [VERSIONS]

impl Snapshot {
    fn processes_of(&self, app: &Id<{ Kind::App }>) -> BTreeSet<ProcessReference> {
        let (_, versions) = self.versions(app);
        let declared = versions.both().into_iter().flatten().flat_map(|version| version.contents.app.processes()).filter(|(_, process)| !process.run.is_task());
        let declared = declared.map(|(name, _)| ProcessReference { app: app.clone(), process: name.clone() }).collect::<BTreeSet<_>>();
        let recorded = self.processes().map(|(process, _)| process).filter(|process| process.app == *app);
        declared.into_iter().chain(recorded).collect()
    }

    pub(super) fn copy_statuses(&self, includes: impl Fn(&Id<{ Kind::App }>, Service) -> bool) -> BTreeMap<ComputeTarget, Vec<CopyStatus>> {
        grouped(self.processes().flat_map(|(reference, _)| {
            let read = self.process(&reference).into_iter().flat_map(|process| {
                let copies = process.copies.values().filter(|copy| includes(&reference.app, copy.member.service)).map(|copy| {
                    let (member, address) = (copy.member, &process.address);
                    let (port, published) = member.ports.iter().next().map(|(port, published)| (*port, *published)).unzip();
                    let status = CopyStatus {
                        address: member.copies.number.map_or_else(|| address.clone(), |number| address.child(Segment::Replica(number))),
                        id: member.container(copy.name).to_owned(),
                        release: copy.release(),
                        image: process.releases[copy.version].and_then(|release| release.images.get(&member.on)).cloned(),
                        port,
                        endpoint: published.map(|published: NonZero<u16>| (Ipv4Addr::LOCALHOST, published.get()).into()),
                        service: member.service,
                        wanted: member.copies.wanted,
                        ready: member.serving(),
                        moved: !process.replicas.places.is_empty() && process.replicas.is_former(member, None),
                        obstacle: None,
                        pods: Vec::new(),
                    };
                    (member.on.clone(), [status])
                });
                copies.collect_vec()
            });
            read.collect_vec()
        }))
    }

    fn unfinished(&self, app: &Id<{ Kind::App }>, release: Uuid, is_led: bool) -> Option<Unfinished> {
        let address = Address::from(app).child(Segment::Release);
        let own = self.record(&address).into_iter().flat_map(Record::requests).filter(|request| request.release == Some(release)).last();
        let Some(request) = own else { return Some(Unfinished::Failed(refused(&address, "gave way to a newer release of the app"))) };
        match (request.is_open(), request.receipt_of::<Contents>()) {
            (true, Some(stage)) => {
                let rollout = OpenRollout::new(request, stage);
                let stranded = rollout.stranded().filter(|_| !is_led).map(|reason| Unfinished::Failed(DeploymentError::reported(FailureClass::Unavailable, Pending::Awaiting(reason.to_owned()))));
                Some(stranded.unwrap_or_else(|| Unfinished::Rolling(Box::new(rollout))))
            }
            (true, None) => Some(Unfinished::Failed(refused(&address, "has not begun. Run `apply` to go on with it"))),
            (false, _) => request.rejection().map(|reason| Unfinished::Failed(refused(&address, format!("went back to the former version: {reason}")))),
        }
    }
}

// --- [COMPARISON]

impl Operator<'_> {
    async fn verdict(
        &self,
        processes: &[ProcessReference],
        versions: &Versions<Option<ReleaseVersion<'_>>>,
        since: Timestamp,
        weight: Option<Weight>,
        strategy: &Strategy<quantities::Duration>,
    ) -> Verdict {
        let limits = strategy.bake.as_ref().map_or_default(|bake| *bake.limits());
        let unread = limits.compare([]);
        let share = weight.and_then(|weight| Share::try_from(f64::from(weight)).ok());
        let Some((candidate, share)) = versions.candidate.zip(share).filter(|_| matches!(unread, Verdict::Inconclusive(_))) else { return unread };
        let releases = Compared { stable: versions.stable.map(|version| version.release), candidate: candidate.release, share, since, looked: None };
        self.compare(processes, &releases, &limits).await.unwrap_or_else(|error| {
            tracing::warn!(release = %candidate.release, %error, "could not compare the releases");
            unread
        })
    }
}

impl Claimed<'_> {
    async fn rollback_to(&self, stable: Option<ReleaseVersion<'_>>) -> Rollback {
        let state = self.state();
        let schemas = stable.into_iter().flat_map(|version| &version.contents.schemas).filter(|(owner, digest)| applied(&state, owner) != Some(digest.as_str()));
        let asking = schemas.map(async |(owner, digest)| {
            let answer = async {
                let versions = BTreeSet::from([digest.clone()]);
                let Some((instance, database)) = state.services.home(owner) else {
                    let operator = Operator::clone(self).with_secrets(Secrets::application(self, self.run, self.host).await?);
                    let bound = ExternalRequest::declared(&operator.view).find(|bound| bound.address == *owner).ok_or_else(|| refused(owner, "stands on no server and is bound to no endpoint"))?;
                    return bound.resolve(&operator, &Unstarted)?.compatibility(&versions).await;
                };
                let asking = async |server: Administration<'_>| Ok::<_, DeploymentError>(server.schema_compatibility(database, &versions).await?);
                self.administer(self.claim.into(), instance, asking).await
            };
            match Box::pin(answer).await.map(|mut answers| answers.remove(digest)) {
                Ok(Some(Compatibility::Compatible { .. })) => None,
                Ok(Some(Compatibility::Incompatible(obstacles))) => Some(format!("it does not work with {owner} any more: {}", obstacles.iter().format(", "))),
                Ok(Some(Compatibility::Unrecorded) | None) => Some(format!("nobody recorded what it uses in {owner}")),
                Err(error) => Some(format!("{owner} could not say whether it still works with it: {error}")),
            }
        });
        NEVec::try_from_vec(join_all(asking).await.into_iter().flatten().collect()).map_or(Rollback::Possible, Rollback::Blocked)
    }
}

// --- [LOOKS]

impl Fleet<'_> {
    async fn advance(&self, app: &Id<{ Kind::App }>) -> Result<(), DeploymentError> {
        let owner = Address::from(app);
        let advancing = self.claimed(Scope::write([&owner]), format!("release {app}"), async |claimed| {
            let address = owner.child(Segment::Release);
            let Some(change) = claimed.state().open(&address).map(|open| open.resumed(address)) else { return Ok(()) };
            let takeover = Takeover { claimed: *claimed, platform: self, app };
            Executor { claimed: claimed.context(), patience: Some(Duration::ZERO), .. }.perform(change, async |step| takeover.resume(step).await).await.map(drop)
        });
        match Box::pin(advancing).await {
            Err(error) if matches!(error.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected { .. }, .. })) => {
                tracing::warn!(%app, %error, "a release went back to its former version");
                Ok(())
            }
            advanced => advanced,
        }
    }
}

impl Operator<'_> {
    pub(crate) async fn advance_rollouts(&self, includes: impl Fn(&Id<{ Kind::App }>) -> bool) -> Result<(), DeploymentError> {
        let state = self.state().await?;
        let rolling = state.rolling_apps().filter(&includes).collect::<BTreeSet<_>>();
        let unsettled = self.unsettled_copies(&state)?.into_iter().filter(|process| includes(&process.app)).collect::<BTreeSet<_>>();
        let apps = rolling.iter().chain(unsettled.iter().map(|process| &process.app)).map(Address::from).collect::<BTreeSet<_>>();
        let looking = async |fleet: &Fleet<'_>| {
            let advanced = join_all(rolling.iter().map(async |app| fleet.advance(app).await)).await;
            let settled = fleet.settle(&unsettled).await.and_then(Converged::waiting).map(drop);
            let failed = advanced.into_iter().chain([settled, fleet.sweep(&apps).await]).filter_map(Result::err);
            DeploymentError::all(failed.filter(|error| !error.is_claimed() && error.awaited().is_none()))
        };
        let looked = OptionFuture::from((!apps.is_empty()).then(|| Box::pin(self.fleet(&state, Selection::Apps(&apps), looking)))).await;
        let concluded = OptionFuture::from(state.releases.rolling().next().map(|_| self.conclude_releases())).await;
        both(looked.unwrap_or(Ok(())), concluded.unwrap_or(Ok(()))).map(drop)
    }

    async fn conclude_releases(&self) -> Result<(), DeploymentError> {
        let concluding = self.state().await?.rolled_out().into_iter().map(async |covered| {
            let committing = async |claimed: &Claimed<'_>| {
                let committing = claimed.claim.try_update(|state| {
                    let is_over = state.rolled_out().contains(&covered);
                    is_over.then(|| state.commit_release(&covered)).transpose()
                });
                committing.await.map(drop).map_err(DeploymentError::from)
            };
            self.claimed(Scope::write(&covered), "conclude the release", committing).await
        });
        DeploymentError::all(join_all(concluding).await.into_iter().filter_map(Result::err).filter(|error| !error.is_claimed() && error.awaited().is_none()))
    }

    async fn is_led(&self) -> bool {
        let asking = self.run.bounded(async || Ok::<_, DeploymentError>(self.document.state.is_some() && installed(&self.partition().await?).await?));
        asking.await.unwrap_or_else(|error| {
            tracing::warn!(%error, "could not ask whether a controller goes on with the release");
            false
        })
    }

    async fn attend(&self, apps: &BTreeSet<Id<{ Kind::App }>>, is_led: bool) -> Result<Snapshot, DeploymentError> {
        loop {
            let state = self.state().await?;
            let goes_on = |request: &Request<Infrastructure>, stage: &RolloutStage| {
                let rollout = OpenRollout::new(request, stage);
                request.withdrawal().is_some() || !rollout.is_paused() && (is_led || rollout.stranded().is_none())
            };
            let open = state.rollouts().filter(|(app, request, stage)| apps.contains(app) && goes_on(request, stage)).map(|(app, ..)| app).collect::<BTreeSet<_>>();
            if open.is_empty() {
                break Ok(state);
            }
            match Box::pin(self.advance_rollouts(|app| open.contains(app))).await {
                Err(error) if error.class().is_transient() => tracing::warn!(%error, "could not look how far the release is"),
                advanced => advanced?,
            }
            self.run.pause(LOOK).await?;
        }
    }

    pub(super) async fn follow_rollouts(&self, mut outcome: Outcome) -> Outcome {
        let apps = outcome.rolling().filter_map(|(address, _)| Id::try_from(&address.parent()?).ok()).collect::<BTreeSet<Id<{ Kind::App }>>>();
        if let Some(release) = outcome.release.as_ref().map(|release| release.revision.id).filter(|_| !apps.is_empty()) {
            let is_led = self.is_led().await;
            let attended = self.attend(&apps, is_led).await;
            for (app, state) in apps.iter().cartesian_product(attended.iter()) {
                let address = Address::from(app).child(Segment::Release);
                if let Some(unfinished) = state.unfinished(app, release, is_led) {
                    outcome.unfinished.insert(address, unfinished);
                    continue;
                }
                outcome.unfinished.remove(&address);
                outcome.released.insert(app.name().clone());
                for (on, copies) in state.copy_statuses(|known, service| known == app && service == Service::Serving) {
                    if let Some(machine) = on.try_as_machine_ref().and_then(|on| outcome.machines.get_mut(on.name())) {
                        machine.processes.extend(copies);
                    }
                }
            }
            outcome.failures.extend(attended.err());
        }
        let ended = self.advance_rollouts(|app| outcome.removed.contains(app.name())).await;
        ended.unwrap_or_else(|error| tracing::warn!(%error, "copies of an app that was removed can run until the next `apply`"));
        outcome
    }
}

// --- [ANSWERS]

impl Operator<'_> {
    pub(crate) async fn release_status(&self, apps: &BTreeSet<Id<{ Kind::App }>>) -> Result<Status, DeploymentError> {
        let reading = async || {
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
                let watched = open.and_then(|(_, RolloutStage { rollout, strategy, .. })| Some((rollout.as_ref()?.since()?, strategy)));
                let serves = |process: &ProcessReference| versions.candidate.is_some_and(|candidate| state.process(process).is_some_and(|process| process.serves(candidate.release)));
                let updated = state.processes_of(&app).into_iter().filter(serves).collect::<Vec<_>>();
                let verdict = OptionFuture::from(watched.map(async |(since, strategy)| self.verdict(&updated, &versions, since, weight, strategy).await)).await;
                let (release, rollout) = (versions.stable.map(|version| version.release), open.map(|(request, stage)| OpenRollout::new(request, stage)));
                let short = unmet.iter().filter(|(process, _)| Address::from(&app).contains(process)).map(|(process, unmet)| (process.clone(), unmet.clone()));
                let returned = record.latest.as_ref().and_then(Returned::read);
                let status = AppStatus { release, rollout, returned, verdict, unmet: short.collect() };
                (app.name().clone(), status)
            });
            let apps = join_all(reading).await.into_iter().collect();
            let reading = state.copy_statuses(|app, _| is_chosen(app)).into_iter().map(async |(on, copies)| {
                let versions = on.try_as_cluster_ref().map(async |cluster| Ok::<_, DeploymentError>(self.namespace(cluster, &state).await?.versions().await?));
                match OptionFuture::from(versions).await {
                    Some(Ok(known)) => ((on, copies.into_iter().map(|copy| copy.observed(&known)).collect()), None),
                    Some(Err(error)) => ((on.clone(), copies), Some((on, error))),
                    None => ((on, copies), None),
                }
            });
            let (places, unread): (BTreeMap<_, _>, Vec<_>) = join_all(reading).await.into_iter().unzip();
            Ok::<_, DeploymentError>(Status { environment: self.name().clone(), apps, places, unread: unread.into_iter().flatten().collect() })
        };
        self.run.bounded(reading).await
    }

    // --- [DECISIONS]

    pub(crate) async fn continue_release(&self, app: &Id<{ Kind::App }>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let promoting = self.decide(app, async |claimed, address| {
            let promoted = |stage: RolloutStage| {
                let rollout = stage.rollout.and_then(Rollout::promote).ok_or(Fault::Irreversible)?;
                Ok::<_, Fault>(RolloutStage { rollout: Some(rollout), ..stage })
            };
            let promoted = claimed.claim.record(address, |record| record.revise(promoted)).await?;
            promoted.map_err(|fault| match fault {
                Fault::Irreversible => refused(address, "has no step to pass. It goes back to its former version, has not begun, or takes over as a whole already"),
                fault => refused(address, fault.to_string()),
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
                (fault, _) => refused(address, fault.to_string()),
            })
        });
        aborting.await
    }

    async fn decide(&self, app: &Id<{ Kind::App }>, decision: impl AsyncFnOnce(&Claimed<'_>, &Address) -> Result<(), DeploymentError>) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let (owner, apps) = (Address::from(app), BTreeSet::from([app.clone()]));
        let address = owner.child(Segment::Release);
        self.claimed(Scope::write([&owner]), format_args!("release {app}"), async |claimed| {
            let is_open = claimed.state().rolling_apps().contains(app);
            is_open.ok_or_else(|| refused(&address, "has no version that takes over from another"))?;
            decision(claimed, &address).await
        })
        .await?;
        let is_led = self.is_led().await;
        if !is_led {
            self.attend(&apps, is_led).await?;
        }
        let status = self.release_status(&apps).await?;
        let stranded = status.apps.values().filter(|_| !is_led).find_map(|app| app.rollout.as_ref()?.stranded()).map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason).at(address));
        Ok((status, stranded))
    }
}
