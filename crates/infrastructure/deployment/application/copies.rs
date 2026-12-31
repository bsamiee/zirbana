use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Producer};
use zirbana_docker::DockerError;
use zirbana_firewall::Change;
use zirbana_kubernetes::KubernetesError;
use zirbana_rollouts::copies::Workload;
use zirbana_ssh::SshError;
use zirbana_state::{Scope, StateFailure};

use self::process::{Process, ProcessCopy, Step};
use super::{Platform, Presence, Resumed, Runtime, Supply};
use crate::DeploymentError;
use crate::errors::Unsupplied;
use crate::errors::class::FailureClass;
use crate::host::boxed;
use crate::machines::connections::{Unreached, unreached};
use crate::network::connectivity::callers::Relocation;
use crate::network::ingress::{Entrances, PublishError};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::replicas::{Member, Placed, Replicas, Retry, Service};

// --- [MODULES] -------------------------------------------------------------------------

mod process;
mod visitors;
mod workers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [WAITS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub(crate) enum Part {
    #[display("a copy")]
    Present,
    #[display("a copy of its former version")]
    Former,
    #[display("the successor of a copy with a former volume or address")]
    Successor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Awaited {
    Holder,
    Time,
    Removal,
    Answer,
    Machine,
    Repair,
    Preparation,
    Place,
    Release,
}

#[derive(Debug, derive_more::Display)]
#[display("{reason}")]
pub(crate) struct Waiting {
    pub part: Part,
    pub awaited: Awaited,
    pub reason: DeploymentError,
}

impl Waiting {
    const fn new(awaited: Awaited, reason: DeploymentError) -> Self { Self { part: Part::Present, awaited, reason } }

    fn stated(part: Part, awaited: Awaited, reason: fmt::Arguments<'_>) -> Self { Self { part, awaited, reason: DeploymentError::reported(FailureClass::Unavailable, reason.to_string()) } }

    fn claimed(held: DeploymentError) -> Self { Self::new(Awaited::Holder, held.during("go on")) }

    fn stopping(failure: DeploymentError) -> Self { Self::new(Awaited::Removal, failure.during("end its copies")) }

    fn unprepared(on: &ComputeTarget, missing: &Address) -> Self { Self::stated(Part::Present, Awaited::Preparation, format_args!("waits for {missing}, as {on} starts no copy before that")) }
}

#[derive(Debug, Default)]
pub(crate) struct Converged {
    pub waiting: BTreeMap<ProcessReference, Waiting>,
    pub failures: Vec<DeploymentError>,
    pub workloads: BTreeMap<ProcessReference, Workload<ComputeTarget, String>>,
}

impl Converged {
    pub(crate) fn waiting(self) -> Result<BTreeMap<ProcessReference, Waiting>, DeploymentError> { DeploymentError::all(self.failures).map(|()| self.waiting) }
}

// --- [PROGRESS]

#[derive(PartialEq, Eq)]
enum Subject {
    Process,
    Place(ComputeTarget),
    Copy(String),
}

enum Finding {
    Wait(Subject, Waiting),
    Room(ComputeTarget, Option<usize>),
    Busy(BTreeSet<String>),
    Port(ComputeTarget, NonZero<u16>),
    Claim(DeploymentError),
}

impl Finding {
    fn new(on: Option<&ComputeTarget>, error: DeploymentError) -> Self {
        let error = match on {
            Some(on) if is_silent(&error) && error.find::<Unreached>().is_none() => unreached(on, error),
            _ => error,
        };
        let place = on.map(|on| error.find::<Unreached>().map_or(on, |unreached| &unreached.on).clone());
        let missing = error.find::<Unsupplied>().and_then(|Unsupplied(needs)| needs.keys().find_map(|need| if let Producer::Declared(missing) = need { Some(missing.clone()) } else { None }));
        let waiting = match (error.find(), on, missing) {
            (Some(StateFailure::Held { .. }), ..) => return Self::Wait(Subject::Process, Waiting::claimed(error)),
            (Some(_), ..) => return Self::Claim(error),
            (None, Some(on), Some(missing)) => Waiting::unprepared(on, &missing),
            (None, Some(on), None) if matches!(error.find(), Some(KubernetesError::Pending { .. })) => Waiting::stopping(error.at(Address::from(on))),
            (None, ..) if is_silent(&error) => Waiting::new(Awaited::Answer, error.during("get an answer")),
            (None, ..) => return Self::Wait(Subject::Process, Waiting::new(Awaited::Repair, error)),
        };
        Self::Wait(place.map_or(Subject::Process, Subject::Place), waiting)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Update {
    Rolling,
    Recreate,
}

struct Status {
    is_down: bool = false,
    waits: Vec<(Subject, Waiting)> = Vec::new(),
    fitting: BTreeMap<ComputeTarget, Option<usize>> = BTreeMap::new(),
    busy: Option<BTreeSet<String>> = None,
}

impl Status {
    fn has_ended(&self) -> bool { self.waits.iter().any(|(subject, _)| *subject == Subject::Process) }

    fn at(&self, on: &ComputeTarget) -> impl Iterator<Item = Awaited> {
        self.waits.iter().filter(move |(subject, _)| matches!(subject, Subject::Place(place) if place == on)).map(|(_, waiting)| waiting.awaited)
    }

    fn is_closed(&self, on: &ComputeTarget) -> bool { self.at(on).next().is_some() }

    fn is_silent(&self, on: &ComputeTarget) -> bool { self.at(on).contains(&Awaited::Answer) }

    fn copies(&self) -> impl Iterator<Item = &str> { self.waits.iter().filter_map(|(subject, _)| if let Subject::Copy(name) = subject { Some(name.as_str()) } else { None }) }
}

struct Progress {
    processes: BTreeMap<ProcessReference, Status> = BTreeMap::new(),
    asked: BTreeSet<String> = BTreeSet::new(),
    taken: BTreeMap<ComputeTarget, BTreeSet<NonZero<u16>>> = BTreeMap::new(),
    relocations: BTreeMap<String, Relocation> = BTreeMap::new(),
    update: Option<Update> = None,
}

impl Progress {
    fn new(operator: &Operator<'_>, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<Self, DeploymentError> {
        let restoring = operator.waiting_writers(state)?;
        let is_down = |process: &ProcessReference| state.is_stopped() || restoring.iter().any(|workload| workload.contains(&Address::from(process)));
        Ok(Self { processes: processes.iter().map(|process| (process.clone(), Status { is_down: is_down(process), .. })).collect(), .. })
    }

    fn note(&mut self, findings: impl IntoIterator<Item = (ProcessReference, Finding)>) -> Result<(), DeploymentError> {
        for (process, finding) in findings {
            let status = self.processes.entry(process).or_insert(Status { .. });
            match finding {
                Finding::Wait(subject, Waiting { awaited: Awaited::Repair, reason, .. }) if status.is_down => status.waits.push((subject, Waiting::stopping(reason))),
                Finding::Wait(subject, waiting) => status.waits.push((subject, waiting)),
                Finding::Room(on, room) => _ = status.fitting.insert(on, room),
                Finding::Busy(copies) => status.busy = Some(copies),
                Finding::Port(on, port) => _ = self.taken.entry(on).or_default().insert(port),
                Finding::Claim(error) => return Err(error),
            }
        }
        Ok(())
    }
}

// --- [CONVERGENCE]

#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub(crate) struct Convergence<'run, P> {
    pub platform: &'run P,
    pub processes: &'run BTreeSet<ProcessReference>,
    pub placed: Option<&'run BTreeMap<Address, Placed>> = None,
    pub update: Update = Update::Rolling,
}

impl<P: Platform> Convergence<'_, P> {
    pub(crate) async fn compare(&self) -> Result<Converged, DeploymentError> { self.reconcile(async |copies| boxed(|| copies.examine()).await.and_then(|()| copies.workloads())).await }

    pub(crate) async fn converge(&self) -> Result<Converged, DeploymentError> {
        self.reconcile(async |copies| {
            boxed(|| copies.converge()).await?;
            copies.mark(&copies.read(&copies.claimed.state())).await?;
            copies.workloads()
        })
        .await
    }

    pub(crate) async fn settle(&self) -> Result<Converged, DeploymentError> { self.reconcile(async |copies| boxed(|| copies.settle()).await.map(|()| BTreeMap::new())).await }

    async fn reconcile(
        &self,
        work: impl AsyncFnOnce(&mut Reconciler<'_, P>) -> Result<BTreeMap<ProcessReference, Workload<ComputeTarget, String>>, DeploymentError>,
    ) -> Result<Converged, DeploymentError> {
        let Self { platform, processes, placed, update } = *self;
        let addresses = processes.iter().map(Address::from).chain(placed.into_iter().flat_map(BTreeMap::keys).cloned()).collect::<BTreeSet<_>>();
        if addresses.is_empty() {
            return Ok(Converged::default());
        }
        let scope = Scope::write(addresses.iter().map(Address::operation));
        let working = platform.operator().claimed(scope, format!("run {}", addresses.iter().format(", ")), async |claimed| {
            let placing = claimed.claim.update(|next| {
                for (process, Placed { desired, places }) in placed.into_iter().flatten() {
                    let replicas = next.replicas.entry(process.clone()).or_insert(Replicas { desired: *desired, .. });
                    (replicas.desired, replicas.places) = (*desired, places.clone());
                }
            });
            placing.await?;
            let progress = Progress { update: Some(update), ..Progress::new(claimed, &claimed.state(), processes)? };
            let mut copies = Reconciler { request: self, claimed: *claimed, progress };
            claimed.run.bounded(async || work(&mut copies).await.map(|workloads| copies.concluded(workloads))).await
        });
        match working.await {
            Err(error) if error.is_claimed() => Ok(Converged { waiting: processes.iter().map(|process| (process.clone(), Waiting::claimed(error.clone()))).collect(), ..Converged::default() }),
            worked => worked,
        }
    }
}

struct Reconciler<'run, P> {
    request: &'run Convergence<'run, P>,
    claimed: Claimed<'run>,
    progress: Progress,
}

impl<P: Platform> Reconciler<'_, P> {
    fn read<'state>(&'state self, state: &'state Snapshot) -> Vec<Process<'state>> { self.request.processes.iter().filter_map(|process| Process::read(state, process, &self.progress)).collect() }

    fn open<'state>(&'state self, state: &'state Snapshot) -> Vec<Process<'state>> { self.read(state).into_iter().filter(|process| !process.status.has_ended()).collect() }

    fn workloads(&self) -> Result<BTreeMap<ProcessReference, Workload<ComputeTarget, String>>, DeploymentError> {
        let (state, platform) = (self.claimed.state(), self.request.platform);
        let measured = self.progress.processes.iter().map(|(process, status)| (process.clone(), Status { fitting: status.fitting.clone(), .. })).collect();
        let measured = Progress { processes: measured, .. };
        let processes = self.request.processes.iter().filter_map(|process| Process::read(&state, process, &measured));
        processes.map(|process| Ok((process.reference.clone(), process.measured(platform)?))).collect()
    }

    fn concluded(self, workloads: BTreeMap<ProcessReference, Workload<ComputeTarget, String>>) -> Converged {
        let state = self.claimed.state();
        let gone = self.read(&state).iter().filter(|process| process.status.is_down && process.copies.is_empty()).map(|process| process.reference.clone()).collect::<BTreeSet<_>>();
        let mut unsettled = self.open(&state).iter().map(|process| (process.reference.clone(), process.waits())).collect::<BTreeMap<_, _>>();
        let mut converged = Converged { workloads, ..Converged::default() };
        for (process, Status { waits, .. }) in self.progress.processes.into_iter().filter(|(process, _)| !gone.contains(process)) {
            let (failed, waits): (Vec<_>, Vec<_>) = waits.into_iter().partition(|(subject, waiting)| (subject, waiting.awaited) == (&Subject::Process, Awaited::Repair));
            converged.failures.extend(failed.into_iter().map(|(_, failed)| failed.reason.at(Address::from(&process))));
            let waits = waits.into_iter().map(|(_, waiting)| waiting).chain(unsettled.remove(&process).into_iter().flatten());
            converged.waiting.extend(waits.min_by_key(|waiting| (waiting.part, waiting.awaited)).map(|waiting| (process, waiting)));
        }
        converged
    }

    async fn each(&mut self, includes: impl Fn(&Process<'_>) -> bool, work: impl AsyncFn(&Self, &Process<'_>) -> Vec<Finding>) -> Result<(), DeploymentError> {
        let findings = {
            let (copies, state) = (&*self, self.claimed.state());
            let processes = copies.read(&state);
            let working = processes.iter().filter(|process| includes(process));
            let working = working.map(async |process| work(copies, process).await.into_iter().map(|finding| (process.reference.clone(), finding)).collect_vec());
            join_all(working).await.into_iter().flatten().collect_vec()
        };
        self.progress.note(findings)
    }

    // --- [ROUNDS]

    async fn converge(&mut self) -> Result<(), DeploymentError> {
        let is_open = |process: &Process<'_>| !process.status.is_down && !process.status.has_ended();
        self.examine().await?;
        let state = self.claimed.state();
        self.progress.relocations = self.request.platform.relocations(&state, self.request.processes.iter().map(|process| state.replicas_of(Address::from(process))));
        loop {
            self.each(is_open, async |copies, process| copies.busy(process).await).await?;
            let begun = self.begin().await?;
            self.each(is_open, async |copies, process| copies.rule(process, Change::Open).await).await?;
            let state = self.claimed.state();
            let (unpublished, absent) = self.publish(&state, &self.open(&state)).await;
            self.progress.note(unpublished)?;
            if begun.is_empty() && absent.is_empty() {
                break Ok(());
            }
            for (process, stopped) in absent {
                self.record(&process, |members| members.extend(stopped)).await?;
            }
            let asked = begun.values().flatten().filter(|(_, step)| matches!(step, Step::Start | Step::Resume)).map(|(name, _)| name.clone());
            self.progress.asked.extend(asked);
            self.each(|process| !process.status.has_ended(), async |copies, process| copies.perform(process, begun.get(process.reference).into_iter().flatten()).await).await?;
        }
    }

    async fn begin(&mut self) -> Result<BTreeMap<ProcessReference, BTreeMap<String, Step>>, DeploymentError> {
        let (state, platform) = (self.claimed.state(), self.request.platform);
        let (steps, findings) = {
            let open = self.open(&state);
            let (rounds, unplanned): (Vec<_>, Vec<_>) = open.iter().partition_map(|process| match process.round(platform) {
                Ok(round) => Either::Left((process, round)),
                Err(error) => Either::Right((process.reference.clone(), Finding::new(None, error))),
            });
            let rounds = rounds.into_iter().filter(|(_, round)| !round.is_empty()).collect_vec();

            let starting = rounds.iter().flat_map(|(process, round)| round.starting.iter().map(move |starting| (*process, starting)));
            let reaching = starting.map(async |(process, (on, version, copies))| {
                let reaching = async {
                    let runtime = self.runtime(on).await?;
                    let taken = self.progress.taken.get(on).into_iter().flatten().copied();
                    let occupied = taken.chain(runtime.occupied_ports().await?).collect::<BTreeSet<_>>();
                    Ok::<_, DeploymentError>((process, runtime, occupied, *version, *copies))
                };
                reaching.await.map_err(|error| (process.reference.clone(), Finding::new(Some(on), error)))
            });
            let (reached, unreached): (Vec<_>, Vec<_>) = join_all(reaching).await.into_iter().partition_result();
            let recording = self.claimed.claim.update(|next| {
                let mut steps = BTreeMap::<_, BTreeMap<_, _>>::new();
                for (process, runtime, occupied, version, copies) in &reached {
                    let Some((release, declared)) = process.releases[*version].zip(process.declared[*version].as_ref()) else { continue };
                    let drawn = runtime.draw(&declared.run, release.release, *copies, occupied, next);
                    let both = process.releases.both().into_iter().flatten().filter(|_| process.is_unchanged).map(|release| release.release).collect::<BTreeSet<_>>();
                    let Some(Replicas { members, .. }) = next.replicas.get_mut(&process.address) else { continue };
                    for (name, member) in drawn {
                        steps.entry(process.reference.clone()).or_default().insert(name.clone(), Step::Start);
                        members.entry(name).or_insert(Member { fits: &both | &member.fits, ..member });
                    }
                }
                for (process, round) in rounds {
                    steps.entry(process.reference.clone()).or_default().extend(round.steps);
                    let Some(replicas) = next.replicas.get_mut(&process.address) else { continue };
                    replicas.members.extend(round.members);
                    replicas.drained.extend(round.drained);
                }
                steps
            });
            (recording.await?, unplanned.into_iter().chain(unreached).collect_vec())
        };
        self.progress.note(findings)?;
        Ok(steps)
    }

    // --- [LOOKS]

    async fn examine(&mut self) -> Result<(), DeploymentError> {
        let platform = self.request.platform;
        self.each(|process| !process.status.is_down, async |copies, process| copies.perform(process, &process.looks(platform)).await).await?;
        let measuring = async |copies: &Self, process: &Process<'_>| {
            let measuring = process.unmeasured().map(async |(on, release, run)| {
                let room = async { copies.runtime(on).await?.room(process.counted(on, process.led.destination()), run, &release).await };
                room.await.map_or_else(|error| Finding::new(Some(on), error), |room| Finding::Room(on.clone(), room))
            });
            join_all(measuring).await
        };
        self.each(|_| true, measuring).await
    }

    // --- [CONTAINERS]

    async fn runtime(&self, on: &ComputeTarget) -> Result<Box<dyn Runtime + '_>, DeploymentError> {
        self.request.platform.runtime(on, self.claimed.claim).await.map_err(|source| unreached(on, source))
    }

    async fn perform<'step>(&self, process: &Process<'_>, steps: impl IntoIterator<Item = (&'step String, &'step Step)>) -> Vec<Finding> {
        let copies = steps.into_iter().filter_map(|(name, step)| Some((process.copies.get(name.as_str())?, *step)));
        let copies = copies.filter(|(copy, _)| !process.status.is_closed(&copy.member.on));
        let performing = stream::iter(copies).map(async |(copy, step)| boxed(|| self.advance(process, copy, step)).await);
        let performed = performing.buffer_unordered(self.claimed.run.parallel.get()).collect::<Vec<_>>().await;
        let (next, findings): (Vec<_>, Vec<_>) = performed.into_iter().unzip();
        let has_failed = findings.iter().flatten().any(|finding| matches!(finding, Finding::Wait(_, waiting) if waiting.part == Part::Successor));
        let postponed = process.copies.values().filter(|copy| has_failed && copy.replacement.is_some()).map(|copy| copy.name.as_str()).collect::<BTreeSet<_>>();
        let has_left = next.iter().flatten().any(|(_, member)| member.is_none());
        let recording = self.record(&process.address, |members| {
            for (name, member) in next.into_iter().flatten() {
                drop(members.remove(&name));
                members.extend(member.map(|member| (name, member)));
            }
            let postponed = members.iter_mut().filter(|(name, _)| postponed.contains(name.as_str()));
            postponed.for_each(|(_, member)| member.retry = Some(Retry::next(member.retry, Timestamp::now())));
        });
        let settled = match recording.await {
            Ok(()) if has_left => self.rule(process, Change::Set).await,
            Ok(()) => Vec::new(),
            Err(error) => vec![Finding::new(None, error)],
        };
        findings.into_iter().flatten().chain(settled).collect()
    }

    async fn record(&self, process: &Address, change: impl FnOnce(&mut BTreeMap<String, Member>)) -> Result<(), DeploymentError> {
        let recording = self.claimed.claim.update(|next| next.replicas.get_mut(process).map_or_default(|replicas| change(&mut replicas.members)));
        Ok(recording.await?)
    }

    async fn advance(&self, process: &Process<'_>, copy: &ProcessCopy<'_>, step: Step) -> (Option<(String, Option<Member>)>, Option<Finding>) {
        let (member, named) = (copy.member, |next| (copy.name.clone(), next));
        let failure = match self.step(process, copy, step).await {
            Ok(next) => return (Some(named(next)).filter(|(_, next)| next.as_ref() != Some(member)), None),
            Err(failure) => failure,
        };
        let is_unknown = is_silent(&failure) || failure.find::<StateFailure>().is_some() || matches!(failure.find(), Some(KubernetesError::Pending { .. }));
        let undone = match (step, member.service) {
            _ if is_unknown => Ok(None),
            (Step::Resume, Service::Serving) => self.unscale(copy).await.map(|kept| Some(named(Some(kept)))),
            (Step::Start | Step::Resume, Service::Starting { .. } | Service::Stopped) => self.discard(copy).await.map(|()| Some(named(None))),
            (Step::Start | Step::Resume, Service::Serving | Service::Leaving { .. }) | (Step::Adopt { .. } | Step::Confirm | Step::Stop | Step::Discard | Step::Forget, _) => Ok(None),
        };
        let version = if let Step::Adopt { version, .. } = step { version } else { copy.version };
        match (undone, process.drawn_port(member, &failure)) {
            (Ok(next @ Some((_, None))), Some(port)) => (next, Some(Finding::Port(member.on.clone(), port))),
            (Ok(next), _) => (next, Some(process.finding(version, copy, failure))),
            (Err(cleanup), _) => (None, Some(process.finding(version, copy, failure.cleanup(cleanup)))),
        }
    }

    async fn step(&self, process: &Process<'_>, copy: &ProcessCopy<'_>, step: Step) -> Result<Option<Member>, DeploymentError> {
        let (member, container) = (copy.member, copy.container());
        let stopped = || Some(Member { service: Service::Stopped, ..member.clone() });
        match step {
            Step::Start => self.start(process, copy).await.map(Some),
            Step::Resume => {
                let runtime = self.runtime(&member.on).await?;
                let Some(Presence { id, is_active, started }) = runtime.find(container).await? else { return Ok(None) };
                let booted = self.request.platform.host_of(&member.on).and_then(|host| host.facts?.booted(host.observed.time));
                let is_cut_off = copy.target.is_returning() || started.is_none_or(|started| booted.is_some_and(|booted| started < booted));
                let begun = member.awaited_until().filter(|_| is_active || !is_cut_off);
                let resumed = runtime.resume(&id, member, begun).await?;
                Ok(Some(member.clone().started(resumed, begun.unwrap_or_else(|| process.deadline(copy)))))
            }
            Step::Adopt { version, applies } => {
                let Some(release) = process.releases[version] else { return Ok(Some(member.clone())) };
                let (runtime, state) = (self.runtime(&member.on).await?, self.claimed.claim.current().await?);
                let Supply { version, credentials, .. } = self.request.platform.supply(&state, &*runtime, &member.on, process.reference, &release).await?;
                let (own, is_fitting) = (BTreeSet::from([release.release]), runtime.adopt(&version, copy.name, member, applies).await?);
                Ok(Some(match (is_fitting, applies) {
                    (true, true) => Member { settings: release.release, fits: &member.fits | &own, credentials, ..member.clone() },
                    (true, false) => Member { fits: &member.fits | &own, ..member.clone() },
                    (false, true) => Member { fits: &member.fits - &own, ..member.clone() },
                    (false, false) => member.clone(),
                }))
            }
            Step::Confirm => {
                let (runtime, has_to_answer) = (self.runtime(&member.on).await?, copy.target.is_returning() && member.service == Service::Serving);
                let Some(found) = runtime.find(container).await? else { return Ok(None) };
                let goes_on = found.is_active && (!has_to_answer || runtime.is_ready(container).await?);
                Ok(if goes_on { Some(member.clone()) } else { stopped() })
            }
            Step::Stop => {
                self.runtime(&member.on).await?.stop(container).await?;
                match (member.copies.number, copy.replacement) {
                    (Some(_), None) => Ok(stopped()),
                    (Some(_), Some(_)) => self.discard(copy).await.map(|()| None),
                    (None, _) => Ok(None),
                }
            }
            Step::Discard => self.discard(copy).await.map(|()| None),
            Step::Forget => Ok(None),
        }
    }

    async fn start(&self, process: &Process<'_>, copy: &ProcessCopy<'_>) -> Result<Member, DeploymentError> {
        let (&ProcessCopy { name, member, .. }, &Convergence { platform, .. }, claim) = (copy, self.request, self.claimed.claim);
        let release = process.releases[copy.version].ok_or_else(|| DeploymentError::unplanned(&process.reference.process))?;
        let admitting = member.on.try_as_machine_ref().map(|on| Box::pin(self.claimed.admit_program(platform, &process.address, on)));
        OptionFuture::from(admitting).await.transpose()?;
        let (runtime, state) = (self.runtime(&member.on).await?, claim.current().await?);
        let Supply { version, paths, credentials } = platform.supply(&state, &*runtime, &member.on, process.reference, &release).await?;
        let volumes = version.run.mounts.values().filter_map(|volume| Some((volume.clone(), state.volumes.declared(volume)?.source()))).collect();
        let addresses = member.on.try_as_machine_ref().map(|machine| platform.connectivity(&state).addresses(machine));
        let given = Member { paths, credentials, volumes, addresses, ..member.clone() };
        let held = if member.service == Service::Serving { Member { credentials: &given.credentials | &member.credentials, volumes: member.volumes.clone(), ..given.clone() } } else { given.clone() };
        self.record(&process.address, |members| drop(members.insert(name.clone(), held.clone()))).await?;
        let state = claim.current().await?;
        let connectivity = platform.connectivity(&state);
        let closed = self.claimed.rule_copies(&process.address, Change::Open, connectivity.unruled(&process.address, Change::Open)).await;
        closed.into_iter().find(|(on, error)| *on == member.on || !is_silent(error)).map_or(Ok(()), |(_, error)| Err(error))?;
        let calls = connectivity.placement.dependencies.called_by(&process.address);
        let naming = matches!(member.on, ComputeTarget::Cluster(_)).then(|| self.claimed.complete_routes_of(&calls, &connectivity));
        OptionFuture::from(naming).await.transpose()?;
        let run = async || runtime.resume(&runtime.create(&version, Some((name, member))).await?, member, None).await;
        let ran = match run().await {
            Err(error) if error.only::<Unsupplied>().is_some_and(|Unsupplied(needs)| needs.contains_key(&Producer::from(process.address.clone()))) => {
                let copies = member.copies.number.map_or(0, NonZero::get);
                let reserving = async |claimed: &Claimed<'_>| platform.runtime(&member.on, claimed.claim).await?.reserve(&version, copies).await;
                Box::pin(self.claimed.briefly([&process.address], reserving)).await?;
                run().await
            }
            ran => ran,
        }?;
        let until = if let Service::Starting { until } = member.service { until } else { process.deadline(copy) };
        let running = if ran.is_ready { Member { retry: None, ..given } } else { held };
        Ok(running.started(ran, until))
    }

    async fn discard(&self, copy: &ProcessCopy<'_>) -> Result<(), DeploymentError> { self.runtime(&copy.member.on).await?.discard(copy.container()).await }

    async fn unscale(&self, copy: &ProcessCopy<'_>) -> Result<Member, DeploymentError> {
        let kept = Member { copies: copy.member.copies.kept(), ..copy.member.clone() };
        self.runtime(&copy.member.on).await?.resume(copy.container(), &kept, None).await.map(|_| kept)
    }

    // --- [FIREWALL]

    async fn rule(&self, process: &Process<'_>, change: Change) -> Vec<Finding> {
        let state = match self.claimed.claim.current().await {
            Ok(state) => state,
            Err(error) => return vec![Finding::new(None, error.into())],
        };
        let connectivity = self.request.platform.connectivity(&state);
        let answering = connectivity.unruled(&process.address, change).filter(|(machine, _)| !process.status.is_silent(&machine.clone().into()));
        let refused = self.claimed.rule_copies(&process.address, change, answering).await;
        refused.into_iter().map(|(on, error)| Finding::new(Some(&on), error)).collect()
    }

    // --- [ENDS]

    async fn settle(&mut self) -> Result<(), DeploymentError> {
        boxed(|| self.converge()).await?;
        let now = Timestamp::now();
        let (needed, unpublished, ending, draining) = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let needed = self.mark(&processes).await?;
            let left = processes.into_iter().filter(|process| process.is_left() && !process.is_unseen()).collect_vec();
            let (unpublished, _) = self.publish(&state, &left).await;
            let ends = |finding: &Finding| matches!(finding, Finding::Claim(_) | Finding::Wait(Subject::Process, _));
            let is_published = |process: &&Process<'_>| !unpublished.iter().any(|(reference, finding)| reference == process.reference && ends(finding));
            let ending = left.iter().filter(is_published).map(|process| (process.address.clone(), process.is_undeclared())).collect::<BTreeMap<_, _>>();
            let copies = left.iter().filter(is_published).flat_map(|process| process.copies.values());
            let draining = copies.filter(|copy| matches!(copy.member.service, Service::Leaving { until } if until > now)).map(|copy| (copy.container().to_owned(), copy.member.on.clone())).collect();
            (needed, unpublished, ending, draining)
        };
        self.progress.note(unpublished)?;
        let idle = Entrances::new(&self.claimed).idle(&draining).await;
        let has_ended = |process: &Process<'_>, copy: &ProcessCopy<'_>| match copy.member.service {
            _ if copy.target.availability == Availability::Absent => true,
            Service::Starting { .. } | Service::Serving => false,
            Service::Stopped => process.releases.candidate.is_none() || copy.is_foreign() || copy.replacement.is_some(),
            Service::Leaving { until } => (until <= now || idle.contains(copy.container())) && !needed.contains(&process.origin(copy.member.release)),
        };
        let discarding = async |copies: &Self, process: &Process<'_>| {
            let ended = process.copies.values().filter(|copy| has_ended(process, copy));
            let steps = ended.filter_map(|copy| Some((copy.name.clone(), copy.ending()?))).collect::<BTreeMap<_, _>>();
            copies.perform(process, &steps).await
        };
        self.each(|process| ending.contains_key(&process.address), discarding).await?;
        Entrances::new(&self.claimed).settle(&ending.keys().cloned().collect()).await?;
        Ok(self.claimed.claim.update(|next| next.replicas.retain(|process, replicas| !replicas.members.is_empty() || ending.get(process) != Some(&true))).await?)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn unsettled_copies(&self, state: &Snapshot) -> Result<BTreeSet<ProcessReference>, DeploymentError> { self.selected_copies(state, |process| !process.is_settled(self)) }

    fn selected_copies(&self, state: &Snapshot, is_selected: impl Fn(&Process<'_>) -> bool) -> Result<BTreeSet<ProcessReference>, DeploymentError> {
        let copied = state.processes().map(|(process, _)| process).collect::<BTreeSet<_>>();
        let progress = Progress::new(self, state, &copied)?;
        let selected = copied.iter().filter(|process| Process::read(state, process, &progress).as_ref().is_some_and(&is_selected)).cloned().collect();
        Ok(selected)
    }
}

impl Member {
    fn started(self, Resumed { id, ports, is_ready }: Resumed, until: Timestamp) -> Self {
        let (copies, service) = match self.service {
            _ if is_ready => (self.copies.reached(), Service::Serving),
            Service::Serving => (self.copies, Service::Serving),
            Service::Starting { .. } | Service::Leaving { .. } | Service::Stopped => (self.copies, Service::Starting { until }),
        };
        Self { copies, id: Some(id), ports, service, ..self }
    }
}

fn is_silent(error: &DeploymentError) -> bool {
    error.causes().all(|cause| {
        let is_disconnected = cause.find::<Unreached>().is_some() || cause.find::<SshError>().is_some() || cause.find::<DockerError>().is_some_and(DockerError::is_disconnected);
        let is_unanswered = |failure: &KubernetesError| !matches!(failure, KubernetesError::Pending { .. }) && (failure.is_transient() || failure.status().is_some_and(|status| status.code == 401));
        is_disconnected || cause.find().is_some_and(is_unanswered) || matches!(cause.find(), Some(PublishError::Unattended | PublishError::Unserved { .. }))
    })
}
