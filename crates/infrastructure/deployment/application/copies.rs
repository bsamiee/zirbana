use core::cell::OnceCell;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Producer};
use zirbana_docker::DockerError;
use zirbana_kubernetes::KubernetesError;
use zirbana_rollouts::copies::Workload;
use zirbana_ssh::SshError;
use zirbana_state::{Holder, Scope, StateFailure};

use self::process::{Change, Process, ProcessCopy, Step};
use super::{Platform, Presence, Resumed, Runtime, Supply};
use crate::DeploymentError;
use crate::host::boxed;
use crate::machines::connections::{Unreached, unreached};
use crate::network::connectivity::callers::Relocation;
use crate::network::ingress::{Entrances, PublishError};
use crate::operator::{Claimed, Operator};
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::replicas::{Copies, Member, Placed, Replicas, Service};

// --- [MODULES] -------------------------------------------------------------------------

mod process;
mod visitors;
mod workers;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Debug, derive_more::Display, strum::EnumDiscriminants)]
#[strum_discriminants(name(Reason), derive(PartialOrd, Ord))]
pub(crate) enum Waiting {
    #[display("is claimed {_0}")]
    Claimed(Box<Holder>),
    #[display("starts a copy on {on}, which has until {until} to become ready")]
    Starting { on: ComputeTarget, until: Timestamp },
    #[display("waits for {on}, which is {availability}")]
    Unavailable { on: ComputeTarget, availability: Availability },
    #[display("waits for {missing}, as {on} starts no copy before that")]
    Unprepared { on: ComputeTarget, missing: Address },
    #[display("has a place for {placed} of its {desired} copies")]
    Short { placed: usize, desired: usize },
    #[display("still has copies that could not be ended: {}", Report::new(_0))]
    Running(DeploymentError),
    #[display("waits for an answer: {}", Report::new(_0))]
    Silent(DeploymentError),
    #[display("waits for a copy of its former version on {on}{}", source.as_ref().map_or_default(|source| format!(": {}", Report::new(source))))]
    Former { on: ComputeTarget, source: Option<DeploymentError> },
    #[display("has a copy with a former volume or address on {on}, {renewal}")]
    Outdated { on: ComputeTarget, renewal: Renewal },
}

impl Waiting {
    pub(crate) const fn holds(&self) -> bool { !matches!(self, Self::Former { .. } | Self::Outdated { .. }) }

    pub(crate) const fn passes(&self) -> bool { matches!(self, Self::Claimed(_) | Self::Starting { .. } | Self::Running(_)) }

    fn first(reasons: impl IntoIterator<Item = Self>) -> Option<Self> { reasons.into_iter().min_by_key(|waiting| Reason::from(waiting)) }
}

#[derive(Debug, derive_more::Display)]
pub(crate) enum Renewal {
    #[display("whose successor is starting")]
    Starting,
    #[display("which has to stop before its successor starts. The next release of its app replaces it")]
    Interrupting,
    #[display("whose successor did not start and is tried again from {_0}")]
    Postponed(Timestamp),
    #[display("whose successor did not start: {}", Report::new(_0))]
    Failed(DeploymentError),
}

#[derive(Debug, Default)]
pub(crate) struct Converged {
    pub waiting: BTreeMap<ProcessReference, Waiting>,
    pub failures: Vec<DeploymentError>,
    pub workloads: BTreeMap<ProcessReference, Workload<ComputeTarget, String>>,
}

// --- [PROGRESS]

enum Setback {
    Port(ComputeTarget, NonZero<u16>),
    Place(ComputeTarget, Waiting),
    Copy(String, Waiting),
    Process(Waiting),
    Failure(DeploymentError),
    Claim(DeploymentError),
}

impl Setback {
    fn new(on: Option<&ComputeTarget>, error: DeploymentError) -> Self {
        let failure = error.find::<StateFailure>().map(|failure| if let StateFailure::Held { holder, .. } = failure { Some(holder.clone()) } else { None });
        let missing = error.leaves(None).find_map(|(_, leaf)| {
            let DeploymentError::Unsupplied(needs) = leaf else { return None };
            needs.keys().find_map(|need| if let Producer::Declared(missing) = need { Some(missing.clone()) } else { None })
        });
        let unanswered = error.find::<Unreached>().map(|unreached| unreached.on.clone());
        let is_ending = matches!(error.find(), Some(KubernetesError::Pending { .. }));
        match (failure, on.cloned()) {
            (Some(Some(holder)), _) => Self::Process(Waiting::Claimed(holder)),
            (Some(None), _) => Self::Claim(error),
            (None, None) if is_silent(&error) => Self::Process(Waiting::Silent(error)),
            (None, None) => Self::Failure(error),
            (None, Some(on)) => match (missing, unanswered) {
                (Some(missing), _) => Self::Place(on.clone(), Waiting::Unprepared { on, missing }),
                (None, _) if is_ending => Self::Place(on.clone(), Waiting::Running(error.at(Address::from(&on)))),
                (None, _) if !is_silent(&error) => Self::Failure(error),
                (None, Some(unanswered)) => Self::Place(unanswered, Waiting::Silent(error)),
                (None, None) => Self::Place(on.clone(), Waiting::Silent(unreached(&on, error))),
            },
        }
    }

    const fn ends(&self) -> bool { matches!(self, Self::Process(_) | Self::Failure(_) | Self::Claim(_)) }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Update {
    Rolling,
    Recreate,
}

struct Status {
    is_down: bool = false,
    obstacles: BTreeMap<ComputeTarget, Waiting> = BTreeMap::new(),
    copies: BTreeMap<String, Waiting> = BTreeMap::new(),
    fitting: BTreeMap<ComputeTarget, Option<usize>> = BTreeMap::new(),
    waiting: Option<Waiting> = None,
    failures: Vec<DeploymentError> = Vec::new(),
}

impl Status {
    const fn has_ended(&self) -> bool { self.waiting.is_some() || !self.failures.is_empty() }

    fn is_silent(&self, on: &ComputeTarget) -> bool { matches!(self.obstacles.get(on), Some(Waiting::Silent(_))) }
}

#[derive(Default)]
struct Progress {
    processes: BTreeMap<ProcessReference, Status>,
    busy: OnceCell<BTreeSet<String>>,
    asked: BTreeSet<String>,
    taken: BTreeMap<ComputeTarget, BTreeSet<NonZero<u16>>>,
    relocations: BTreeMap<String, Relocation>,
    update: Option<Update>,
}

impl Progress {
    fn new(operator: &Operator<'_>, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<Self, DeploymentError> {
        let restoring = operator.waiting_writers(state)?;
        let is_down = |process: &ProcessReference| state.is_stopped() || restoring.iter().any(|workload| workload.contains(&Address::from(process)));
        Ok(Self { processes: processes.iter().map(|process| (process.clone(), Status { is_down: is_down(process), .. })).collect(), ..Self::default() })
    }

    fn note(&mut self, setbacks: impl IntoIterator<Item = (ProcessReference, Setback)>) -> Result<(), DeploymentError> {
        for (process, setback) in setbacks {
            let status = self.processes.entry(process).or_insert(Status { .. });
            match setback {
                Setback::Port(on, port) => _ = self.taken.entry(on).or_default().insert(port),
                Setback::Place(on, waiting) => drop(status.obstacles.insert(on, waiting)),
                Setback::Copy(name, waiting) => _ = status.copies.entry(name).or_insert(waiting),
                Setback::Process(waiting) => _ = status.waiting.get_or_insert(waiting),
                Setback::Failure(error) if status.is_down => _ = status.waiting.get_or_insert(Waiting::Running(error)),
                Setback::Failure(error) => status.failures.push(error),
                Setback::Claim(error) => return Err(error),
            }
        }
        Ok(())
    }
}

// --- [CONVERGENCE]

#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub(crate) struct Convergence<'run, P> {
    pub operator: &'run Operator<'run>,
    pub platform: &'run P,
    pub processes: &'run BTreeSet<ProcessReference>,
    pub placed: Option<&'run BTreeMap<Address, Placed>> = None,
    pub update: Update = Update::Rolling,
}

impl<P: Platform> Convergence<'_, P> {
    pub(crate) async fn compare(&self) -> Result<Converged, DeploymentError> {
        self.reconcile(async |copies| {
            boxed(|| copies.examine()).await?;
            copies.workloads()
        })
        .await
    }

    pub(crate) async fn converge(&self) -> Result<Converged, DeploymentError> {
        self.reconcile(async |copies| {
            boxed(|| copies.converge()).await?;
            copies.mark(&copies.read(&copies.claimed.state())).await?;
            copies.workloads()
        })
        .await
    }

    pub(crate) async fn settle(&self) -> Result<Converged, DeploymentError> {
        self.reconcile(async |copies| {
            boxed(|| copies.converge()).await?;
            boxed(|| copies.reap()).await.map(|()| BTreeMap::new())
        })
        .await
    }

    async fn reconcile(
        &self,
        work: impl AsyncFnOnce(&mut Reconciler<'_, P>) -> Result<BTreeMap<ProcessReference, Workload<ComputeTarget, String>>, DeploymentError>,
    ) -> Result<Converged, DeploymentError> {
        let Self { operator, processes, placed, update, .. } = *self;
        let addresses = processes.iter().map(Address::from).chain(placed.into_iter().flat_map(BTreeMap::keys).cloned()).collect::<BTreeSet<_>>();
        let scope = Scope::write(addresses.iter().map(Address::operation));
        let working = operator.claimed(scope, format!("run {}", addresses.iter().format(", ")), async |claimed| {
            let placing = placed.filter(|placed| !placed.is_empty()).map(|placed| {
                claimed.claim.update(move |next| {
                    for (process, Placed { desired, places }) in placed {
                        let (members, drained) = next.replicas.remove(process).map_or_default(|Replicas { members, drained, .. }| (members, drained));
                        next.replicas.insert(process.clone(), Replicas { desired: *desired, places: places.clone(), members, drained });
                    }
                    Ok::<_, DeploymentError>(())
                })
            });
            OptionFuture::from(placing).await.transpose()?;
            let progress = Progress { update: Some(update), ..Progress::new(claimed, &claimed.state(), processes)? };
            let mut copies = Reconciler { request: self, claimed: *claimed, progress };
            claimed.run.bounded(async || work(&mut copies).await.map(|workloads| copies.concluded(workloads))).await
        });
        match working.await {
            Err(DeploymentError::Store(StateFailure::Held { holder, .. })) =>
                Ok(Converged { waiting: processes.iter().map(|process| (process.clone(), Waiting::Claimed(holder.clone()))).collect(), ..Converged::default() }),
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
        let measured = Progress { processes: measured, ..Progress::default() };
        let processes = self.request.processes.iter().filter_map(|process| Process::read(&state, process, &measured));
        processes.map(|process| Ok((process.reference.clone(), process.measured(platform)?))).collect()
    }

    fn concluded(self, workloads: BTreeMap<ProcessReference, Workload<ComputeTarget, String>>) -> Converged {
        let (gone, mut unsettled) = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let gone = processes.iter().filter(|process| process.status.is_down && process.copies.is_empty()).map(|process| process.reference.clone()).collect::<BTreeSet<_>>();
            let unsettled = processes.iter().filter(|process| !process.status.has_ended()).filter_map(|process| Some((process.reference.clone(), process.waiting()?)));
            (gone, unsettled.collect::<BTreeMap<_, _>>())
        };
        let concluded = self.progress.processes.into_iter().filter(|(process, _)| !gone.contains(process)).map(|(process, Status { obstacles, copies, waiting, failures, .. })| {
            let waiting = Waiting::first(waiting.into_iter().chain(unsettled.remove(&process)).chain(obstacles.into_values()).chain(copies.into_values()));
            let failures = failures.into_iter().map(|error| error.at(Address::from(&process))).collect_vec();
            (waiting.map(|waiting| (process, waiting)), failures)
        });
        let (waiting, failures): (Vec<_>, Vec<_>) = concluded.unzip();
        Converged { waiting: waiting.into_iter().flatten().collect(), failures: failures.into_iter().flatten().collect(), workloads }
    }

    async fn each<'process, 'state: 'process>(
        &self,
        processes: impl IntoIterator<Item = &'process Process<'state>>,
        work: impl AsyncFn(&Process<'_>) -> Vec<Setback>,
    ) -> Vec<(ProcessReference, Setback)> {
        let working = processes.into_iter().map(async |process| work(process).await.into_iter().map(|setback| (process.reference.clone(), setback)).collect_vec());
        join_all(working).await.into_iter().flatten().collect()
    }

    // --- [ROUNDS]

    async fn converge(&mut self) -> Result<(), DeploymentError> {
        self.examine().await?;
        self.progress.relocations = {
            let (state, platform) = (self.claimed.state(), self.request.platform);
            let connectivity = platform.connectivity(&state);
            let members = self.request.processes.iter().filter_map(|process| state.replicas.get(&Address::from(process))).flat_map(|replicas| &replicas.members);
            let relocated = members.filter_map(|(name, member)| Some((name.clone(), connectivity.relocation(member, |machine| platform.running(&machine.clone().into()).is_some())?)));
            relocated.collect()
        };
        loop {
            let begun = self.begin().await?;
            self.open_ports().await?;
            let state = self.claimed.state();
            let (unpublished, absent) = self.publish(&state, &self.open(&state)).await;
            for (process, copies) in &absent {
                self.record(process, copies.iter().map(|copy| (copy, Change::Stopped)).collect()).await?;
            }
            self.progress.note(unpublished)?;
            if begun.is_empty() && absent.is_empty() {
                break Ok(());
            }
            let asked = begun.values().flatten().filter(|(_, step)| matches!(step, Step::Start | Step::Resume)).map(|(name, _)| name.clone());
            self.progress.asked.extend(asked);
            let performed = {
                let open = self.open(&state);
                let performing = async |process: &Process<'_>| match begun.get(process.reference) {
                    Some(steps) => self.perform(process, steps).await,
                    None => Vec::new(),
                };
                self.each(&open, performing).await
            };
            self.progress.note(performed)?;
        }
    }

    async fn begin(&mut self) -> Result<BTreeMap<ProcessReference, BTreeMap<String, Step>>, DeploymentError> {
        let (steps, setbacks) = {
            let state = self.claimed.state();
            let open = self.open(&state);
            let plan = || {
                open.iter().partition_map::<Vec<_>, Vec<_>, _, _, _>(|process| match process.round(self.request.platform) {
                    Ok(round) => Either::Left((process, round)),
                    Err(error) => Either::Right((process.reference.clone(), Setback::new(None, error))),
                })
            };
            let mut planned = plan();
            if self.progress.busy.get().is_none() && planned.0.iter().any(|(process, round)| round.has_leaving() && !process.databases().is_empty()) {
                drop(self.progress.busy.set(self.busy(&open).await));
                planned = plan();
            }
            let (rounds, unplanned) = planned;
            let rounds = rounds.into_iter().filter(|(_, round)| !round.is_empty()).collect_vec();

            let starting = rounds.iter().flat_map(|(process, round)| round.starting.iter().map(move |starting| (*process, starting)));
            let reaching = starting.map(async |(process, (on, version, copies))| {
                let reaching = async {
                    let runtime = self.runtime(on).await?;
                    let taken = self.progress.taken.get(on).into_iter().flatten().copied();
                    let occupied = taken.chain(runtime.occupied_ports().await?).collect::<BTreeSet<_>>();
                    Ok::<_, DeploymentError>((process, runtime, occupied, *version, *copies))
                };
                reaching.await.map_err(|error| (process.reference.clone(), Setback::new(Some(on), error)))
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
                    round.changes.into_iter().for_each(|(name, change)| replicas.apply(&name, change));
                }
                Ok::<_, DeploymentError>(steps)
            });
            (recording.await?, unplanned.into_iter().chain(unreached).collect_vec())
        };
        self.progress.note(setbacks)?;
        Ok(steps)
    }

    // --- [LOOKS]

    async fn examine(&mut self) -> Result<(), DeploymentError> {
        let platform = self.request.platform;
        let unexamined = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let examining = processes.iter().filter(|process| !process.status.is_down);
            self.each(examining, async |process| self.perform(process, &process.looks(platform)).await).await
        };
        self.progress.note(unexamined)?;

        let measured = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let unmeasured = processes.iter().flat_map(|process| process.unmeasured().map(move |(on, release, run)| (process, on, release, run)));
            let measuring = unmeasured.map(async |(process, on, release, run)| {
                let measuring = async { self.runtime(on).await?.room(process.counted(on, process.led.destination()), run, &release).await };
                (process.reference.clone(), on.clone(), measuring.await)
            });
            join_all(measuring).await
        };
        for (process, on, measured) in measured {
            match measured {
                Ok(room) => _ = self.progress.processes.entry(process).or_insert(Status { .. }).fitting.insert(on, room),
                Err(error) => self.progress.note([(process, Setback::new(Some(&on), error))])?,
            }
        }
        Ok(())
    }

    // --- [CONTAINERS]

    async fn runtime(&self, on: &ComputeTarget) -> Result<Box<dyn Runtime + '_>, DeploymentError> {
        self.request.platform.runtime(on, self.claimed.claim).await.map_err(|source| unreached(on, source))
    }

    async fn perform(&self, process: &Process<'_>, steps: &BTreeMap<String, Step>) -> Vec<Setback> {
        let copies = steps.iter().filter_map(|(name, step)| Some((process.copies.get(name.as_str())?, *step)));
        let copies = copies.filter(|(copy, _)| !process.status.obstacles.contains_key(&copy.member.on));
        let performing = stream::iter(copies).map(async |(copy, step)| (copy.name, boxed(|| self.advance(process, copy, step)).await));
        let performed = performing.buffer_unordered(self.claimed.run.parallel.get()).collect::<Vec<_>>().await;
        let (changes, setbacks): (Vec<_>, Vec<_>) = performed.into_iter().map(|(name, (change, setback))| (change.map(|change| (name, change)), setback)).unzip();
        let has_failed = setbacks.iter().flatten().any(|setback| matches!(setback, Setback::Copy(_, Waiting::Outdated { .. })));
        let postponed = process.copies.values().filter(|copy| has_failed && copy.replacement.is_some()).map(|copy| (copy.name, Change::Postponed));
        let changes = changes.into_iter().flatten().chain(postponed).collect_vec();
        let has_left = changes.iter().any(|(_, change)| matches!(change, Change::Removed));
        let recorded = self.record(&process.address, changes).await;
        let unruled = if has_left && recorded.is_ok() { self.close_ports(&process.address).await } else { Vec::new() };
        setbacks.into_iter().flatten().chain(recorded.err().map(|error| Setback::new(None, error))).chain(unruled).collect()
    }

    async fn record(&self, process: &Address, changes: Vec<(&String, Change)>) -> Result<(), DeploymentError> {
        if changes.is_empty() {
            return Ok(());
        }
        let recording = self.claimed.claim.update(|next| {
            let Some(replicas) = next.replicas.get_mut(process) else { return Ok(()) };
            changes.into_iter().for_each(|(name, change)| replicas.apply(name, change));
            Ok(())
        });
        recording.await
    }

    async fn advance(&self, process: &Process<'_>, copy: &ProcessCopy<'_>, step: Step) -> (Option<Change>, Option<Setback>) {
        let failure = match self.step(process, copy, step).await {
            Ok(change) => return (change, None),
            Err(failure) => failure,
        };
        let is_unknown = is_silent(&failure) || failure.find::<StateFailure>().is_some() || matches!(failure.find(), Some(KubernetesError::Pending { .. }));
        let undone = match (step, copy.member.service) {
            _ if is_unknown => Ok(None),
            (Step::Resume, Service::Serving) => self.unscale(copy).await.map(|()| Some(Change::Unscaled)),
            (Step::Start | Step::Resume, Service::Starting { .. } | Service::Stopped) => self.discard(copy).await.map(|()| Some(Change::Removed)),
            (Step::Start | Step::Resume, Service::Serving | Service::Leaving { .. }) | (Step::Adopt { .. } | Step::Confirm | Step::Stop | Step::Discard | Step::Forget, _) => Ok(None),
        };
        let version = if let Step::Adopt { version, .. } = step { version } else { copy.version };
        match (undone, process.drawn_port(copy.member, &failure)) {
            (Ok(change @ Some(Change::Removed)), Some(port)) => (change, Some(Setback::Port(copy.member.on.clone(), port))),
            (Ok(change), _) => (change, Some(process.setback(version, copy, failure))),
            (Err(cleanup), _) => (None, Some(process.setback(version, copy, failure.cleanup(cleanup)))),
        }
    }

    async fn step(&self, process: &Process<'_>, copy: &ProcessCopy<'_>, step: Step) -> Result<Option<Change>, DeploymentError> {
        let (member, container) = (copy.member, copy.container());
        match step {
            Step::Start => self.start(process, copy).await.map(|started| {
                let begun = if let Service::Starting { until } = member.service { until } else { process.deadline(copy) };
                Some(Change::Started { until: (!started.is_ready).then_some(begun), copy: started })
            }),
            Step::Resume => {
                let runtime = self.runtime(&member.on).await?;
                let Some(Presence { id, is_active, started }) = runtime.find(container).await? else { return Ok(Some(Change::Removed)) };
                let booted = self.request.platform.booted(&member.on);
                let is_cut_off = copy.availability.is_returning() || started.is_none_or(|started| booted.is_some_and(|booted| started < booted));
                let begun = member.awaited_until().filter(|_| is_active || !is_cut_off);
                let resumed = runtime.resume(&id, member, begun).await?;
                Ok(Some(Change::Started { until: (!resumed.is_ready).then(|| begun.unwrap_or_else(|| process.deadline(copy))), copy: resumed }))
            }
            Step::Adopt { version, applies } => {
                let Some(release) = process.releases[version] else { return Ok(None) };
                let (runtime, state) = (self.runtime(&member.on).await?, self.claimed.claim.current().await?);
                let Supply { version, credentials, .. } = self.request.platform.supply(&state, &*runtime, &member.on, process.reference, &release).await?;
                let (release, is_fitting) = (release.release, runtime.adopt(&version, copy.name, member, applies).await?);
                Ok(if is_fitting { Some(Change::Fitting { release, given: applies.then_some(credentials) }) } else { applies.then_some(Change::Unfitting { release }) })
            }
            Step::Confirm => Ok(match self.runtime(&member.on).await?.find(container).await? {
                Some(Presence { is_active: true, .. }) => None,
                Some(Presence { is_active: false, .. }) => Some(Change::Stopped),
                None => Some(Change::Removed),
            }),
            Step::Stop => {
                self.runtime(&member.on).await?.stop(container).await?;
                match member.copies {
                    Copies::Numbered(_) if copy.replacement.is_some() => self.discard(copy).await.map(|()| Some(Change::Removed)),
                    Copies::Numbered(_) => Ok(Some(Change::Stopped)),
                    Copies::Counted { .. } => Ok(Some(Change::Removed)),
                }
            }
            Step::Discard => self.discard(copy).await.map(|()| Some(Change::Removed)),
            Step::Forget => Ok(Some(Change::Removed)),
        }
    }

    async fn start(&self, process: &Process<'_>, copy: &ProcessCopy<'_>) -> Result<Resumed, DeploymentError> {
        let (&ProcessCopy { name, member, .. }, &Convergence { platform, .. }, claim) = (copy, self.request, self.claimed.claim);
        let release = process.releases[copy.version].ok_or_else(|| DeploymentError::Unplanned { name: process.reference.process.clone() })?;
        let admitting = member.on.try_as_machine_ref().map(|on| Box::pin(self.claimed.admit_program(platform, &process.address, on)));
        OptionFuture::from(admitting).await.transpose()?;
        let (runtime, state) = (self.runtime(&member.on).await?, claim.current().await?);
        let Supply { version, paths, credentials } = platform.supply(&state, &*runtime, &member.on, process.reference, &release).await?;
        let volumes = version.run.mounts.values().filter_map(|volume| Some((volume.clone(), state.volumes.named.get(volume)?.source()))).collect::<BTreeMap<_, _>>();
        let addresses = member.on.try_as_machine_ref().map(|machine| platform.connectivity(&state).addresses(machine));
        let is_serving = member.service == Service::Serving;
        let giving = claim.update(|next| {
            if let Some(member) = next.replicas.get_mut(&process.address).and_then(|replicas| replicas.members.get_mut(name)) {
                (member.paths, member.addresses) = (paths, addresses);
                (member.credentials, member.volumes) = if is_serving { (&credentials | &member.credentials, member.volumes.clone()) } else { (credentials.clone(), volumes.clone()) };
            }
            Ok::<_, DeploymentError>(())
        });
        giving.await?;
        let state = claim.current().await?;
        let connectivity = platform.connectivity(&state);
        let closed = self.claimed.rule_copies(&connectivity, &process.address, zirbana_firewall::Change::Open, |_| true).await;
        closed.into_iter().find(|(on, error)| *on == member.on || !is_silent(error)).map_or(Ok(()), |(_, error)| Err(error))?;
        let calls = connectivity.placement.dependencies.called_by(&process.address);
        let naming = matches!(member.on, ComputeTarget::Cluster(_)).then(|| self.claimed.complete_routes_of(&calls, &connectivity));
        OptionFuture::from(naming).await.transpose()?;
        let ran = match runtime.run(&version, name, member).await {
            Err(DeploymentError::Unsupplied(needs)) if needs.contains_key(&Producer::from(process.address.clone())) => {
                let copies = member.copies.number().map_or(0, NonZero::get);
                let reserving = async |claimed: &Claimed<'_>| platform.runtime(&member.on, claimed.claim).await?.reserve(&version, copies).await;
                Box::pin(self.claimed.briefly([&process.address], format_args!("reserve the volumes of {}", process.reference), reserving)).await?;
                claim.current_at(&process.address).await?;
                runtime.run(&version, name, member).await
            }
            ran => ran,
        };
        if is_serving && ran.as_ref().is_ok_and(|copy| copy.is_ready) {
            let given = claim.update(|next| {
                if let Some(member) = next.replicas.get_mut(&process.address).and_then(|replicas| replicas.members.get_mut(name)) {
                    (member.credentials, member.volumes, member.retry) = (credentials, volumes, None);
                }
                Ok::<_, DeploymentError>(())
            });
            given.await?;
        }
        ran
    }

    async fn discard(&self, copy: &ProcessCopy<'_>) -> Result<(), DeploymentError> { self.runtime(&copy.member.on).await?.discard(copy.container()).await }

    async fn unscale(&self, copy: &ProcessCopy<'_>) -> Result<(), DeploymentError> {
        let kept = Member { copies: copy.member.copies.kept(), ..copy.member.clone() };
        self.runtime(&copy.member.on).await?.resume(copy.container(), &kept, None).await.map(drop)
    }

    // --- [FIREWALL]

    async fn open_ports(&mut self) -> Result<(), DeploymentError> {
        let unopened = {
            let state = self.claimed.claim.current().await?;
            let (connectivity, open) = (self.request.platform.connectivity(&state), self.open(&state));
            let opening = async |process: &Process<'_>| {
                let closed = self.claimed.rule_copies(&connectivity, &process.address, zirbana_firewall::Change::Open, |machine| !process.status.is_silent(&machine.clone().into())).await;
                closed.into_iter().map(|(on, error)| Setback::new(Some(&on), error)).collect_vec()
            };
            self.each(open.iter().filter(|process| !process.status.is_down), opening).await
        };
        self.progress.note(unopened)
    }

    async fn close_ports(&self, process: &Address) -> Vec<Setback> {
        let state = match self.claimed.claim.current().await {
            Ok(state) => state,
            Err(error) => return vec![Setback::new(None, error.into())],
        };
        let settled = self.claimed.rule_copies(&self.request.platform.connectivity(&state), process, zirbana_firewall::Change::Set, |_| true).await;
        settled.into_iter().map(|(on, error)| Setback::new(Some(&on), error)).collect()
    }

    // --- [ENDS]

    async fn reap(&mut self) -> Result<(), DeploymentError> {
        let (setbacks, undeclared, workloads) = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let needed = self.mark(&processes).await?;
            let left = processes.into_iter().filter(|process| process.is_left() && !process.is_unseen()).collect_vec();
            if left.is_empty() {
                return Ok(());
            }
            let (unpublished, _) = self.publish(&state, &left).await;
            let is_published = |process: &&Process<'_>| !unpublished.iter().any(|(reference, setback)| reference == process.reference && setback.ends());
            let ending = left.iter().filter(is_published).collect_vec();

            let now = Timestamp::now();
            let copies = ending.iter().flat_map(|process| process.copies.values());
            let draining = copies.filter(|copy| matches!(copy.member.service, Service::Leaving { until } if until > now)).map(|copy| (copy.container().to_owned(), copy.member.on.clone()));
            let idle = Entrances::new(&self.claimed).idle(&draining.collect()).await;
            let has_ended = |process: &Process<'_>, copy: &ProcessCopy<'_>| match copy.member.service {
                _ if copy.availability == Availability::Absent => true,
                Service::Starting { .. } | Service::Serving => false,
                Service::Stopped => process.releases.candidate.is_none() || copy.is_foreign() || copy.replacement.is_some(),
                Service::Leaving { until } => (until <= now || idle.contains(copy.container())) && !needed.contains(&process.origin(copy.member.release)),
            };
            let performing = async |process: &Process<'_>| {
                let ended = process.copies.values().filter(|copy| has_ended(process, copy));
                let steps = ended.filter_map(|copy| Some((copy.name.clone(), state.ending(&copy.member.on)?)));
                self.perform(process, &steps.collect()).await
            };
            let unended = self.each(ending.iter().copied(), performing).await;
            let undeclared = ending.iter().filter(|process| process.is_undeclared()).map(|process| process.address.clone()).collect::<BTreeSet<_>>();
            (unpublished.into_iter().chain(unended).collect_vec(), undeclared, ending.iter().map(|process| process.address.clone()).collect())
        };
        self.progress.note(setbacks)?;
        Entrances::new(&self.claimed).settle(&workloads).await?;
        let forgetting = self.claimed.claim.update(|next| {
            next.replicas.retain(|process, replicas| !(replicas.members.is_empty() && undeclared.contains(process)));
            Ok::<_, DeploymentError>(())
        });
        forgetting.await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(crate) fn unsettled_copies(&self, state: &Snapshot) -> Result<BTreeSet<ProcessReference>, DeploymentError> { self.selected_copies(state, |process| !process.is_settled(self)) }

    fn selected_copies(&self, state: &Snapshot, is_selected: impl Fn(&Process<'_>) -> bool) -> Result<BTreeSet<ProcessReference>, DeploymentError> {
        let copied = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok()).collect::<BTreeSet<_>>();
        let progress = Progress::new(self, state, &copied)?;
        let selected = copied.iter().filter(|process| Process::read(state, process, &progress).as_ref().is_some_and(&is_selected)).cloned().collect();
        Ok(selected)
    }
}

impl Snapshot {
    pub(crate) fn has_to_stop(&self, process: &ProcessReference) -> bool { Process::read(self, process, &Progress::default()).is_some_and(|process| process.has_to_stop()) }

    pub(crate) fn is_unprepared(&self, process: &ProcessReference, on: &ComputeTarget) -> bool {
        Process::read(self, process, &Progress::default()).is_some_and(|process| process.unprepared(on).is_some())
    }

    pub(crate) fn is_starting(&self, process: &ProcessReference) -> bool { Process::read(self, process, &Progress::default()).is_some_and(|process| process.is_starting()) }

    pub(crate) fn copy_releases(&self, process: &ProcessReference) -> BTreeMap<String, Uuid> {
        Process::read(self, process, &Progress::default()).map_or_default(|process| process.copies.values().map(|copy| (copy.name.clone(), copy.release())).collect())
    }

    pub(crate) fn serves(&self, process: &ProcessReference, release: Uuid) -> bool {
        let is_serving = |copy: &ProcessCopy<'_>| copy.member.service == Service::Serving && copy.release() == release;
        Process::read(self, process, &Progress::default()).is_some_and(|process| process.copies.values().any(is_serving))
    }
}

fn is_silent(error: &DeploymentError) -> bool {
    error.leaves(None).all(|(_, leaf)| {
        let is_disconnected = leaf.find::<Unreached>().is_some() || leaf.find::<SshError>().is_some() || leaf.find::<DockerError>().is_some_and(DockerError::is_disconnected);
        let is_unanswered = |failure: &KubernetesError| !matches!(failure, KubernetesError::Pending { .. }) && (failure.is_transient() || failure.status().is_some_and(|status| status.code == 401));
        is_disconnected || leaf.find().is_some_and(is_unanswered) || matches!(leaf.find(), Some(PublishError::Unattended | PublishError::Unserved { .. }))
    })
}
