use core::fmt;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Digest;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::app::process::AppProcess;
use zirbana::errors::grouped;
use zirbana::names::Name;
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
use zirbana_rollouts::rollout::{self, Hold, Rollout, Share, Verdict};
use zirbana_state::Scope;

use super::fleet::{Fleet, Selection};
use super::{Outcome, Unfinished};
use crate::accounts::Secrets;
use crate::application::Platform;
use crate::application::copies::{self, Converged, Convergence, Part};
use crate::changes::execution::Executor;
use crate::definition::values::Unstarted;
use crate::errors::failure::report;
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

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[report]
pub struct Status {
    pub environment: Name,
    pub apps: BTreeMap<Name, AppStatus>,
    pub places: BTreeMap<ComputeTarget, Vec<CopyStatus>>,
    pub unread: BTreeMap<ComputeTarget, DeploymentError> = BTreeMap::new(),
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

#[report]
pub struct CopyStatus {
    pub address: Address,
    pub id: String,
    pub release: Uuid,
    #[schemars(with = "Option<String>")]
    pub image: Option<Digest> = None,
    pub port: Option<NonZero<u16>> = None,
    #[schemars(with = "Option<String>")]
    pub endpoint: Option<SocketAddr> = None,
    #[serde(flatten)]
    pub service: Service,
    pub wanted: usize,
    pub ready: usize,
    pub moved: bool,
    pub obstacle: Option<String> = None,
    pub pods: Vec<PodStatus> = Vec::new(),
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
        pods.iter().try_for_each(|PodStatus { name, node, progress, .. }| match node {
            Some(node) => write!(out, "\n      {name} on node {node}: {progress}"),
            None => write!(out, "\n      {name} without a node: {progress}"),
        })
    }
}

#[report]
pub struct AppStatus {
    pub release: Option<Uuid> = None,
    pub rollout: Option<OpenRollout> = None,
    pub returned: Option<Returned> = None,
    pub verdict: Option<Verdict> = None,
    pub unmet: BTreeMap<Address, UnmetDemand> = BTreeMap::new(),
}

#[report(Clone, PartialEq)]
pub struct OpenRollout {
    pub release: Uuid,
    pub stage: Rollout,
    pub obstacles: Vec<String> = Vec::new(),
    pub waiting: Option<Waiting> = None,
}

impl OpenRollout {
    pub(crate) fn new(request: &Request<Infrastructure>, RolloutStage { rollout, obstacles, .. }: &RolloutStage) -> Self {
        Self { release: release_id(request), stage: rollout.clone(), obstacles: obstacles.clone(), waiting: request.waiting() }
    }

    pub const fn is_paused(&self) -> bool { self.stage.pause().is_some() }

    fn stranded(&self) -> Option<&str> { self.waiting.as_ref().filter(|waiting| waiting.awaited == Awaited::NextRun).map(|waiting| waiting.reason.as_str()) }
}

impl fmt::Display for OpenRollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { release, stage, waiting, .. } = self;
        write!(out, "release {release} {stage}")?;
        let is_told = |waiting: &&Waiting| stage.to_string() == waiting.reason;
        waiting.iter().filter(|waiting| !is_told(waiting)).try_for_each(|waiting| write!(out, ", and waits since {}: {}", waiting.since, waiting.reason))
    }
}

#[report(Clone, PartialEq, Eq, derive_more::Display)]
#[display("release {release} went back at {at}: {reason}")]
pub struct Returned {
    pub release: Uuid,
    #[schemars(with = "String")]
    pub at: Timestamp,
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
#[error("waits for a person: {0}")]
pub(super) struct Paused(pub OpenRollout);

impl Classified for Paused {
    fn class(&self) -> FailureClass { FailureClass::Paused }
    fn next(&self, environment: Option<&Name>) -> Option<SuggestedCall> { Some(SuggestedCall::ReleaseStatus(environment?.clone().into())) }
}

// --- [EXECUTION]

pub(crate) enum Decision {
    Continue,
    Abort(String),
}

pub(crate) struct Takeover<'run, P> {
    pub claimed: Claimed<'run>,
    pub platform: &'run P,
    pub app: &'run Id<{ Kind::App }>,
}

impl<P: Platform> Takeover<'_, P> {
    pub(crate) async fn proceed(&self, first: RolloutStage, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let ingress = Address::from(self.app).child(Segment::Ingress);
        let command = async |step: &mut Step<'_, Infrastructure>, stage: RolloutStage| {
            let shared = |stage: &RolloutStage| (stage.rollout.since().is_some(), stage.rollout.split());
            let (former, has_begun, is_gradual) = (shared(&stage), stage.rollout != Rollout::Beginning, stage.strategy.is_gradual());
            let next = self.look(stage).await?;
            let has_shifted = has_begun && (former.0 || matches!(&next, Next::Stage(next) if shared(next) != former));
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
        match step.proceed(first, command).await {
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

    pub(crate) async fn resume(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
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
        let obstacles = self.claimed.return_obstacles(versions.stable).await;
        if stage.obstacles.is_empty() != obstacles.is_empty() {
            return Ok(Next::Stage(RolloutStage { obstacles, ..stage }));
        }
        let is_leaving = state.open(&Address::from(self.app).child(Segment::Release)).is_some_and(|open| open.action == Action::Remove);
        let Converged { workloads, waiting: awaited, failures } = match stage.rollout {
            Rollout::Beginning if !is_leaving => self.convergence(&processes, &stage.placed).compare().await?,
            Rollout::Beginning | Rollout::Advancing { .. } | Rollout::Returning(_) => self.handing_over(self.convergence(&processes, &stage.placed).converge()).await?,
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
        let split = stage.rollout.split();
        let updated = workloads.iter().filter(|(_, workload)| workload.outlook(split).copies.candidate > 0).map(|(process, _)| process.clone()).collect::<Vec<_>>();
        let verdict = self.claimed.verdict(&updated, &versions, &stage, split.share(workloads.values())).await;
        let hold = holding.last().map(|awaited| if *awaited == copies::Awaited::Time { Hold::Starting } else { Hold::Obstructed });
        let (rollout, until) = match stage.rollout.clone().next(&stage.strategy, workloads.values(), &obstacles, hold, verdict, Timestamp::now()) {
            rollout::Next::Stage(rollout) => return Ok(Next::Stage(RolloutStage { rollout, obstacles, ..stage })),
            rollout::Next::Wait { stage, until: rollout::Until::Change } => (stage, until),
            rollout::Next::Wait { stage, until: rollout::Until::Time(left) } => (stage, Until::After(left.min(LOOK))),
            rollout::Next::Wait { stage, until: rollout::Until::Person } => (stage, Until::Action),
            rollout::Next::Complete if stage.rollout == Rollout::Beginning => return self.settle(&processes, stage).await,
            rollout::Next::Complete => return Ok(Next::Complete(stage)),
            rollout::Next::Undone(cause) => return Ok(Next::Undone { reason: cause.to_string() }),
        };
        Ok(Next::Wait { reason: waiting.unwrap_or_else(|| rollout.to_string()), stage: RolloutStage { rollout, obstacles, ..stage }, until })
    }

    const fn convergence<'step>(&'step self, processes: &'step BTreeSet<ProcessReference>, placed: &'step BTreeMap<Address, Placed>) -> Convergence<'step, P> {
        Convergence { platform: self.platform, processes, placed: Some(placed), .. }
    }

    async fn handing_over<T>(&self, converging: impl Future<Output = Result<T, DeploymentError>>) -> Result<T, DeploymentError> {
        let before = self.claimed.claim.current().await?;
        let converged = converging.await?;
        Box::pin(self.claimed.hand_over(self.platform, &before, &self.app.into())).await;
        Ok(converged)
    }

    async fn settle(&self, processes: &BTreeSet<ProcessReference>, stage: RolloutStage) -> Result<Next<RolloutStage, RolloutStage>, DeploymentError> {
        let Converged { waiting, failures, .. } = self.handing_over(self.convergence(processes, &BTreeMap::new()).converge()).await?;
        let unstarted = waiting.iter().filter(|(_, waiting)| (waiting.part, waiting.awaited) == (Part::Former, copies::Awaited::Repair));
        DeploymentError::all(failures.into_iter().chain(unstarted.map(|(process, waiting)| waiting.reason.clone().at(Address::from(process)))))?;
        let is_moving = |waiting: &copies::Waiting| waiting.part != Part::Former && matches!(waiting.awaited, copies::Awaited::Holder | copies::Awaited::Time | copies::Awaited::Answer);
        Ok(match waiting.iter().filter(|(_, waiting)| is_moving(waiting)).min_by_key(|(_, waiting)| waiting.awaited) {
            Some((process, waiting)) => Next::Wait { stage, until: waiting.awaited.until(), reason: format!("{process} {waiting}") },
            None => Next::Complete(stage),
        })
    }

    async fn leave(&self, processes: &BTreeSet<ProcessReference>, mut placed: &BTreeMap<Address, Placed>) -> Result<(), DeploymentError> {
        const HANDOVER: Duration = Duration::from_secs(30);
        let (end, owners) = (Instant::now() + HANDOVER, processes.iter().map(Address::from).collect::<BTreeSet<_>>());
        loop {
            let waiting = self.handing_over(self.convergence(processes, placed).settle()).await?.waiting()?;
            let state = self.claimed.claim.current().await?;
            let is_placed = placed.iter().all(|(process, former)| state.replicas.get(process).is_none_or(|replicas| replicas.places == former.places));
            placed = if is_placed { const { &BTreeMap::new() } } else { placed };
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

    async fn complete(&self, step: &Step<'_, Infrastructure>, RolloutStage { running, parts, .. }: RolloutStage) -> Result<BTreeMap<Address, Outputs<Infrastructure>>, DeploymentError> {
        let (contents, state, now) = (step.change.work_of::<Contents>(), self.claimed.state(), Timestamp::now());
        let registrations = step.request.secrets_of::<Contents>().into_iter().flatten().map(|(process, registration)| {
            let former = state.secrets::<Process>(process).and_then(Option::as_ref);
            (process.clone(), Registration { registered: now, ..registration.clone() }.continued(former))
        });
        let registrations = registrations.collect::<BTreeMap<_, _>>();
        let settled = parts.into_iter().map(|(process, request)| {
            let is_copied = process.kind() == Kind::Process && request.action != Action::Remove;
            let outputs = if is_copied { Outputs::confidential::<Process>(None, registrations.get(&process).cloned()) } else { Outputs::default() };
            (process, (Some(request), outputs))
        });
        let outputs = contents.map_or_default(|_| Outputs::of::<Contents>(Running { last_runs: state.runs_of(&self.app.into()), ..running }));
        let settled = settled.chain([(step.change.address.clone(), (None, outputs))]).collect::<BTreeMap<_, _>>();
        let is_dropped = |address: &Address, record: &Record<Infrastructure>| {
            let is_gone = |process: &Name| contents.is_none_or(|contents| contents.app.process(process).is_none());
            let is_own = matches!(address.segments(), [Segment::App(app), Segment::Process(process)] if app == self.app.name() && is_gone(process));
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
    pub(super) fn copy_statuses(&self, includes: impl Fn(&Id<{ Kind::App }>, Service) -> bool) -> BTreeMap<ComputeTarget, Vec<CopyStatus>> {
        grouped(self.processes().flat_map(|(reference, _)| {
            let Some(process) = self.process(&reference) else { return Vec::new() };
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
                    ..
                };
                (member.on.clone(), [status])
            });
            copies.collect_vec()
        }))
    }

    fn processes_of(&self, app: &Id<{ Kind::App }>) -> BTreeSet<ProcessReference> {
        let (_, versions) = self.versions(app);
        let declared = versions.both().into_iter().flatten().flat_map(|version| version.contents.app.processes()).filter(|process| !process.run.is_task());
        let declared = declared.map(AppProcess::reference).collect::<BTreeSet<_>>();
        let recorded = self.processes().map(|(process, _)| process).filter(|process| process.app == *app);
        declared.into_iter().chain(recorded).collect()
    }
}

// --- [COMPARISON]

impl Operator<'_> {
    async fn verdict(&self, processes: &[ProcessReference], versions: &Versions<Option<ReleaseVersion<'_>>>, stage: &RolloutStage, weight: Option<Weight>) -> Option<Verdict> {
        let since = stage.rollout.since()?;
        let limits = stage.strategy.bake.as_ref().map_or_default(|bake| *bake.limits());
        let unread = limits.compare([]);
        let share = weight.and_then(|weight| Share::try_from(f64::from(weight)).ok());
        let Some((candidate, share)) = versions.candidate.zip(share).filter(|_| matches!(unread, Verdict::Inconclusive(_))) else { return Some(unread) };
        let releases = Compared { stable: versions.stable.map(|version| version.release), candidate: candidate.release, share, since };
        let compared = self.compare(processes, &releases, &limits).await;
        Some(compared.unwrap_or_else(|error| {
            tracing::warn!(release = %candidate.release, %error, "could not compare the releases");
            unread
        }))
    }
}

impl Claimed<'_> {
    async fn return_obstacles(&self, stable: Option<ReleaseVersion<'_>>) -> Vec<String> {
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
        join_all(asking).await.into_iter().flatten().collect()
    }
}

// --- [LOOKS]

impl Operator<'_> {
    pub(crate) async fn advance_rollouts(&self, includes: impl Fn(&Id<{ Kind::App }>) -> bool) -> Result<(), DeploymentError> {
        let has_failed = |error: &DeploymentError| !error.is_held() && error.awaited().is_none();
        let state = self.state().await?;
        let rolling = state.rolling_apps().filter(&includes).collect::<BTreeSet<_>>();
        let unsettled = self.unsettled_copies(&state)?.into_iter().filter(|process| includes(&process.app)).collect::<BTreeSet<_>>();
        let apps = rolling.iter().chain(unsettled.iter().map(|process| &process.app)).map(Address::from).collect::<BTreeSet<_>>();
        let looking = async |fleet: &Fleet<'_>| {
            let advancing = rolling.iter().map(async |app| {
                let owner = Address::from(app);
                let advancing = fleet.claimed(Scope::write([&owner]), format!("release {app}"), async |claimed| {
                    let address = owner.child(Segment::Release);
                    let Some(change) = claimed.state().open(&address).map(|open| open.resumed(address)) else { return Ok(()) };
                    let takeover = Takeover { claimed: *claimed, platform: fleet, app };
                    Executor { claimed: claimed.context(), patience: Some(Duration::ZERO), .. }.perform(change, async |step| takeover.resume(step).await).await.map(drop)
                });
                match Box::pin(advancing).await {
                    Err(error) if matches!(error.find::<ChangeError<Address>>(), Some(ChangeError { fault: Fault::Rejected { .. }, .. })) => {
                        tracing::warn!(%app, %error, "a release went back to its former version");
                        Ok(())
                    }
                    advanced => advanced,
                }
            });
            let advanced = join_all(advancing).await;
            let settled = fleet.settle(&unsettled).await.and_then(Converged::waiting).map(drop);
            let failed = advanced.into_iter().chain([settled, fleet.sweep(&apps).await]).filter_map(Result::err);
            DeploymentError::all(failed.filter(has_failed))
        };
        let looked = OptionFuture::from((!apps.is_empty()).then(|| Box::pin(self.fleet(&state, Selection::Apps(&apps), looking)))).await;
        let concluded = OptionFuture::from(state.releases.rolling().next().map(async |_| {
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
            DeploymentError::all(join_all(concluding).await.into_iter().filter_map(Result::err).filter(has_failed))
        }));
        both(looked.unwrap_or(Ok(())), concluded.await.unwrap_or(Ok(()))).map(drop)
    }

    pub(super) async fn follow_rollouts(&self, mut outcome: Outcome) -> Outcome {
        let apps = outcome.rolling().filter_map(|(address, _)| Id::try_from(&address.parent()?).ok()).collect::<BTreeSet<Id<{ Kind::App }>>>();
        if let Some(release) = outcome.release.as_ref().map(|release| release.revision.id).filter(|_| !apps.is_empty()) {
            let is_led = self.is_led().await;
            let attended = self.attend(&apps, is_led).await;
            for (app, state) in apps.iter().cartesian_product(attended.iter()) {
                let address = Address::from(app).child(Segment::Release);
                let own = state.record(&address).into_iter().flat_map(Record::requests).filter(|request| request.release == Some(release)).last();
                let unfinished = match own {
                    None => Unfinished::Failed(refused(&address, "gave way to a newer release of the app")),
                    Some(request) if request.is_open() => match request.receipt_of::<Contents>().map(|stage| OpenRollout::new(request, stage)) {
                        None => Unfinished::Failed(refused(&address, "has not begun. Run `apply` to go on with it")),
                        Some(rollout) if !is_led && let Some(reason) = rollout.stranded().map(str::to_owned) =>
                            Unfinished::Failed(DeploymentError::reported(FailureClass::Unavailable, Pending::Awaiting(reason))),
                        Some(rollout) => Unfinished::Rolling(Box::new(rollout)),
                    },
                    Some(request) if let Some(reason) = request.rejection() => Unfinished::Failed(refused(&address, format!("went back to the former version: {reason}"))),
                    Some(_) => {
                        outcome.unfinished.remove(&address);
                        outcome.released.insert(app.name().clone());
                        for (on, copies) in state.copy_statuses(|known, service| known == app && service == Service::Serving) {
                            if let Some(machine) = on.try_as_machine_ref().and_then(|on| outcome.machines.get_mut(on.name())) {
                                machine.processes.extend(copies);
                            }
                        }
                        continue;
                    }
                };
                outcome.unfinished.insert(address, unfinished);
            }
            outcome.failures.extend(attended.err());
        }
        let ended = self.advance_rollouts(|app| outcome.removed.contains(app.name())).await;
        ended.unwrap_or_else(|error| tracing::warn!(%error, "copies of an app that was removed can run until the next `apply`"));
        outcome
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
}

impl copies::Awaited {
    fn until(self) -> Until { if self <= Self::Removal { Until::After(LOOK) } else { Until::NextRun } }
}

// --- [ANSWERS]

impl Operator<'_> {
    pub(crate) async fn release_status(&self, apps: &BTreeSet<Id<{ Kind::App }>>) -> Result<Status, DeploymentError> {
        let reading = async || {
            let shared = self.document.state.as_ref().map(async |_| Ok::<_, DeploymentError>(controllers::Fleet::open(self.partition().await?).await?.unmet().await?));
            let (state, unmet) = join(self.state(), OptionFuture::from(shared)).await;
            let (state, unmet) = both(state, unmet.transpose())?;
            let is_chosen = |app: &Id<{ Kind::App }>| apps.is_empty() || apps.contains(app);
            let reading = state.apps().filter(|(app, _)| is_chosen(app)).map(async |(app, record)| {
                let (split, versions) = state.versions(&app);
                let open = record.open().and_then(|request| Some((request, request.receipt_of::<Contents>()?)));
                let weight = if let Split::Both(weight) = split { Some(weight) } else { None };
                let serves = |process: &ProcessReference| versions.candidate.is_some_and(|candidate| state.process(process).is_some_and(|process| process.serves(candidate.release)));
                let updated = state.processes_of(&app).into_iter().filter(serves).collect::<Vec<_>>();
                let verdict = OptionFuture::from(open.map(async |(_, stage)| self.verdict(&updated, &versions, stage, weight).await)).await.flatten();
                let (release, rollout) = (versions.stable.map(|version| version.release), open.map(|(request, stage)| OpenRollout::new(request, stage)));
                let short = unmet.iter().flatten().filter(|(process, _)| Address::from(&app).contains(process)).map(|(process, unmet)| (process.clone(), unmet.clone()));
                let returned = record.latest.as_ref().and_then(|request| Some(Returned { release: release_id(request), at: request.ended()?, reason: request.rejection()?.to_owned() }));
                let status = AppStatus { release, rollout, returned, verdict, unmet: short.collect() };
                (app.name().clone(), status)
            });
            let apps = join_all(reading).await.into_iter().collect();
            let reading = state.copy_statuses(|app, _| is_chosen(app)).into_iter().map(async |(on, copies)| {
                let versions = on.try_as_cluster_ref().map(async |cluster| Ok::<_, DeploymentError>(self.namespace(cluster, &state).await?.versions().await?));
                let observed = |copy: CopyStatus, known: &[versions::Rollout]| match known.iter().find(|rollout| rollout.version.name == copy.id) {
                    Some(versions::Rollout { available, progress, pods, .. }) =>
                        CopyStatus { ready: *available as usize, obstacle: (*progress != versions::Progress::Ready).then(|| progress.to_string()), pods: pods.clone(), ..copy },
                    None => CopyStatus { ready: 0, obstacle: Some("the cluster has nothing of it".to_owned()), ..copy },
                };
                match OptionFuture::from(versions).await {
                    Some(Ok(known)) => ((on, copies.into_iter().map(|copy| observed(copy, &known)).collect()), None),
                    Some(Err(error)) => ((on.clone(), copies), Some((on, error))),
                    None => ((on, copies), None),
                }
            });
            let (places, unread): (BTreeMap<_, _>, Vec<_>) = join_all(reading).await.into_iter().unzip();
            Ok::<_, DeploymentError>(Status { environment: self.name().clone(), apps, places, unread: unread.into_iter().flatten().collect() })
        };
        self.run.bounded(reading).await
    }
}

// --- [DECISIONS]

impl Operator<'_> {
    pub(crate) async fn decide_release(&self, app: &Id<{ Kind::App }>, decision: Decision) -> Result<(Status, Option<DeploymentError>), DeploymentError> {
        let (owner, apps) = (Address::from(app), BTreeSet::from([app.clone()]));
        let address = owner.child(Segment::Release);
        let deciding = async |claimed: &Claimed<'_>| {
            let (state, claim) = (claimed.state(), claimed.claim);
            state.rolling_apps().contains(app).ok_or_else(|| refused(&address, "has no version that takes over from another"))?;
            let (decided, obstacle) = match decision {
                Decision::Continue => {
                    let promoted = |stage: RolloutStage| Ok::<_, Fault>(RolloutStage { rollout: stage.rollout.promote().ok_or(Fault::Irreversible)?, ..stage });
                    let obstacle = "has no step to pass. It goes back to its former version, has not begun, or takes over as a whole already".to_owned();
                    (claim.record(&address, |record| record.revise(promoted)).await?, Some(obstacle))
                }
                Decision::Abort(reason) => {
                    let obstacles = claimed.return_obstacles(state.versions(app).1.stable).await;
                    let obstacle = (!obstacles.is_empty()).then(|| format!("cannot return to its former version: {}", obstacles.iter().format("; ")));
                    let withdrawing = claim.record(&address, |record| {
                        record.revise(|stage: RolloutStage| Ok(RolloutStage { obstacles, ..stage }))?;
                        record.withdraw::<RolloutStage>(reason)
                    });
                    (withdrawing.await?, obstacle)
                }
            };
            decided.map_err(|fault| refused(&address, obstacle.filter(|_| matches!(fault, Fault::Irreversible)).unwrap_or_else(|| fault.to_string())))
        };
        self.claimed(Scope::write([&owner]), format_args!("release {app}"), deciding).await?;
        let is_led = self.is_led().await;
        if !is_led {
            self.attend(&apps, is_led).await?;
        }
        let status = self.release_status(&apps).await?;
        let stranded = status.apps.values().filter(|_| !is_led).find_map(|app| app.rollout.as_ref()?.stranded()).map(|reason| DeploymentError::reported(FailureClass::Unavailable, reason).at(address));
        Ok((status, stranded))
    }
}
