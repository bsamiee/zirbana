use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::app::process::Lifecycle;
use zirbana::errors::grouped;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Producer, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana_docker::ports::lasting;
use zirbana_docker::{DockerError, Project};
use zirbana_jobs::WorkerOrigin;
use zirbana_kubernetes::KubernetesError;
use zirbana_placement::resources::Run;
use zirbana_provisioning::graph;
use zirbana_rollouts::copies::{self, Action, Place, Split, State, Version, Versions, Weight, Workload};
use zirbana_ssh::SshError;
use zirbana_state::StateFailure;
use zirbana_state::records::Revision;

use super::{Awaited, Part, Update, Waiting};
use crate::DeploymentError;
use crate::application::Platform;
use crate::containers::volumes::shared;
use crate::errors::Unsupplied;
use crate::host::ownership::{service_name, version_id};
use crate::host::paths::RESOURCE_PREFIX;
use crate::machines::connections::{Unreached, unreached};
use crate::network::connectivity::callers::Relocation;
use crate::network::ingress::{LedRoute, PublishError};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Target};
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::replicas::{Copies, Member, Replicas, Service};
use crate::state::volumes::StoredVolume;
use crate::state::work::continuity::Database;
use crate::state::work::routes;
use crate::state::work::workloads::Exclusive;

// --- [VALUES] --------------------------------------------------------------------------

static UNKNOWN: Status = Status { .. };
static UNSTARTED: Progress = Progress { .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROGRESS]

#[derive(PartialEq, Eq)]
pub(super) enum Subject {
    Process,
    Place(ComputeTarget),
    Copy(String),
}

pub(super) enum Finding {
    Wait(Subject, Waiting),
    Room(ComputeTarget, Option<usize>),
    Busy(BTreeSet<String>),
    Ports(ComputeTarget, BTreeSet<NonZero<u16>>),
    Claim(DeploymentError),
}

impl Finding {
    pub(super) fn new(on: Option<&ComputeTarget>, error: DeploymentError) -> Self {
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

pub(super) struct Status {
    pub is_down: bool = false,
    pub waits: Vec<(Subject, Waiting)> = Vec::new(),
    pub fitting: BTreeMap<ComputeTarget, Option<usize>> = BTreeMap::new(),
    pub busy: Option<BTreeSet<String>> = None,
}

impl Status {
    pub(super) fn has_ended(&self) -> bool { self.waits.iter().any(|(subject, _)| *subject == Subject::Process) }
    pub(super) fn is_closed(&self, on: &ComputeTarget) -> bool { self.at(on).next().is_some() }
    pub(super) fn is_silent(&self, on: &ComputeTarget) -> bool { self.at(on).contains(&Awaited::Answer) }
    fn copies(&self) -> impl Iterator<Item = &str> { self.waits.iter().filter_map(|(subject, _)| if let Subject::Copy(name) = subject { Some(name.as_str()) } else { None }) }

    fn at(&self, on: &ComputeTarget) -> impl Iterator<Item = Awaited> {
        self.waits.iter().filter(move |(subject, _)| matches!(subject, Subject::Place(place) if place == on)).map(|(_, waiting)| waiting.awaited)
    }
}

pub(super) struct Progress {
    pub processes: BTreeMap<ProcessReference, Status> = BTreeMap::new(),
    pub asked: BTreeSet<String> = BTreeSet::new(),
    pub taken: BTreeMap<ComputeTarget, BTreeSet<NonZero<u16>>> = BTreeMap::new(),
    pub relocations: BTreeMap<String, Relocation> = BTreeMap::new(),
    pub update: Option<Update> = None,
}

impl Progress {
    pub(super) fn new(operator: &Operator<'_>, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<Self, DeploymentError> {
        let restoring = operator.waiting_writers(state)?;
        let is_down = |process: &ProcessReference| state.is_stopped() || restoring.iter().any(|workload| workload.contains(&Address::from(process)));
        Ok(Self { processes: processes.iter().map(|process| (process.clone(), Status { is_down: is_down(process), .. })).collect(), .. })
    }

    pub(super) fn note(&mut self, findings: impl IntoIterator<Item = (ProcessReference, Finding)>) -> Result<(), DeploymentError> {
        for (process, finding) in findings {
            let status = self.processes.entry(process).or_insert(Status { .. });
            match finding {
                Finding::Wait(subject, Waiting { awaited: Awaited::Repair, reason, .. }) if status.is_down => status.waits.push((subject, Waiting::stopping(reason))),
                Finding::Wait(subject, waiting) => status.waits.push((subject, waiting)),
                Finding::Room(on, room) => _ = status.fitting.insert(on, room),
                Finding::Busy(copies) => status.busy = Some(copies),
                Finding::Ports(on, ports) => self.taken.entry(on).or_default().extend(ports),
                Finding::Claim(error) => return Err(error),
            }
        }
        Ok(())
    }
}

// --- [VERSIONS]

pub(super) struct Declared {
    pub run: Run<()>,
    pub protocol: Protocol,
    exclusive: BTreeSet<Exclusive>,
}

impl Declared {
    fn new(state: &Snapshot, reference: &ProcessReference, Contents { app, routes, .. }: &Contents) -> Option<Self> {
        let process = app.process(&reference.process).filter(|process| !process.run.is_task())?;
        let (named, address) = (state.declared.as_deref(), Address::from(reference));
        let is_routed = routes.iter().any(|route| route.target.declared() == Some(&address));
        let is_fixed = !is_routed && !named.is_some_and(|named| named.preview);
        let run = Run::of(process, named.and_then(|named| named.rule(&reference.into())));
        let run = Run { published: run.published.filter(|_| is_fixed), ..run };
        let exclusive = Exclusive::of(&run, |volume| named.is_some_and(|named| named.is_shared(volume)));
        Some(Self { run, protocol: process.protocol(), exclusive })
    }
}

// --- [COPIES]

pub(crate) struct ProcessCopy<'state> {
    pub name: &'state String,
    pub member: &'state Member,
    pub version: Version,
    pub target: Target<'state>,
    pub(super) replacement: Option<copies::Standing>,
    state: State,
    is_reached: bool,
    fitting: Option<Uuid>,
    settled: Option<(Version, Uuid)>,
}

impl ProcessCopy<'_> {
    pub(crate) fn release(&self) -> Uuid { self.fitting.unwrap_or(self.member.release) }
    pub(super) const fn is_foreign(&self) -> bool { self.fitting.is_none() }
    pub(super) fn container(&self) -> &str { self.member.container(self.name) }
    fn is_visited(&self) -> bool { self.is_reached && self.state == State::Serving }
    pub(super) fn ending(&self) -> Option<Step> { self.target.retains_work().then_some(Step::Discard).or_else(|| self.target.is_gone().then_some(Step::Forget)) }

    fn is_updated(&self) -> bool { self.settled.is_some_and(|(_, release)| release == self.member.settings) }
}

// --- [ROUNDS]

#[derive(Clone, Copy)]
pub(super) enum Step {
    Start,
    Resume,
    Adopt { version: Version, applies: bool },
    Confirm,
    Stop,
    Discard,
    Forget,
}

#[derive(Default)]
pub(super) struct Round {
    pub starting: Vec<(ComputeTarget, Version, usize)>,
    pub members: BTreeMap<String, Member>,
    pub drained: BTreeSet<Uuid>,
    pub steps: BTreeMap<String, Step>,
}

// --- [WORKERS]

#[derive(Default)]
pub(super) struct Workers {
    pub returning: BTreeSet<Uuid>,
    pub leaving: BTreeSet<Uuid>,
}

// --- [PROCESSES]

struct Occupancy<'state> {
    target: Target<'state>,
    placed: usize,
    present: usize,
    serving: usize,
}

pub(crate) struct Process<'state> {
    pub state: &'state Snapshot,
    pub(super) status: &'state Status,
    pub reference: &'state ProcessReference,
    pub address: Address,
    pub replicas: &'state Replicas,
    pub copies: BTreeMap<&'state str, ProcessCopy<'state>>,
    pub split: Split,
    pub led: Split,
    pub releases: Versions<Option<ReleaseVersion<'state>>>,
    pub(super) declared: Versions<Option<Declared>>,
    pub is_unchanged: bool,
    progress: &'state Progress,
    places: BTreeMap<&'state ComputeTarget, Occupancy<'state>>,
    desired: usize,
    withheld: BTreeSet<ComputeTarget>,
}

impl<'state> Process<'state> {
    pub(super) fn read(state: &'state Snapshot, reference: &'state ProcessReference, progress: &'state Progress) -> Option<Self> {
        let address = Address::from(reference);
        let replicas = state.replicas.get(&address)?;
        let (split, releases) = state.versions(&reference.app);
        let declared = Versions::from_fn(|version| Declared::new(state, reference, releases[version]?.contents));
        let awaits_version = |volume| state.volumes.declared(volume).is_some_and(StoredVolume::awaits_version);
        let is_declared = declared.both().into_iter().flatten().any(|declared| !declared.run.mounts.values().any(awaits_version));

        let mut taken_over = replicas.members.values().filter(|member| member.fitting(releases.candidate).is_some()).peekable();
        let is_unchanged = taken_over.peek().is_some() && taken_over.all(|member| member.fitting(releases.stable).is_some());
        let (own, other) = match releases.candidate {
            Some(_) if !is_unchanged => (Version::Candidate, Version::Stable),
            Some(_) => (Version::Stable, Version::Stable),
            None => (Version::Stable, Version::Candidate),
        };
        let status = progress.processes.get(reference).unwrap_or(&UNKNOWN);
        let withheld = shared::withheld(state, reference);
        let is_completing = is_unchanged && split == Split::Both(Weight::WHOLE);
        let newest = releases.candidate.or(releases.stable);
        let copies = replicas.members.iter().map(|(name, member)| {
            let version = if member.fitting(releases[own]).is_some() { own } else { other };
            let settled = if is_completing { Version::Candidate } else { version };
            let is_relocated = progress.relocations.get(name).is_some_and(|relocation| *relocation == Relocation::Own || member.fitting(newest).is_some());
            let target = state.target(&member.on);
            let is_new = member.copies.number.is_some() && progress.asked.contains(name);
            let replacement = (!is_new && (is_relocated || member.is_outdated(state))).then(|| match member.copies.number.and(progress.update) {
                Some(update) if update == Update::Recreate || member.service != Service::Serving || target.is_returning() => copies::Standing::Superseded,
                Some(_) if member.may_retry() => copies::Standing::Outdated,
                Some(_) | None => copies::Standing::Current,
            });
            let (fitting, settled) = (member.fitting(releases[version]), member.fitting(releases[settled]).map(|release| (settled, release)));
            let is_reached = target.retains_work() && !withheld.contains(&member.on);
            let planned = match member.service {
                _ if status.is_down || status.is_silent(&member.on) => State::Draining,
                Service::Serving if target.is_returning() => State::Ready,
                Service::Serving => State::Serving,
                Service::Starting { .. } | Service::Leaving { .. } => State::Draining,
                Service::Stopped => State::Stopped,
            };
            (name.as_str(), ProcessCopy { name, member, version, target, replacement, state: planned, is_reached, fitting, settled })
        });
        let placed = replicas.places.iter().filter(|(_, copies)| is_declared && **copies > 0).map(|(on, copies)| (on, *copies)).collect::<BTreeMap<_, _>>();
        let places = placed.keys().copied().chain(replicas.members.values().map(|member| &member.on)).unique().map(|on| {
            let (target, count) = (state.target(on), |copies: fn(&Member) -> usize| replicas.present().filter(|member| member.on == *on).map(copies).sum::<usize>());
            let serving = if target.retains_work() { count(Member::serving) } else { 0 };
            (on, Occupancy { target, placed: placed.get(on).copied().unwrap_or_default(), present: count(|member| member.copies.count()), serving })
        });
        Some(Self {
            state,
            status,
            reference,
            address,
            replicas,
            copies: copies.collect(),
            split,
            led: if is_unchanged { Split::Stable } else { split },
            releases,
            declared,
            is_unchanged,
            progress,
            places: places.collect(),
            desired: if is_declared { replicas.desired.copies } else { 0 },
            withheld,
        })
    }

    pub(crate) fn has_to_stop(&self) -> bool { self.desired > 0 && !self.stands_aside() }
    pub(crate) fn is_short(&self, on: &ComputeTarget) -> bool { self.places.get(on).is_some_and(|place| place.serving < place.placed) }
    pub(crate) fn is_even_beside(&self, on: &ComputeTarget) -> bool { self.places.iter().all(|(other, place)| *other == on || place.serving == place.placed) }
    pub(crate) fn serves(&self, release: Uuid) -> bool { self.copies.values().any(|copy| copy.member.service == Service::Serving && copy.release() == release) }

    pub(crate) fn is_starting(&self) -> bool {
        let is_begun = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Starting { .. }) && copy.target.retains_work();
        self.copies.values().any(is_begun) || self.places.iter().any(|(on, place)| place.serving < place.placed && place.target.accepts_work() && self.unprepared(on).is_none())
    }

    pub(crate) fn unprepared(&self, on: &ComputeTarget) -> Option<Address> {
        let (state, next) = (self.state, self.led.destination());
        let is_present = self.replicas.present().any(|member| member.on == *on && member.fitting(self.releases[next]).is_some());
        let declared = self.declared[next].as_ref().filter(|_| !is_present)?;
        let runtime = match on {
            ComputeTarget::Machine(machine) => Address::from(machine).child(Segment::Runtime),
            ComputeTarget::Cluster(cluster) => cluster.into(),
        };
        let is_prepared = state.record(&runtime).is_some_and(|record| {
            let is_checked = record.latest.as_ref().is_none_or(|request| request.outputs().is_some() || request.action == graph::Action::Check && request.is_open());
            record.outputs().is_some() && is_checked
        });
        let is_mounted = |volume: &StoredVolume| volume.on.contains(on) && on.try_as_machine_ref().is_none_or(|on| state.reaches(volume, on.name()));
        let missing = || declared.run.mounts.values().find(|volume| !state.volumes.declared(volume).is_some_and(is_mounted)).map(Address::from);
        (!is_prepared).then_some(runtime).or_else(missing)
    }

    pub(super) const fn is_undeclared(&self) -> bool { self.releases.candidate.is_none() && self.declared.stable.is_none() }
    pub(super) fn is_former(&self, copy: &ProcessCopy<'_>) -> bool { self.replicas.is_former(copy.member, self.releases.candidate.map(|release| release.release)) }

    pub(super) fn is_unseen(&self) -> bool {
        let is_silent = |copy: &ProcessCopy<'_>| copy.is_reached && copy.member.service == Service::Serving && copy.state == State::Draining;
        !self.status.is_down && !self.is_undeclared() && self.copies.values().any(is_silent) && !self.copies.values().any(ProcessCopy::is_visited)
    }

    pub(super) fn is_settled(&self, operator: &Operator<'_>) -> bool {
        if self.status.is_down {
            return self.copies.is_empty();
        }
        let is_open = self.releases.candidate.is_some();
        let is_current = |copy: &ProcessCopy<'_>| match copy.member.service {
            Service::Starting { .. } | Service::Leaving { .. } => false,
            Service::Stopped => is_open && !copy.is_foreign() && copy.replacement.is_none(),
            Service::Serving => {
                let is_held = copy.replacement.is_none() || copy.member.copies.number.is_some() && !self.stands_aside();
                is_held && copy.member.copies.wanted == copy.member.copies.ready && copy.is_updated()
            }
        };
        let is_through = |copy: &ProcessCopy<'_>| match copy.target.availability {
            Availability::Active | Availability::Cordoned { .. } | Availability::Returning { .. } => is_current(copy),
            Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => true,
            Availability::Absent => false,
        };
        let count = |copies: fn(&Occupancy<'_>) -> usize| self.places.values().map(copies).sum::<usize>();
        let is_met = if is_open { count(|place| place.serving) == count(|place| place.placed) } else { self.places.values().all(|place| place.serving == place.placed) };
        !self.is_undeclared() && self.withheld.is_empty() && is_met && self.copies.values().all(is_through) && self.workers().returning.is_empty() && self.unpublished(operator, None).is_none()
    }

    pub(super) fn deadline(&self, copy: &ProcessCopy<'_>) -> Timestamp {
        copy.member.copies.deadline(self.declared[copy.version].as_ref().map_or(Lifecycle::START_TIMEOUT, |declared| declared.run.keep.start_timeout))
    }

    pub(super) fn counted(&self, on: &ComputeTarget, version: Version) -> Option<&'state String> {
        let is_counted = |copy: &&ProcessCopy<'_>| copy.member.copies.number.is_none() && copy.member.on == *on && copy.version == version && !copy.is_foreign();
        self.copies.values().find(is_counted).map(|copy| copy.name)
    }

    pub(super) fn unmeasured(&self) -> impl Iterator<Item = (&'state ComputeTarget, ReleaseVersion<'state>, &Run<()>)> {
        let next = self.releases[self.led.destination()].zip(self.declared[self.led.destination()].as_ref()).filter(|_| !self.status.is_down && !self.is_even());
        let clusters = self.placed().filter(|(on, _)| matches!(on, ComputeTarget::Cluster(_)) && self.is_open(on));
        clusters.filter_map(move |(on, _)| next.map(|(release, declared)| (on, release, &declared.run)))
    }

    pub(super) fn finding(&self, version: Version, copy: &ProcessCopy<'_>, error: DeploymentError) -> Finding {
        let part = match version {
            _ if self.is_renewing(version) && (copy.member.copies.number.is_none() || copy.replacement.is_none()) => Part::Successor,
            Version::Stable if self.releases.candidate.is_some() => Part::Former,
            Version::Stable | Version::Candidate => Part::Present,
        };
        match Finding::new(Some(&copy.member.on), error) {
            Finding::Wait(Subject::Process, Waiting { awaited: Awaited::Repair, reason, .. }) if part != Part::Present && !self.status.is_down =>
                Finding::Wait(Subject::Copy(copy.name.clone()), Waiting { part, awaited: Awaited::Repair, reason: reason.during(format!("start {part} on {}", copy.member.on)) }),
            finding => finding,
        }
    }

    pub(super) fn workload(&self, platform: &impl Platform) -> Result<Workload<ComputeTarget, String>, DeploymentError> {
        let (next, is_even, surge) = (self.releases[self.led.destination()], self.is_even(), self.surge());
        let is_shared = !is_even && !self.excludes() && self.placed().any(|(on, _)| matches!(on, ComputeTarget::Machine(_)));
        let beside = is_shared.then(|| platform.placement().surge(&self.address, surge, Some(&platform.evidence(self.state)))).transpose()?;
        let places = self.places.iter().filter(|(on, place)| place.target.retains_work() && !self.withheld.contains(**on)).map(|(on, place)| {
            let (on, Occupancy { target, placed, present, serving }) = (*on, place);
            let desired = if (target.accepts_work() || target.is_returning()) && self.is_open(on) { *placed } else { 0 };
            let (is_exclusive, room) = match on {
                ComputeTarget::Machine(_) if self.excludes() => (true, Some(0)),
                ComputeTarget::Machine(_) if is_even => (false, Some(present - serving)),
                ComputeTarget::Machine(_) => (false, Some((present + beside.as_ref().and_then(|beside| beside.on(on)).map_or(0, NonZero::get)).saturating_sub(desired))),
                ComputeTarget::Cluster(_) => {
                    let others = self.replicas.present().filter(|member| member.on == *on && member.fitting(next).is_none()).map(|member| member.copies.count()).sum::<usize>();
                    let fitting = self.status.fitting.get(on).copied().flatten();
                    (fitting == Some(0), fitting.filter(|_| others > 0).map(|fitting| (others + fitting).saturating_sub(desired)))
                }
            };
            (on.clone(), Place { desired, room: if desired == 0 { Some(0) } else { room }, is_exclusive, members: Versions::from_fn(|version| self.members(on, version)) })
        });
        let only = match (&self.declared.candidate, &self.declared.stable) {
            (Some(_), Some(_)) if !self.is_unchanged => None,
            (Some(_), None) => Some(Version::Candidate),
            (_, Some(_)) | (None, None) => Some(Version::Stable),
        };
        Ok(Workload { desired: self.desired, surge, only, places: places.collect() })
    }

    pub(super) fn round(&self, platform: &impl Platform) -> Result<Round, DeploymentError> {
        let now = Timestamp::now();
        let ending = self.copies.values().filter(|copy| self.status.is_down || self.withheld.contains(&copy.member.on));
        let ending = ending.filter(|copy| !copy.member.fits.is_empty() || !matches!(copy.member.service, Service::Leaving { .. })).collect_vec();
        let drained = ending.iter().map(|copy| copy.member.release).collect();
        let ending = ending.into_iter().map(|copy| (copy.name.clone(), Member { fits: BTreeSet::new(), service: Service::Leaving { until: now }, ..copy.member.clone() }));
        if self.status.is_down {
            return Ok(Round { members: ending.collect(), drained, ..Round::default() });
        }
        let workload = self.workload(platform)?;
        let actions = workload.actions(self.split).into_iter().filter_map(|action| match action {
            Action::Start { version: Version::Stable, .. } if self.status.copies().next().is_some() => None,
            Action::Start { place, version } => Some(self.counted(place, version).map_or(action, Action::Resume)),
            action => Some(action),
        });
        let actions = actions.counts();
        let count = |action: Action<'_, ComputeTarget, String>| actions.get(&action).copied().unwrap_or_default();
        let turns = self.copies.values().map(|copy| {
            let (name, member) = (copy.name, copy.member);
            let goes_on = copy.is_reached && !self.status.is_closed(&member.on) && !self.status.copies().contains(&name.as_str());
            let [resumed, drained, stopped] = [Action::Resume(name), Action::Drain(name), Action::Stop(name)].map(count);
            let next = (member.serving() + resumed).saturating_sub(drained);
            let is_scaled = goes_on && next > 0 && next != member.copies.wanted;
            let recorded = match next {
                0 if drained > 0 => Some(Member { service: Service::Leaving { until: member.drained_by(now) }, ..member.clone() }),
                _ => is_scaled.then(|| Member { copies: member.copies.scaled(next, self.deadline(copy)), ..member.clone() }),
            };
            let (is_new, is_counted) = (!self.progress.asked.contains(name), member.copies.number.is_none());
            let is_due = is_scaled || is_new && (resumed > 0 || member.copies.wanted != member.copies.ready && next > 0);
            let is_renewed = is_new && is_counted && member.service == Service::Serving && copy.replacement.is_some() && member.may_retry();
            let step = match member.service {
                _ if !goes_on => None,
                _ if stopped > 0 => Some(Step::Stop),
                _ if is_renewed || is_due && is_counted && member.id.is_none() => Some(Step::Start),
                _ if is_due => Some(Step::Resume),
                Service::Starting { .. } if resumed == 0 => Some(Step::Discard),
                Service::Serving if !copy.is_updated() => copy.settled.map(|(version, _)| Step::Adopt { version, applies: true }),
                Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => None,
            };
            (recorded.map(|member| (name.clone(), member)), step.map(|step| (name.clone(), step)))
        });
        let (members, steps): (Vec<_>, Vec<_>) = turns.unzip();
        let starting = actions.iter().filter_map(|(action, copies)| if let Action::Start { place, version } = action { Some(((*place).clone(), *version, *copies)) } else { None });
        Ok(Round { starting: starting.sorted().collect(), members: members.into_iter().flatten().chain(ending).collect(), drained, steps: steps.into_iter().flatten().collect() })
    }

    pub(super) fn draw(&self, project: &Project, (on, version, copies): (ComputeTarget, Version, usize), next: &Snapshot) -> Vec<(String, Member)> {
        let Some((ReleaseVersion { release, .. }, Declared { run, .. })) = self.releases[version].zip(self.declared[version].as_ref()) else { return Vec::new() };
        let ProcessReference { app, process } = self.reference;
        let both = self.releases.both().into_iter().flatten().filter(|_| self.is_unchanged).map(|release| release.release).collect::<BTreeSet<_>>();
        let starting = |copies: Copies, ports: BTreeMap<_, _>| {
            let member = Member::starting(run, release, on.clone(), copies, ports);
            Member { fits: &both | &member.fits, ..member }
        };
        let ComputeTarget::Machine(machine) = &on else {
            return vec![(format!("{}-{}", service_name(self.reference), version_id(release)), starting(Copies { wanted: copies, ready: 0, .. }, BTreeMap::new()))];
        };
        let is_here = |member: &&Member| member.on == on;
        let own = next.replicas_of(&self.address).members.values().filter(is_here);
        let taken = own.filter(|member| member.service != Service::Stopped || member.release == release).filter_map(|member| member.copies.number).collect::<BTreeSet<_>>();
        let recorded = next.copies().map(|(.., member)| member).filter(is_here).flat_map(|member| member.ports.values().copied());
        let occupied = self.progress.taken.get(&on).into_iter().flatten().copied().chain(recorded).chain(next.services.ports(Some(machine.name())).into_values());
        let mut candidates = lasting(&occupied.collect());
        let members = (1..).filter_map(NonZero::new).filter(|number| !taken.contains(number)).take(copies).map(|number| {
            let fixed = run.published.filter(|_| number == NonZero::<usize>::MIN);
            let ports = run.port.and_then(|port| Some((port, fixed.or_else(|| candidates.next())?))).into_iter().collect();
            let name = format!("{RESOURCE_PREFIX}{project}.app.{}.{process}.{}.{}.{number}", app.name(), machine.name(), release.simple());
            (name, starting(Copies { number: Some(number), wanted: 1, ready: 1, .. }, ports))
        });
        members.collect()
    }

    pub(super) fn looks(&self, platform: &impl Platform) -> BTreeMap<String, Step> {
        let Versions { candidate, stable } = self.releases;
        let is_compared = self.declared.candidate.is_none() || self.copies.values().any(|copy| copy.version == Version::Candidate);
        let is_comparable = |copy: &ProcessCopy<'_>| !copy.is_foreign() && copy.member.fitting(candidate).is_none();
        let has_same_image = |on: &ComputeTarget| [candidate, stable].map(|release| release.and_then(|release| release.images.get(on))).iter().all_equal();
        let has_ended =
            |member: &Member| platform.host_of(&member.on).zip(member.id.as_deref()).is_some_and(|(host, id)| !host.observed.containers.iter().any(|held| held.id == id && held.is_running()));
        let is_unseen = |copy: &ProcessCopy<'_>| copy.target.is_returning() || has_ended(copy.member);
        let steps = self.copies.values().filter(|copy| copy.target.retains_work()).filter_map(|copy| match copy.member.service {
            Service::Serving | Service::Leaving { .. } if is_unseen(copy) => Some((copy.name.clone(), Step::Confirm)),
            Service::Serving if !is_compared && is_comparable(copy) && has_same_image(&copy.member.on) => Some((copy.name.clone(), Step::Adopt { version: Version::Candidate, applies: false })),
            Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => None,
        });
        steps.collect()
    }

    pub(super) fn waits(&self) -> Vec<Waiting> {
        let away = |on: &ComputeTarget, availability: &Availability| Waiting::stated(Part::Present, Awaited::Machine, format_args!("waits for {on}, which is {availability}"));
        if self.status.is_down {
            return self.copies.values().filter(|copy| copy.ending().is_none()).map(|copy| away(&copy.member.on, &copy.target.availability)).collect();
        }
        let begun = self.copies.values().filter(|copy| copy.target.retains_work()).filter_map(|copy| {
            let (member, on) = (copy.member, &copy.member.on);
            let own = if self.is_former(copy) { Part::Former } else { Part::Present };
            let part = if self.is_renewing(copy.version) { Part::Successor } else { own };
            match (member.awaited_until(), member.retry) {
                (Some(until), _) => Some(Waiting::stated(part, Awaited::Time, format_args!("waits for {part} on {on}, which has until {until} to become ready"))),
                (None, _) if copy.replacement.is_none() || member.service != Service::Serving => None,
                (None, Some(retry)) => Some(Waiting::stated(part, Awaited::Repair, format_args!("could not start {part} on {on}, and tries again from {}", retry.after))),
                (None, None) => Some(Waiting::stated(part, Awaited::Release, format_args!("waits for its next release, which starts {part} on {on}, as that one has to stop before"))),
            }
        });
        let missing = self.placed().filter_map(|(on, place)| match &place.target.availability {
            Availability::Active => self.unprepared(on).map(|missing| Waiting::unprepared(on, &missing)),
            Availability::Returning { .. } => None,
            Availability::Cordoned { .. } if place.serving >= place.placed => None,
            availability @ (Availability::Cordoned { .. } | Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. }) => Some(away(on, availability)),
        });
        let (placed, desired) = (self.places.values().map(|place| place.placed).sum::<usize>(), self.desired);
        let short = (placed < desired).then(|| Waiting::stated(Part::Present, Awaited::Place, format_args!("has a place for {placed} of its {desired} copies")));
        begun.chain(missing).chain(short).collect()
    }

    fn routes(&self, version: Version, operator: &Operator<'_>) -> routes::Routes {
        let own = [version, Version::Stable, Version::Candidate].into_iter().find(|version| self.declared[*version].is_some());
        let leading = if self.is_unchanged { Either::Left(self.split.versions().iter().copied()) } else { Either::Right(own.into_iter()) };
        let is_own = |routed: &Addressed| routed.route.target.declared() == Some(&self.address);
        let former = self.releases.stable.filter(|_| self.split.versions().contains(&Version::Stable));
        let former = former.into_iter().flat_map(|release| release.contents.addressed(operator.environment)).filter(|routed| !is_own(routed)).collect_vec();
        let others = || self.state.published().filter(|(workload, _)| workload.root() != self.address.root());
        let is_held = |led: LedRoute<'_>| former.iter().any(|known| LedRoute::from(known).address() == led.address()) || others().any(|(_, publication)| publication.carries(led));
        let routed = leading.filter_map(|version| self.releases[version]).flat_map(|release| release.contents.addressed(operator.environment)).filter(is_own);
        let routed = routed.unique_by(|Addressed { hostname, route, .. }| (hostname.clone(), route.visibility() == Visibility::Public, route.path.clone()));
        operator.answerable(self.state, &routed.filter(|routed| !is_held(routed.into())).collect_vec())
    }

    pub(super) fn lacks(&self, operator: &Operator<'_>, is_meant: impl Fn(LedRoute<'_>) -> bool) -> bool {
        let is_free = |led: LedRoute<'_>| self.state.published().all(|(_, publication)| !publication.carries(led));
        let unpublished = self.unpublished(operator, None).filter(|_| !self.status.is_down).unwrap_or_default();
        unpublished.values().filter(|version| !version.backends.is_empty()).any(|version| version.routes.led().any(|led| is_meant(led) && is_free(led)))
    }

    pub(super) fn unpublished(&self, operator: &Operator<'_>, names: Option<&BTreeMap<Id<{ Kind::Cluster }>, routes::Names>>) -> Option<BTreeMap<Revision, routes::Version>> {
        let publication = self.state.publication(&self.address);
        let known = publication.map_or_default(routes::Publication::names);
        let names = names.unwrap_or(&known);
        let is_fronted = !self.is_undeclared() && !self.state.fronting(&self.address).is_empty();
        let visited = self.visited(operator, is_fronted || !names.is_empty());
        let is_published = match publication {
            Some(publication) => !visited.is_empty() && !publication.is_switching() && !self.state.lacks_fronts(&self.address) && known == *names && publication.split == visited,
            None => names.is_empty() && visited.values().all(|version| version.backends.is_empty()),
        };
        (!is_published).then_some(visited)
    }

    fn visited(&self, operator: &Operator<'_>, is_called: bool) -> BTreeMap<Revision, routes::Version> {
        let serving = self.copies.values().filter(|copy| copy.is_visited()).map(|copy| ((copy.version, copy.release()), [copy]));
        let serving = grouped::<_, _, Vec<_>>(serving);
        let releases = serving.keys().map(|(_, release)| *release).chain(self.releases.both().into_iter().flatten().map(|release| release.release)).collect::<BTreeSet<_>>();
        let answered = |release: Uuid, copies: &[&ProcessCopy<'_>]| {
            let containers = copies.iter().map(|copy| copy.container()).collect::<BTreeSet<_>>();
            let mut published = self.state.publication(&self.address)?.split.iter();
            let (known, _) = published.find(|(_, version)| version.backends.keys().map(String::as_str).eq(containers.iter().copied()))?;
            (known.id == release || !releases.contains(&known.id)).then_some(*known)
        };
        let named = |version: Version, release: Uuid| serving.get(&(version, release)).and_then(|copies| answered(release, copies)).unwrap_or_else(|| self.state.releases.revision(release));
        let count = |copies: &[&ProcessCopy<'_>]| copies.iter().map(|copy| copy.member.copies.serving()).sum::<usize>();
        let all = Versions::from_fn(|version| serving.iter().filter(|((other, _), _)| *other == version).map(|(_, copies)| count(copies)).sum::<usize>());
        let weights = self.split.weights(self.desired, all);
        let shares = serving.iter().filter_map(|((version, release), copies)| {
            let whole = NonZero::<u64>::from(NonZero::<u32>::from(weights[*version]?)).get();
            let part = u32::try_from(whole * count(copies) as u64 / (all[*version] as u64).max(1)).ok().and_then(NonZero::new);
            let backends = copies.iter().map(|copy| (copy.container().to_owned(), copy.member.on.clone())).collect();
            Some((named(*version, *release), routes::Version { weight: part.unwrap_or(NonZero::<u32>::MIN), backends, routes: self.routes(*version, operator) }))
        });
        let vacant = self.led.versions().iter().filter_map(|version| {
            let release = self.releases[*version]?.release;
            Some((named(*version, release), routes::Version { weight: NonZero::<u32>::MIN, routes: self.routes(*version, operator), .. }))
        });
        vacant.chain(shares).filter(|(_, version)| is_called || !version.routes.is_empty()).collect()
    }

    pub(super) fn listener(&self, copy: &ProcessCopy<'_>) -> Option<(NonZero<u16>, Protocol)> {
        let declared = self.declared[copy.version].as_ref().or(self.declared.stable.as_ref()).or(self.declared.candidate.as_ref());
        Some((copy.member.ports.keys().next().copied().or(declared?.run.port)?, declared?.protocol))
    }

    pub(super) fn databases(&self) -> BTreeSet<Database> { self.releases.both().into_iter().flatten().flat_map(|release| self.state.received(&release.contents.app)).collect() }

    pub(super) fn workers(&self) -> Workers {
        let Replicas { members, drained, .. } = self.replicas;
        let working = members.values().filter(|member| matches!(member.service, Service::Starting { .. } | Service::Serving)).map(|member| member.release).collect::<BTreeSet<_>>();
        let leaving = members.values().map(|member| member.release).filter(|release| !working.contains(release)).collect();
        if self.status.is_down || self.databases().is_empty() { Workers::default() } else { Workers { returning: &working & drained, leaving } }
    }

    pub(super) fn origin(&self, release: Uuid) -> WorkerOrigin { WorkerOrigin { process: self.address.to_string(), release: release.to_string() } }

    fn is_renewing(&self, version: Version) -> bool { self.copies.values().any(|copy| copy.member.service == Service::Serving && copy.version == version && copy.replacement.is_some()) }
    fn stands_aside(&self) -> bool { !self.excludes() && self.surge() > 0 }
    fn is_open(&self, on: &ComputeTarget) -> bool { !self.withheld.contains(on) && !self.status.is_closed(on) && self.unprepared(on).is_none() }
    fn placed(&self) -> impl Iterator<Item = (&'state ComputeTarget, &Occupancy<'state>)> { self.places.iter().filter(|(_, place)| place.placed > 0).map(|(on, place)| (*on, place)) }

    fn excludes(&self) -> bool {
        let Versions { candidate, stable } = &self.declared;
        let versions = candidate.as_ref().or(stable.as_ref()).zip(stable.as_ref().or(candidate.as_ref()));
        let is_contended = versions.is_some_and(|(next, former)| !next.exclusive.is_disjoint(&former.exclusive));
        is_contended || self.state.volumes.mounted_by(&self.address).next().is_some()
    }

    fn surge(&self) -> usize {
        let strategy = self.releases.candidate.or(self.releases.stable).and_then(|release| release.contents.strategy());
        strategy.map_or(self.desired, |strategy| strategy.surge(self.desired))
    }

    fn is_even(&self) -> bool {
        self.releases.candidate.is_none()
            && self.copies.values().all(|copy| (copy.member.service != Service::Serving || !copy.is_foreign()) && matches!(copy.replacement, Some(copies::Standing::Current) | None))
            && self.placed().all(|(on, place)| place.target.accepts_work() && self.is_open(on))
    }

    fn members(&self, on: &ComputeTarget, version: Version) -> Vec<copies::Member<String>> {
        let published = self.declared[version].as_ref().and_then(|declared| declared.run.published);
        let has_app_port = |member: &Member| member.ports.values().any(|&port| Some(port) == published);
        let own = self.copies.values().filter(|copy| copy.member.on == *on && copy.version == version);
        let own = own.sorted_by_key(|copy| (has_app_port(copy.member), Reverse((copy.member.since, copy.member.copies.number))));
        let copies = own.flat_map(|copy| {
            let (ready, rest) = match copy.state {
                State::Serving | State::Ready => (copy.member.copies.serving(), State::Draining),
                State::Stopped if copy.replacement != Some(copies::Standing::Superseded) => (0, State::Stopped),
                State::Stopped | State::Draining => (0, State::Draining),
            };
            let is_busy = self.status.busy.as_ref().is_some_and(|busy| busy.contains(copy.name));
            let standing = if copy.is_foreign() { copies::Standing::Superseded } else { copy.replacement.unwrap_or(copies::Standing::Current) };
            let one = |state: State| copies::Member { id: copy.name.clone(), state, standing, is_busy };
            iter::repeat_n(one(copy.state), ready).chain(iter::repeat_n(one(rest), copy.member.copies.count() - ready))
        });
        copies.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn process<'state>(&'state self, reference: &'state ProcessReference) -> Option<Process<'state>> { Process::read(self, reference, &UNSTARTED) }
}

pub(super) fn is_silent(error: &DeploymentError) -> bool {
    error.causes().all(|cause| {
        let is_disconnected = cause.find::<Unreached>().is_some() || cause.find::<SshError>().is_some() || cause.find::<DockerError>().is_some_and(DockerError::is_disconnected);
        let is_unanswered = |failure: &KubernetesError| !matches!(failure, KubernetesError::Pending { .. }) && (failure.is_transient() || failure.status().is_some_and(|status| status.code == 401));
        is_disconnected || cause.find().is_some_and(is_unanswered) || matches!(cause.find(), Some(PublishError::Unattended | PublishError::Unserved { .. }))
    })
}
