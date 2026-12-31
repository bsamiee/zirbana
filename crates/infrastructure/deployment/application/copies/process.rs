use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::app::process::Ready;
use zirbana::reference::{Address, ComputeTarget, ProcessReference, Segment};
use zirbana_docker::DockerError;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::resources::Run;
use zirbana_provisioning::graph;
use zirbana_reverse_proxy::traefik;
use zirbana_rollouts::copies::{self, Action, Place, Split, State, Version, Versions, Weight, Workload};

use super::{Awaited, Finding, Part, Progress, Status, Subject, Update, Waiting};
use crate::DeploymentError;
use crate::application::{ContainerHost, Platform};
use crate::containers::volumes::users;
use crate::network::connectivity::callers::Relocation;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause, Target};
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::replicas::{Member, Replicas, Service};
use crate::state::volumes::StoredVolume;
use crate::state::work::workloads::Exclusive;

// --- [VALUES] --------------------------------------------------------------------------

static UNKNOWN: Status = Status { .. };

static UNSTARTED: Progress = Progress { .. };

// --- [TYPES] ---------------------------------------------------------------------------

// --- [VERSIONS]

pub(super) struct Declared {
    pub run: Run<()>,
    pub protocol: traefik::Protocol,
    exclusive: BTreeSet<Exclusive>,
}

impl Declared {
    fn new(state: &Snapshot, reference: &ProcessReference, Contents { app, routes, .. }: &Contents) -> Option<Self> {
        let process = app.process(&reference.process).filter(|process| !process.run.is_task())?;
        let (named, address) = (state.declared.as_deref(), Address::from(reference));
        let is_routed = routes.iter().any(|route| route.target.declared() == Some(&address));
        let is_fixed = !is_routed && !named.is_some_and(|named| named.preview);
        let run = Run::of(app, reference.clone(), &named.map_or_else(|| process.clone(), |named| named.sized(reference, process)));
        let protocol = match process.protocol() {
            Protocol::Http1 => traefik::Protocol::Http1,
            Protocol::Http2 => traefik::Protocol::Http2,
        };
        let run = Run { published: run.published.filter(|_| is_fixed), ..run };
        let exclusive = Exclusive::of(run.published, run.gpus, run.mounts.values().filter(|volume| !named.is_some_and(|named| named.is_shared(volume))));
        Some(Self { run, protocol, exclusive })
    }
}

// --- [COPIES]

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Replacement {
    Withheld,
    Beside,
    Due,
}

pub(crate) struct ProcessCopy<'state> {
    pub name: &'state String,
    pub member: &'state Member,
    pub version: Version,
    pub target: Target<'state>,
    pub(super) replacement: Option<Replacement>,
    state: State,
    is_reached: bool,
    fitting: Option<Uuid>,
    settled: Option<(Version, Uuid)>,
}

impl ProcessCopy<'_> {
    pub(super) const fn is_foreign(&self) -> bool { self.fitting.is_none() }

    pub(super) fn container(&self) -> &str { self.member.container(self.name) }

    pub(crate) fn release(&self) -> Uuid { self.fitting.unwrap_or(self.member.release) }

    pub(super) fn is_visited(&self) -> bool { self.is_reached && self.state == State::Serving }

    fn is_updated(&self) -> bool { self.settled.is_some_and(|(_, release)| release == self.member.settings) }

    pub(super) fn ending(&self) -> Option<Step> { self.target.retains_work().then_some(Step::Discard).or_else(|| self.target.is_gone().then_some(Step::Forget)) }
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

impl Round {
    pub(super) const fn is_empty(&self) -> bool { self.starting.is_empty() && self.members.is_empty() && self.steps.is_empty() }
}

// --- [PROCESSES]

struct Standing<'state> {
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
    places: BTreeMap<&'state ComputeTarget, Standing<'state>>,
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
        let withheld = users::withheld(state, reference);
        let is_completing = is_unchanged && split == Split::Both(Weight::WHOLE);
        let newest = releases.candidate.or(releases.stable);
        let copies = replicas.members.iter().map(|(name, member)| {
            let version = if member.fitting(releases[own]).is_some() { own } else { other };
            let settled = if is_completing { Version::Candidate } else { version };
            let is_relocated = progress.relocations.get(name).is_some_and(|relocation| *relocation == Relocation::Own || member.fitting(newest).is_some());
            let target = state.target(&member.on);
            let is_new = member.copies.number.is_some() && progress.asked.contains(name);
            let replacement = (!is_new && (is_relocated || member.is_outdated(state))).then(|| match member.copies.number.and(progress.update) {
                Some(update) if update == Update::Recreate || member.service != Service::Serving || target.is_returning() => Replacement::Due,
                Some(_) if member.may_retry() => Replacement::Beside,
                Some(_) | None => Replacement::Withheld,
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
            (on, Standing { target, placed: placed.get(on).copied().unwrap_or_default(), present: count(|member| member.copies.count()), serving })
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

    // --- [VERSIONS]

    pub(super) const fn is_undeclared(&self) -> bool { self.releases.candidate.is_none() && self.declared.stable.is_none() }

    pub(super) fn deadline(&self, copy: &ProcessCopy<'_>) -> Timestamp {
        copy.member.copies.deadline(self.declared[copy.version].as_ref().map_or(Ready::within(), |declared| declared.run.keep.starts_within()))
    }

    pub(super) fn counted(&self, on: &ComputeTarget, version: Version) -> Option<&'state String> {
        let is_counted = |copy: &&ProcessCopy<'_>| copy.member.copies.number.is_none() && copy.member.on == *on && copy.version == version && !copy.is_foreign();
        self.copies.values().find(is_counted).map(|copy| copy.name)
    }

    pub(super) fn is_former(&self, copy: &ProcessCopy<'_>) -> bool { self.replicas.is_former(copy.member, self.releases.candidate.map(|release| release.release)) }

    fn is_renewing(&self, version: Version) -> bool { self.copies.values().any(|copy| copy.member.service == Service::Serving && copy.version == version && copy.replacement.is_some()) }

    // --- [PLACES]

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

    fn stands_aside(&self) -> bool { !self.excludes() && self.surge() > 0 }

    pub(crate) fn has_to_stop(&self) -> bool { self.desired > 0 && !self.stands_aside() }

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

    fn is_open(&self, on: &ComputeTarget) -> bool { !self.withheld.contains(on) && !self.status.is_closed(on) && self.unprepared(on).is_none() }

    fn placed(&self) -> impl Iterator<Item = (&'state ComputeTarget, &Standing<'state>)> { self.places.iter().filter(|(_, place)| place.placed > 0).map(|(on, place)| (*on, place)) }

    pub(crate) fn is_short(&self, on: &ComputeTarget) -> bool { self.places.get(on).is_some_and(|place| place.serving < place.placed) }

    pub(crate) fn is_even_beside(&self, on: &ComputeTarget) -> bool { self.places.iter().all(|(other, place)| *other == on || place.serving == place.placed) }

    fn is_even(&self) -> bool {
        self.releases.candidate.is_none()
            && self.copies.values().all(|copy| (copy.member.service != Service::Serving || !copy.is_foreign()) && matches!(copy.replacement, Some(Replacement::Withheld) | None))
            && self.placed().all(|(on, place)| place.target.accepts_work() && self.is_open(on))
    }

    pub(super) fn unmeasured(&self) -> impl Iterator<Item = (&'state ComputeTarget, ReleaseVersion<'state>, &Run<()>)> {
        let next = self.releases[self.led.destination()].zip(self.declared[self.led.destination()].as_ref()).filter(|_| !self.status.is_down && !self.is_even());
        let clusters = self.placed().filter(|(on, _)| matches!(on, ComputeTarget::Cluster(_)) && self.is_open(on));
        clusters.filter_map(move |(on, _)| next.map(|(release, declared)| (on, release, &declared.run)))
    }

    // --- [PLANNING]

    pub(super) fn is_unseen(&self) -> bool {
        let is_silent = |copy: &ProcessCopy<'_>| copy.is_reached && copy.member.service == Service::Serving && copy.state == State::Draining;
        !self.status.is_down && !self.is_undeclared() && self.copies.values().any(is_silent) && !self.copies.values().any(ProcessCopy::is_visited)
    }

    fn members(&self, on: &ComputeTarget, version: Version) -> Vec<copies::Member<String>> {
        let published = self.declared[version].as_ref().and_then(|declared| declared.run.published);
        let has_app_port = |member: &Member| member.ports.values().any(|&port| Some(port) == published);
        let own = self.copies.values().filter(|copy| copy.member.on == *on && copy.version == version);
        let own = own.sorted_by_key(|copy| (has_app_port(copy.member), Reverse((copy.member.since, copy.member.copies.number))));
        let copies = own.flat_map(|copy| {
            let is_due = copy.replacement == Some(Replacement::Due);
            let (ready, rest) = match copy.state {
                State::Serving | State::Ready => (copy.member.copies.serving(), State::Draining),
                State::Stopped if !is_due => (0, State::Stopped),
                State::Stopped | State::Draining => (0, State::Draining),
            };
            let is_busy = self.status.busy.as_ref().is_some_and(|busy| busy.contains(copy.name));
            let standing = match copy.replacement {
                _ if copy.is_foreign() => copies::Standing::Superseded,
                Some(Replacement::Due) => copies::Standing::Superseded,
                Some(Replacement::Beside) => copies::Standing::Outdated,
                Some(Replacement::Withheld) | None => copies::Standing::Current,
            };
            let one = |state: State| copies::Member { id: copy.name.clone(), state, standing, is_busy };
            iter::repeat_n(one(copy.state), ready).chain(iter::repeat_n(one(rest), copy.member.copies.count() - ready))
        });
        copies.collect()
    }

    pub(super) fn workload(&self, beside: Option<&Assignment>) -> Workload<ComputeTarget, String> {
        let (next, is_even) = (self.releases[self.led.destination()], self.is_even());
        let places = self.places.iter().filter(|(on, place)| place.target.retains_work() && !self.withheld.contains(**on)).map(|(on, place)| {
            let (on, Standing { target, placed, present, serving }) = (*on, place);
            let (is_exclusive, fitting) = match on {
                ComputeTarget::Machine(_) => (self.excludes(), None),
                ComputeTarget::Cluster(_) => (self.status.fitting.get(on) == Some(&Some(0)), self.status.fitting.get(on).copied().flatten()),
            };
            let others = || self.replicas.present().filter(|member| member.on == *on && member.fitting(next).is_none()).map(|member| member.copies.count()).sum::<usize>();
            let desired = if (target.accepts_work() || target.is_returning()) && self.is_open(on) { *placed } else { 0 };
            let room = match on {
                _ if desired == 0 => Some(0),
                ComputeTarget::Cluster(_) => fitting.map(|fitting| (others(), fitting)).filter(|(others, _)| *others > 0).map(|(others, fitting)| (others + fitting).saturating_sub(desired)),
                ComputeTarget::Machine(_) if is_exclusive => Some(0),
                ComputeTarget::Machine(_) if is_even => Some(present - serving),
                ComputeTarget::Machine(_) => Some((present + beside.and_then(|beside| beside.on(on)).map_or(0, NonZero::get)).saturating_sub(desired)),
            };
            (on.clone(), Place { desired, room, is_exclusive, members: Versions::from_fn(|version| self.members(on, version)) })
        });
        let only = match (&self.declared.candidate, &self.declared.stable) {
            (Some(_), Some(_)) if !self.is_unchanged => None,
            (Some(_), None) => Some(Version::Candidate),
            (_, Some(_)) | (None, None) => Some(Version::Stable),
        };
        Workload { desired: self.desired, surge: self.surge(), only, places: places.collect() }
    }

    pub(super) fn measured(&self, platform: &impl Platform) -> Result<Workload<ComputeTarget, String>, DeploymentError> {
        let is_shared = !self.excludes() && !self.is_even() && self.placed().any(|(on, _)| matches!(on, ComputeTarget::Machine(_)));
        let beside = if is_shared { platform.placement().surge(&self.address, self.surge(), Some(&platform.evidence(self.state)))? } else { None };
        Ok(self.workload(beside.as_ref()))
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
        let workload = self.measured(platform)?;
        let actions = workload.actions(self.split).into_iter().filter_map(|action| match action {
            Action::Start { version: Version::Stable, .. } if self.status.copies().next().is_some() => None,
            Action::Start { place, version } => Some(self.counted(place, version).map_or(action, Action::Resume)),
            action => Some(action),
        });
        let actions = actions.counts();
        let count = |action: Action<'_, ComputeTarget, String>| actions.get(&action).copied().unwrap_or_default();
        let turns = self.copies.values().map(|copy| {
            let (name, member, goes_on) = (copy.name, copy.member, self.may_go_on(copy));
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

    fn may_go_on(&self, copy: &ProcessCopy<'_>) -> bool { copy.is_reached && !self.status.is_closed(&copy.member.on) && !self.status.copies().contains(&copy.name.as_str()) }

    pub(super) fn looks(&self, platform: &impl Platform) -> BTreeMap<String, Step> {
        let Versions { candidate, stable } = self.releases;
        let is_compared = self.declared.candidate.is_none() || self.copies.values().any(|copy| copy.version == Version::Candidate);
        let is_comparable = |copy: &ProcessCopy<'_>| !copy.is_foreign() && copy.member.fitting(candidate).is_none();
        let has_same_image = |on: &ComputeTarget| [candidate, stable].map(|release| release.and_then(|release| release.images.get(on))).iter().all_equal();
        let is_running = |host: &ContainerHost<'_>, id: &str| host.observed.containers.iter().any(|held| held.id == id && held.is_running());
        let has_ended = |member: &Member| platform.host_of(&member.on).zip(member.id.as_deref()).is_some_and(|(host, id)| !is_running(&host, id));
        let is_unseen = |copy: &ProcessCopy<'_>| copy.target.is_returning() || has_ended(copy.member);
        let steps = self.copies.values().filter(|copy| copy.target.retains_work()).filter_map(|copy| match copy.member.service {
            Service::Serving | Service::Leaving { .. } if is_unseen(copy) => Some((copy.name.clone(), Step::Confirm)),
            Service::Serving if !is_compared && is_comparable(copy) && has_same_image(&copy.member.on) => Some((copy.name.clone(), Step::Adopt { version: Version::Candidate, applies: false })),
            Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => None,
        });
        steps.collect()
    }

    // --- [ANSWERS]

    pub(super) fn waits(&self) -> Vec<Waiting> {
        let away = |on: &ComputeTarget, availability: &Availability| Waiting::stated(Part::Present, Awaited::Machine, format_args!("waits for {on}, which is {availability}"));
        if self.status.is_down {
            return self.copies.values().filter(|copy| copy.ending().is_none()).map(|copy| away(&copy.member.on, &copy.target.availability)).collect();
        }
        let begun = self.copies.values().filter(|copy| copy.target.retains_work()).filter_map(|copy| {
            let (member, on) = (copy.member, &copy.member.on);
            let part = if self.is_renewing(copy.version) {
                Part::Successor
            } else if self.is_former(copy) {
                Part::Former
            } else {
                Part::Present
            };
            match (member.awaited_until(), member.retry) {
                (Some(until), _) => Some(Waiting::stated(part, Awaited::Time, format_args!("waits for {part} on {on}, which has until {until} to become ready"))),
                (None, _) if copy.replacement.is_none() || member.service != Service::Serving => None,
                (None, Some(retry)) => Some(Waiting::stated(part, Awaited::Repair, format_args!("could not start {part} on {on}, and tries again from {}", retry.after))),
                (None, None) => Some(Waiting::stated(part, Awaited::Release, format_args!("waits for its next release, which starts {part} on {on}, as that one has to stop before"))),
            }
        });
        let missing = self.placed().filter_map(|(on, place)| match &place.target.availability {
            Availability::Active => self.unprepared(on).map(|missing| Waiting::unprepared(on, &missing)),
            Availability::Cordoned { cause: Cause::Return, .. } => None,
            Availability::Cordoned { .. } if place.serving >= place.placed => None,
            availability @ (Availability::Cordoned { .. } | Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. }) => Some(away(on, availability)),
        });
        let (placed, desired) = (self.places.values().map(|place| place.placed).sum::<usize>(), self.desired);
        let short = (placed < desired).then(|| Waiting::stated(Part::Present, Awaited::Place, format_args!("has a place for {placed} of its {desired} copies")));
        begun.chain(missing).chain(short).collect()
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
            Availability::Active | Availability::Cordoned { .. } => is_current(copy),
            Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => true,
            Availability::Absent => false,
        };
        let count = |copies: fn(&Standing<'_>) -> usize| self.places.values().map(copies).sum::<usize>();
        let is_met = if is_open { count(|place| place.serving) == count(|place| place.placed) } else { self.places.values().all(|place| place.serving == place.placed) };
        !self.is_undeclared() && self.withheld.is_empty() && is_met && self.copies.values().all(is_through) && self.workers().returning.is_empty() && self.is_published(operator)
    }

    pub(crate) fn serves(&self, release: Uuid) -> bool { self.copies.values().any(|copy| copy.member.service == Service::Serving && copy.release() == release) }

    pub(crate) fn is_starting(&self) -> bool {
        let is_begun = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Starting { .. }) && copy.target.retains_work();
        self.copies.values().any(is_begun) || self.places.iter().any(|(on, place)| place.serving < place.placed && place.target.accepts_work() && self.unprepared(on).is_none())
    }

    pub(super) fn is_left(&self) -> bool {
        let has_left = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Leaving { .. } | Service::Stopped) || copy.target.availability == Availability::Absent;
        self.is_undeclared() || self.copies.values().any(has_left)
    }

    // --- [SETBACKS]

    pub(super) fn drawn_port(&self, member: &Member, error: &DeploymentError) -> Option<NonZero<u16>> {
        let port = error.find().and_then(DockerError::allocated_port)?;
        let is_stated = self.declared.both().into_iter().flatten().any(|declared| declared.run.published == Some(port));
        (!is_stated && member.ports.values().contains(&port)).then_some(port)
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
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Snapshot {
    pub(crate) fn process<'state>(&'state self, reference: &'state ProcessReference) -> Option<Process<'state>> { Process::read(self, reference, &UNSTARTED) }
}
