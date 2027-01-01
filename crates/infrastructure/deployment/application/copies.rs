use core::num::NonZero;
use core::{convert, fmt};
use std::collections::{BTreeMap, BTreeSet, HashSet};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use sqlx::PgConnection;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Producer};
use zirbana::resource::connection::Capability;
use zirbana_docker::DockerError;
use zirbana_firewall::Change;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{JobsError, WorkerOrigin};
use zirbana_kubernetes::KubernetesError;
use zirbana_rollouts::copies::Workload;
use zirbana_state::{Scope, StateFailure};

use self::process::{Finding, Process, ProcessCopy, Progress, Round, Status, Step, Subject, Workers, is_silent};
use super::{Platform, Presence, Resumed, Runtime, Supply};
use crate::DeploymentError;
use crate::errors::Unsupplied;
use crate::errors::class::FailureClass;
use crate::host::boxed;
use crate::machines::connections::unreached;
use crate::network::ingress::{Backend, Entrances, LedRoute};
use crate::operator::{Claimed, Operator};
use crate::services::RecordSource;
use crate::state::Snapshot;
use crate::state::availability::Availability;
use crate::state::release::Contents;
use crate::state::replicas::{Member, Placed, Replicas, Retry, Service};
use crate::state::retention::OpenJobs;
use crate::state::work::continuity::Database;
use crate::state::work::{databases, routes};

// --- [MODULES] -------------------------------------------------------------------------

mod process;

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

// --- [RECONCILIATION]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Update {
    Rolling,
    Recreate,
}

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
            Err(error) if error.is_held() => Ok(Converged { waiting: processes.iter().map(|process| (process.clone(), Waiting::claimed(error.clone()))).collect(), ..Converged::default() }),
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
        processes.map(|process| Ok((process.reference.clone(), process.workload(platform)?))).collect()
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

    async fn converge(&mut self) -> Result<(), DeploymentError> {
        let is_open = |process: &Process<'_>| !process.status.is_down && !process.status.has_ended();
        self.examine().await?;
        let state = self.claimed.state();
        self.progress.relocations = self.request.platform.relocations(&state, self.request.processes.iter().map(|process| state.replicas_of(Address::from(process))));
        loop {
            self.each(is_open, async |copies, process| copies.inquire(process).await).await?;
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
        let state = self.claimed.state();
        let (begun, unplanned) = {
            let open = self.open(&state);
            let (rounds, unplanned): (Vec<_>, Vec<_>) = open.iter().partition_map(|process| match process.round(self.request.platform) {
                Ok(round) => Either::Left((process, round)),
                Err(error) => Either::Right((process.reference.clone(), Finding::new(None, error))),
            });
            let recording = self.claimed.claim.update(|next| {
                let begun = rounds.into_iter().filter(|(_, round)| !(round.starting.is_empty() && round.members.is_empty() && round.steps.is_empty()));
                let begun = begun.map(|(process, Round { starting, members, drained, steps })| {
                    let mut begun = BTreeMap::new();
                    for starting in starting {
                        let drawn = process.draw(&self.claimed.project, starting, next);
                        begun.extend(drawn.iter().map(|(name, _)| (name.clone(), Step::Start)));
                        if let Some(replicas) = next.replicas.get_mut(&process.address) {
                            drawn.into_iter().for_each(|(name, member)| _ = replicas.members.entry(name).or_insert(member));
                        }
                    }
                    begun.extend(steps);
                    if let Some(replicas) = next.replicas.get_mut(&process.address) {
                        replicas.members.extend(members);
                        replicas.drained.extend(drained);
                    }
                    (process.reference.clone(), begun)
                });
                begun.collect::<BTreeMap<_, _>>()
            });
            (recording.await?, unplanned)
        };
        self.progress.note(unplanned)?;
        Ok(begun)
    }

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

    async fn inquire(&self, process: &Process<'_>) -> Vec<Finding> {
        let Ok(Round { starting, members, .. }) = process.round(self.request.platform) else { return Vec::new() };
        let reading = starting.iter().map(async |(on, ..)| {
            let reading = async { self.runtime(on).await?.occupied_ports().await };
            reading.await.map_or_else(|error| Finding::new(Some(on), error), |ports| Finding::Ports(on.clone(), ports))
        });
        let (occupied, databases) = (join_all(reading).await, process.databases());
        if process.status.busy.is_some() || databases.is_empty() || !members.values().any(|member| matches!(member.service, Service::Leaving { .. })) {
            return occupied;
        }
        let asking = databases.iter().map(async |database| self.ask(database, async |connection, schema| schema.statistics(connection).await).await);
        let workers = join_all(asking).await.into_iter().flatten().flat_map(|statistics| statistics.workers);
        let busy = workers.filter(|worker| !worker.handling.is_empty()).filter_map(|worker| worker.replica).collect();
        occupied.into_iter().chain([Finding::Busy(busy)]).collect()
    }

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
            (Step::Resume, Service::Serving) => {
                let kept = Member { copies: member.copies.kept(), ..member.clone() };
                let returning = async { self.runtime(&member.on).await?.resume(copy.container(), &kept, None).await };
                returning.await.map(|_| Some(named(Some(kept))))
            }
            (Step::Start | Step::Resume, Service::Starting { .. } | Service::Stopped) => self.discard(copy).await.map(|()| Some(named(None))),
            (Step::Start | Step::Resume, Service::Serving | Service::Leaving { .. }) | (Step::Adopt { .. } | Step::Confirm | Step::Stop | Step::Discard | Step::Forget, _) => Ok(None),
        };
        let version = if let Step::Adopt { version, .. } = step { version } else { copy.version };
        let is_stated = |port: &NonZero<u16>| process.declared.both().into_iter().flatten().any(|declared| declared.run.published == Some(*port));
        let drawn = failure.find().and_then(DockerError::allocated_port).filter(|port| member.ports.values().contains(port) && !is_stated(port));
        match (undone, drawn) {
            (Ok(next @ Some((_, None))), Some(port)) => (next, Some(Finding::Ports(member.on.clone(), BTreeSet::from([port])))),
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
                let Some(Presence { is_active, started }) = runtime.find(container).await? else { return Ok(None) };
                let booted = self.request.platform.host_of(&member.on).and_then(|host| host.facts?.booted(host.observed.time));
                let is_cut_off = copy.target.is_returning() || started.is_none_or(|started| booted.is_some_and(|booted| started < booted));
                let begun = member.awaited_until().filter(|_| is_active || !is_cut_off);
                let resumed = runtime.resume(container, member, begun).await?;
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
                    (false, _) => Member { fits: &member.fits - &own, ..member.clone() },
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

    async fn settle(&mut self) -> Result<(), DeploymentError> {
        boxed(|| self.converge()).await?;
        let now = Timestamp::now();
        let (needed, unpublished, ending, draining) = {
            let state = self.claimed.state();
            let processes = self.read(&state);
            let needed = self.mark(&processes).await?;
            let has_left = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Leaving { .. } | Service::Stopped) || copy.target.availability == Availability::Absent;
            let left = processes.into_iter().filter(|process| (process.is_undeclared() || process.copies.values().any(has_left)) && !process.is_unseen()).collect_vec();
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

    // --- [VISITORS]

    async fn publish(&self, state: &Snapshot, processes: &[Process<'_>]) -> (Vec<(ProcessReference, Finding)>, BTreeMap<Address, Vec<(String, Member)>>) {
        let (connectivity, entrances) = (self.request.platform.connectivity(state), Entrances::new(&self.claimed));
        let seen = processes.iter().filter(|process| !process.is_unseen());
        let unpublished = seen.filter_map(|process| Some((process, process.unpublished(&self.claimed, Some(&connectivity.names(&process.address)))?)));
        let locating = unpublished.map(async |(process, visited)| {
            let places = connectivity.places(&process.address);
            let answers = |copy: &&ProcessCopy<'_>| visited.values().any(|version| version.backends.contains_key(copy.container()));
            let locating = process.copies.values().filter(answers).map(async |copy| {
                let (on, name) = (&copy.member.on, copy.container());
                let locating = async {
                    let listener = process.listener(copy).ok_or_else(|| DeploymentError::unplanned(&process.reference.process))?;
                    let silent = |source| unreached(on, source);
                    match on {
                        ComputeTarget::Machine(machine) =>
                            Backend::located(self.request.platform.container_host(machine).map_err(silent)?.docker, (name, machine), listener, &places, &connectivity).await,
                        ComputeTarget::Cluster(cluster) => Backend::clustered(&self.claimed.namespace(cluster).await.map_err(silent)?, (name, cluster), listener, &places, &connectivity).await,
                    }
                };
                locating.await.map(|backend| (name.to_owned(), backend)).map_err(|error| (copy, error))
            });
            let (located, unlocated): (BTreeMap<_, _>, Vec<_>) = join_all(locating).await.into_iter().partition_result();
            let is_absent = |copy: &ProcessCopy<'_>, error: &DeploymentError| {
                (process.is_former(copy) || process.is_unchanged) && (matches!(error.find(), Some(DockerError::Missing { .. })) || matches!(error.find(), Some(KubernetesError::Absent { .. })))
            };
            let (absent, unlocated): (Vec<_>, Vec<_>) = unlocated.into_iter().partition(|(copy, error)| is_absent(copy, error));
            let is_answered = unlocated.is_empty() || !located.is_empty();
            let findings = unlocated.into_iter().map(|(copy, error)| match process.finding(copy.version, copy, error) {
                Finding::Wait(Subject::Place(_), waiting) if !is_answered => Finding::Wait(Subject::Process, waiting),
                finding => finding,
            });
            let split = visited.into_iter().map(|(revision, version)| {
                let backends = version.backends.keys().filter_map(|container| located.get(container)).map(|backend| (backend.identity.clone(), backend.on.clone())).collect();
                (revision, routes::Version { backends, ..version })
            });
            let split = is_answered.then(|| (process.address.clone(), split.collect::<BTreeMap<_, _>>()));
            let stopped = absent.into_iter().map(|(copy, _)| (copy.name.clone(), Member { service: Service::Stopped, ..copy.member.clone() })).collect_vec();
            (split, located, findings.map(|finding| (process.reference.clone(), finding)).collect_vec(), (process.address.clone(), stopped))
        });
        let (splits, backends, findings, absent): (Vec<_>, Vec<_>, Vec<_>, BTreeMap<_, _>) = join_all(locating).await.into_iter().multiunzip();
        let backends = backends.into_iter().flat_map(BTreeMap::into_values).map(|backend| (backend.identity.clone(), backend)).collect();
        let (left, splits): (BTreeMap<_, _>, BTreeMap<_, _>) = splits.into_iter().flatten().partition(|(_, split): &(Address, BTreeMap<_, _>)| split.is_empty());
        let publishing = stream::iter([splits, left]).filter_map(async |splits| {
            let published = if splits.is_empty() { Ok(()) } else { Box::pin(entrances.publish(&splits, &backends, &connectivity)).await };
            Some((DeploymentError::from(published.err()?), splits))
        });
        let refused = publishing.collect::<Vec<_>>().await.into_iter();
        let refused = refused.flat_map(|(error, splits)| processes.iter().filter(move |process| splits.contains_key(&process.address)).map(move |process| (process, error.clone())));
        let (down, refused): (Vec<_>, Vec<_>) = refused.partition(|(process, _)| process.status.is_down);
        for (process, error) in down {
            tracing::warn!(process = %process.reference, %error, "could not take the copies out of the routes, and ends them all the same");
        }
        let refused = refused.into_iter().map(|(process, error)| (process.reference.clone(), Finding::new(None, error)));
        (findings.into_iter().flatten().chain(refused).collect(), absent.into_iter().filter(|(_, copies)| !copies.is_empty()).collect())
    }

    // --- [WORKERS]

    async fn mark(&self, processes: &[Process<'_>]) -> Result<HashSet<WorkerOrigin>, DeploymentError> {
        let marking = processes.iter().map(|process| (process, process.workers())).filter(|(_, Workers { returning, leaving })| !returning.is_empty() || !leaving.is_empty()).collect_vec();
        let recording = self.claimed.claim.update(|next| {
            let Snapshot { replicas, releases, .. } = next;
            for (process, Workers { leaving, .. }) in &marking {
                let Some(Replicas { members, drained, .. }) = replicas.get_mut(&process.address) else { continue };
                let present = process.releases.both().into_iter().flatten().map(|release| release.release).chain(members.values().map(|member| member.release)).collect::<BTreeSet<_>>();
                drained.extend(leaving);
                drained.retain(|release| present.contains(release) || releases.find(*release).is_some());
            }
        });
        recording.await?;

        let asked = marking.iter().flat_map(|(process, Workers { returning, leaving })| {
            let origins = leaving.iter().map(|release| Either::Left(process.origin(*release))).chain(returning.iter().map(|release| Either::Right(process.origin(*release)))).collect_vec();
            process.databases().into_iter().map(move |database| (database, origins.clone()))
        });
        let asking = grouped::<_, _, Vec<_>>(asked).into_iter().map(async |(database, origins)| {
            let (leaving, returning): (Vec<_>, Vec<_>) = origins.into_iter().partition_map(convert::identity);
            let open = self.ask(&database, async |connection, schema| schema.drain(connection, &leaving, &returning).await).await;
            (database, open.map(|open| open.into_iter().flat_map(|work| work.origins).collect_vec()).ok_or(leaving))
        });
        let answers = join_all(asking).await.into_iter().collect::<BTreeMap<_, _>>();
        let is_answered = |process: &Process<'_>| process.databases().iter().all(|database| answers.get(database).is_some_and(Result::is_ok));
        let resuming = self.claimed.claim.update(|next| {
            for (process, Workers { returning, .. }) in marking.iter().filter(|(process, _)| is_answered(process)) {
                next.replicas.get_mut(&process.address).into_iter().for_each(|replicas| replicas.drained.retain(|release| !returning.contains(release)));
            }
        });
        resuming.await?;
        Ok(answers.into_values().flat_map(|answer| answer.unwrap_or_else(convert::identity)).collect())
    }

    async fn ask<T>(&self, database: &Database, work: impl AsyncFn(&mut PgConnection, &Schema) -> Result<T, JobsError>) -> Option<T> {
        let asked = self.claimed.with_queues(self.claimed.claim.into(), database, work);
        asked.await.inspect_err(|error| tracing::warn!(%database, %error, "could not ask what its workers handle")).ok()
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

    pub(crate) async fn open_jobs(&self, state: &Snapshot, records: RecordSource<'_>) -> OpenJobs {
        let contents = state.archived().filter_map(|(_, request)| request.work_of::<Contents>());
        let databases = contents.flat_map(|contents| state.received(&contents.app)).collect::<BTreeSet<_>>();
        let asking = databases.iter().map(async |database| {
            let asked = self.with_queues(records, database, async |connection, schema| schema.open_work(connection).await);
            asked.await.inspect_err(|error| tracing::warn!(%database, %error, "could not ask which versions its open jobs need"))
        });
        join_all(asking).await.into_iter().collect()
    }
}

impl Claimed<'_> {
    pub(crate) async fn hand_over(&self, platform: &impl Platform, before: &Snapshot, owner: &Address) {
        let handing = async {
            let state = self.claim.current().await?;
            let former = before.published().filter(|(workload, _)| workload.root() == owner.root()).map(|(_, publication)| publication).collect_vec();
            let is_given = |led: LedRoute<'_>| former.iter().any(|publication| publication.carries(led));
            let taking = self.selected_copies(&state, |process| process.lacks(self, |led| process.address.root() == owner.root() || is_given(led)))?;
            let convergence = Convergence { platform, processes: &taking, .. };
            let publishing = convergence.reconcile(async |copies| {
                let state = copies.claimed.state();
                let (unpublished, _) = copies.publish(&state, &copies.read(&state)).await;
                copies.progress.note(unpublished)?;
                Ok(BTreeMap::new())
            });
            publishing.await?.waiting().map(drop)
        };
        let handed = Box::pin(handing).await;
        handed.unwrap_or_else(|error| tracing::warn!(%owner, %error, "an address that it gave up has no program until the next `apply` or a controller publishes it"));
    }
}

impl Snapshot {
    fn received(&self, app: &App) -> BTreeSet<Database> {
        let requests = app.connections().filter(|connection| connection.request.capabilities().iter().any(|capability| *capability != Capability::Sender));
        let homes = requests.filter_map(|connection| {
            let logical = connection.address();
            self.services.database(self.work_of::<databases::Message>(&logical).map_or(&logical, |message| &message.store))
        });
        homes.collect()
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
