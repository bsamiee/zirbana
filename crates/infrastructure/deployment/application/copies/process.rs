use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::api::Protocol;
use zirbana::app::process::Ready;
use zirbana::declaration::Lookup;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana_docker::DockerError;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::resources::Run;
use zirbana_provisioning::graph;
use zirbana_provisioning::record::Record;
use zirbana_reverse_proxy::traefik;
use zirbana_rollouts::copies::{self, Action, Members, Place, Split, State, Version, Versions, Weight, Workload};

use super::{Progress, Renewal, Setback, Status, Update, Waiting};
use crate::DeploymentError;
use crate::application::{Platform, Resumed};
use crate::containers::volumes::users;
use crate::network::connectivity::callers::Relocation;
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::availability::{Availability, Cause};
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::replicas::{Copies, Member, Replicas, Retry, Service};
use crate::state::volumes::NamedVolume;
use crate::state::work::workloads::{Exclusive, Generation};

// --- [VALUES] --------------------------------------------------------------------------

static UNKNOWN: Status = Status { .. };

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

pub(super) struct ProcessCopy<'state> {
    pub name: &'state String,
    pub member: &'state Member,
    pub version: Version,
    pub availability: Availability,
    pub replacement: Option<Replacement>,
    fitting: Option<Uuid>,
    settled: Option<(Version, Uuid)>,
}

impl ProcessCopy<'_> {
    pub(super) const fn is_foreign(&self) -> bool { self.fitting.is_none() }

    pub(super) fn container(&self) -> &str { self.member.container(self.name) }

    pub(super) fn release(&self) -> Uuid { self.fitting.unwrap_or(self.member.release) }

    fn is_updated(&self) -> bool { self.settled.is_some_and(|(_, release)| release == self.member.settings) }

    fn ready(&self) -> usize { if self.member.service == Service::Serving { self.member.copies.ready() } else { 0 } }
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

pub(super) enum Change {
    Scaled { copies: usize, until: Timestamp },
    Leaving { until: Timestamp },
    Ending,
    Started { copy: Resumed, until: Option<Timestamp> },
    Fitting { release: Uuid, given: Option<BTreeSet<Generation>> },
    Unfitting { release: Uuid },
    Unscaled,
    Postponed,
    Stopped,
    Removed,
}

#[derive(Default)]
pub(super) struct Round {
    pub starting: Vec<(ComputeTarget, Version, usize)>,
    pub changes: BTreeMap<String, Change>,
    pub steps: BTreeMap<String, Step>,
}

impl Round {
    pub(super) const fn is_empty(&self) -> bool { self.starting.is_empty() && self.changes.is_empty() && self.steps.is_empty() }

    pub(super) fn has_leaving(&self) -> bool { self.changes.values().any(|change| matches!(change, Change::Leaving { .. })) }
}

// --- [PROCESSES]

pub(super) struct Process<'state> {
    pub state: &'state Snapshot,
    pub status: &'state Status,
    pub reference: &'state ProcessReference,
    pub address: Address,
    pub replicas: &'state Replicas,
    pub copies: BTreeMap<&'state str, ProcessCopy<'state>>,
    pub split: Split,
    pub led: Split,
    pub releases: Versions<Option<ReleaseVersion<'state>>>,
    pub declared: Versions<Option<Declared>>,
    pub is_unchanged: bool,
    progress: &'state Progress,
    placed: BTreeMap<&'state ComputeTarget, usize>,
    desired: usize,
    withheld: BTreeSet<ComputeTarget>,
}

impl<'state> Process<'state> {
    pub(super) fn read(state: &'state Snapshot, reference: &'state ProcessReference, progress: &'state Progress) -> Option<Self> {
        let address = Address::from(reference);
        let replicas = state.replicas.get(&address)?;
        let (split, releases) = state.versions(&reference.app);
        let declared = Versions::from_fn(|version| Declared::new(state, reference, releases[version]?.contents));
        let is_declared = declared.both().into_iter().flatten().any(|declared| state.volumes.unpublished(declared.run.mounts.values()).is_none());

        let mut taken_over = replicas.members.values().filter(|member| member.fitting(releases.candidate).is_some()).peekable();
        let is_unchanged = taken_over.peek().is_some() && taken_over.all(|member| member.fitting(releases.stable).is_some());
        let (own, other) = match releases.candidate {
            Some(_) if !is_unchanged => (Version::Candidate, Version::Stable),
            Some(_) => (Version::Stable, Version::Stable),
            None => (Version::Stable, Version::Candidate),
        };
        let is_completing = is_unchanged && split == Split::Both(Weight::WHOLE);
        let newest = releases.candidate.or(releases.stable);
        let copies = replicas.members.iter().map(|(name, member)| {
            let version = if member.fitting(releases[own]).is_some() { own } else { other };
            let settled = if is_completing { Version::Candidate } else { version };
            let is_relocated = progress.relocations.get(name).is_some_and(|relocation| *relocation == Relocation::Own || member.fitting(newest).is_some());
            let availability = state.availability_of(&member.on);
            let is_new = member.copies.number().is_some() && progress.asked.contains(name);
            let replacement = (!is_new && (is_relocated || member.is_outdated(state))).then(|| match member.copies.number().and(progress.update) {
                Some(update) if update == Update::Recreate || member.service != Service::Serving || availability.is_returning() => Replacement::Due,
                Some(_) if member.may_retry() => Replacement::Beside,
                Some(_) | None => Replacement::Withheld,
            });
            let (fitting, settled) = (member.fitting(releases[version]), member.fitting(releases[settled]).map(|release| (settled, release)));
            (name.as_str(), ProcessCopy { name, member, version, availability, replacement, fitting, settled })
        });
        let placed = replicas.places.iter().filter(|(_, copies)| is_declared && **copies > 0).map(|(on, copies)| (on, *copies));
        Some(Self {
            state,
            status: progress.processes.get(reference).unwrap_or(&UNKNOWN),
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
            placed: placed.collect(),
            desired: if is_declared { replicas.desired.copies } else { 0 },
            withheld: users::withheld(state, reference),
        })
    }

    // --- [VERSIONS]

    pub(super) const fn is_undeclared(&self) -> bool { self.releases.candidate.is_none() && self.declared.stable.is_none() }

    pub(super) fn deadline(&self, copy: &ProcessCopy<'_>) -> Timestamp {
        copy.member.copies.deadline(self.declared[copy.version].as_ref().map_or(Ready::within(), |declared| declared.run.keep.starts_within()))
    }

    pub(super) fn counted(&self, on: &ComputeTarget, version: Version) -> Option<&'state String> {
        let is_counted = |copy: &&ProcessCopy<'_>| matches!(copy.member.copies, Copies::Counted { .. }) && copy.member.on == *on && copy.version == version && !copy.is_foreign();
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

    pub(super) fn has_to_stop(&self) -> bool { self.desired > 0 && !self.stands_aside() }

    fn serving(&self) -> BTreeMap<&'state ComputeTarget, usize> {
        let serving = self.copies.values().filter(|copy| copy.member.service == Service::Serving && copy.availability.retains_work());
        serving.map(|copy| (&copy.member.on, copy.ready())).into_grouping_map().sum().into_iter().collect()
    }

    pub(super) fn unprepared(&self, on: &ComputeTarget) -> Option<Address> {
        let (state, next) = (self.state, self.led.destination());
        let is_present = self.replicas.present().any(|member| member.on == *on && member.fitting(self.releases[next]).is_some());
        let declared = self.declared[next].as_ref().filter(|_| !is_present)?;
        let runtime = match on {
            ComputeTarget::Machine(machine) => Address::from(machine).child(Segment::Runtime),
            ComputeTarget::Cluster(cluster) => cluster.into(),
        };
        let is_prepared = state.record(&runtime).is_some_and(|record| {
            let is_checked = record.latest.as_ref().is_none_or(|request| request.outputs().is_some() || request.action == graph::Action::Check && request.outcome.is_none());
            record.outputs().is_some() && is_checked
        });
        let stands = |volume: &NamedVolume| on.try_as_machine_ref().zip(volume.shared()).is_none_or(|(machine, (filesystem, _))| state.is_mounted(filesystem, machine.name()));
        let is_mounted = |volume: &Id<{ Kind::Volume }>| state.volumes.named.get(volume).is_some_and(|volume| volume.on.contains(on) && stands(volume));
        let missing = || declared.run.mounts.values().find(|volume| !is_mounted(volume)).map(Address::from);
        (!is_prepared).then_some(runtime).or_else(missing)
    }

    fn is_open(&self, on: &ComputeTarget) -> bool { !self.withheld.contains(on) && !self.status.obstacles.contains_key(on) && self.unprepared(on).is_none() }

    fn is_even(&self) -> bool {
        self.releases.candidate.is_none()
            && self.copies.values().all(|copy| (copy.member.service != Service::Serving || !copy.is_foreign()) && matches!(copy.replacement, Some(Replacement::Withheld) | None))
            && self.placed.keys().all(|on| self.state.availability_of(on).accepts_work() && self.is_open(on))
    }

    pub(super) fn unmeasured(&self) -> impl Iterator<Item = (&'state ComputeTarget, ReleaseVersion<'state>, &Run<()>)> {
        let next = self.releases[self.led.destination()].zip(self.declared[self.led.destination()].as_ref()).filter(|_| !self.status.is_down && !self.is_even());
        let clusters = self.placed.keys().filter(|on| matches!(on, ComputeTarget::Cluster(_)) && self.is_open(on));
        clusters.filter_map(move |on| next.map(|(release, declared)| (*on, release, &declared.run)))
    }

    fn room(&self, platform: &impl Platform) -> Result<BTreeMap<ComputeTarget, Option<usize>>, DeploymentError> {
        let (next, serving) = (self.releases[self.led.destination()], self.serving());
        let count = |is_met: &dyn Fn(&Member) -> bool| self.replicas.present().filter(|member| is_met(member)).map(|member| (&member.on, member.copies.count())).into_grouping_map().sum();
        let (present, others) = (count(&|_| true), count(&|member| member.fitting(next).is_none()));
        let (clusters, machines): (Vec<_>, Vec<_>) = self.placed.iter().map(|(on, copies)| (*on, *copies)).partition(|(on, _)| matches!(on, ComputeTarget::Cluster(_)));
        let clusters = clusters.into_iter().map(|(on, copies)| {
            let fitting = others.get(on).filter(|others| **others > 0).zip(self.status.fitting.get(on).copied().flatten());
            (on.clone(), fitting.map(|(others, fitting)| (others + fitting).saturating_sub(copies)))
        });
        let present = |on: &ComputeTarget| present.get(on).copied().unwrap_or_default();
        let machines = match (machines.is_empty() || self.excludes(), self.is_even()) {
            (true, _) => BTreeMap::new(),
            (false, true) => machines.into_iter().map(|(on, _)| (on.clone(), Some(present(on) - serving.get(on).copied().unwrap_or_default()))).collect(),
            (false, false) => {
                let running = self.state.replicas.iter().map(|(process, replicas)| {
                    let present = replicas.present().map(|member| (member.on.clone(), member.copies.count())).into_grouping_map().sum();
                    (process.clone(), present.into_iter().collect::<Assignment>())
                });
                let evidence = platform.evidence();
                let assigned = self.state.replicas.iter().map(|(process, replicas)| (process.clone(), Assignment(replicas.places.clone()))).collect();
                let evidence = Evidence { running: evidence.running.into_iter().chain(running).collect(), assigned, ..evidence };
                let beside = platform.placement().surge(&self.address, self.surge(), &evidence)?.unwrap_or_default();
                machines.into_iter().map(|(on, copies)| (on.clone(), Some((present(on) + beside.on(on).map_or(0, NonZero::get)).saturating_sub(copies)))).collect()
            }
        };
        Ok(clusters.chain(machines).collect())
    }

    // --- [PLANNING]

    fn state_of(&self, copy: &ProcessCopy<'_>) -> State {
        match copy.member.service {
            _ if self.status.is_down || self.status.is_silent(&copy.member.on) => State::Draining,
            Service::Serving if copy.availability.is_returning() => State::Ready,
            Service::Serving => State::Serving,
            Service::Starting { .. } | Service::Leaving { .. } => State::Draining,
            Service::Stopped => State::Stopped,
        }
    }

    pub(super) fn is_visited(&self, copy: &ProcessCopy<'_>) -> bool { copy.availability.retains_work() && !self.withheld.contains(&copy.member.on) && self.state_of(copy) == State::Serving }

    pub(super) fn is_unseen(&self) -> bool {
        let is_unseen = |copy: &ProcessCopy<'_>| {
            let has_served = copy.member.service == Service::Serving && copy.availability.retains_work() && !copy.availability.is_returning();
            has_served && !self.withheld.contains(&copy.member.on) && self.status.is_silent(&copy.member.on)
        };
        !self.status.is_down && !self.is_undeclared() && self.copies.values().any(is_unseen) && !self.copies.values().any(|copy| self.is_visited(copy))
    }

    fn members(&self, on: &ComputeTarget, version: Version) -> Members<String> {
        let published = self.declared[version].as_ref().and_then(|declared| declared.run.published);
        let has_app_port = |member: &Member| member.ports.values().any(|&port| Some(port) == published);
        let own = self.copies.values().filter(|copy| copy.member.on == *on && copy.version == version);
        let own = own.sorted_by_key(|copy| (has_app_port(copy.member), Reverse((copy.member.since, copy.member.copies.number()))));
        let copies = own.flat_map(|copy| {
            let (state, is_due) = (self.state_of(copy), copy.replacement == Some(Replacement::Due));
            let (ready, rest) = match state {
                State::Serving | State::Ready => (copy.member.copies.ready(), State::Draining),
                State::Stopped if !is_due => (0, State::Stopped),
                State::Stopped | State::Draining => (0, State::Draining),
            };
            let is_busy = self.progress.busy.get().is_some_and(|busy| busy.contains(copy.name));
            let one = |state: State| copies::Member { id: copy.name.clone(), state, is_busy, is_superseded: copy.is_foreign() || is_due };
            iter::repeat_n(one(state), ready).chain(iter::repeat_n(one(rest), copy.member.copies.count() - ready))
        });
        Members::Each(copies.collect())
    }

    pub(super) fn workload(&self, room: &BTreeMap<ComputeTarget, Option<usize>>) -> Workload<ComputeTarget, String> {
        let targets = self.placed.keys().copied().chain(self.copies.values().map(|copy| &copy.member.on)).filter(|on| !self.withheld.contains(on)).collect::<BTreeSet<_>>();
        let reached = targets.into_iter().map(|on| (on, self.state.availability_of(on))).filter(|(_, availability)| availability.retains_work());
        let places = reached.map(|(on, availability)| {
            let accepts_copies = (availability.accepts_work() || availability.is_returning()) && self.is_open(on);
            let (desired, room) = if accepts_copies { (self.placed.get(on).copied().unwrap_or_default(), room.get(on).copied().unwrap_or(Some(0))) } else { (0, Some(0)) };
            let is_exclusive = match on {
                ComputeTarget::Machine(_) => self.excludes(),
                ComputeTarget::Cluster(_) => self.status.fitting.get(on) == Some(&Some(0)),
            };
            (on.clone(), Place { desired, room, is_exclusive, members: Versions::from_fn(|version| self.members(on, version)) })
        });
        let only = match (&self.declared.candidate, &self.declared.stable) {
            (Some(_), Some(_)) if !self.is_unchanged => None,
            (Some(_), None) => Some(Version::Candidate),
            (_, Some(_)) | (None, None) => Some(Version::Stable),
        };
        let workload = Workload { desired: self.desired, surge: self.surge(), only, places: places.collect() };
        workload.renewed(|name| self.copies.get(name.as_str()).is_some_and(|copy| copy.replacement == Some(Replacement::Beside)))
    }

    pub(super) fn measured(&self, platform: &impl Platform) -> Result<Workload<ComputeTarget, String>, DeploymentError> { Ok(self.workload(&self.room(platform)?)) }

    pub(super) fn round(&self, platform: &impl Platform) -> Result<Round, DeploymentError> {
        let ending = self.copies.values().filter(|copy| self.status.is_down || self.withheld.contains(&copy.member.on));
        let ending = ending.filter(|copy| !copy.member.fits.is_empty() || !matches!(copy.member.service, Service::Leaving { .. })).map(|copy| (copy.name.clone(), Change::Ending));
        if self.status.is_down {
            return Ok(Round { changes: ending.collect(), ..Round::default() });
        }
        let workload = self.measured(platform)?;
        let actions = workload.actions(self.split).into_iter().filter_map(|action| match action {
            Action::Start { version: Version::Stable, .. } if !self.status.copies.is_empty() => None,
            Action::Start { place, version } => Some(self.counted(place, version).map_or(action, Action::Resume)),
            action => Some(action),
        });
        let actions = actions.counts();
        let count = |action: Action<'_, ComputeTarget, String>| actions.get(&action).copied().unwrap_or_default();
        let next = |copy: &ProcessCopy<'_>| (copy.ready() + count(Action::Resume(copy.name))).saturating_sub(count(Action::Drain(copy.name)));
        let reached = || self.copies.values().filter(|copy| copy.availability.retains_work() && self.may_go_on(copy));

        let now = Timestamp::now();
        let leaving = self.copies.values().filter(|copy| count(Action::Drain(copy.name)) > 0 && next(copy) == 0);
        let leaving = leaving.map(|copy| (copy.name.clone(), Change::Leaving { until: copy.member.drained_by(now) }));
        let scaled = reached().filter_map(|copy| match (next(copy), copy.member.copies) {
            (0, _) | (_, Copies::Numbered(_)) => None,
            (copies, Copies::Counted { wanted, .. }) => (copies != wanted).then(|| (copy.name.clone(), Change::Scaled { copies, until: self.deadline(copy) })),
        });
        let changes = leaving.chain(scaled).chain(ending).collect::<BTreeMap<_, _>>();

        let updated = reached().filter(|copy| copy.member.service == Service::Serving && !copy.is_updated());
        let updated = updated.filter_map(|copy| Some((copy.name.clone(), Step::Adopt { version: copy.settled?.0, applies: true })));
        let moved = reached().filter_map(|copy| {
            let (member, is_new) = (copy.member, !self.progress.asked.contains(copy.name));
            let (is_awaited, is_growing) = (count(Action::Resume(copy.name)) > 0, !member.copies.is_settled() && next(copy) > 0);
            let is_due = matches!(changes.get(copy.name), Some(Change::Scaled { .. })) || (is_awaited || is_growing) && is_new;
            let is_renewed = member.service == Service::Serving && member.copies.number().is_none() && copy.replacement.is_some() && member.may_retry();
            let step = match member.service {
                _ if is_due && member.id.is_none() && member.copies.number().is_none() || is_renewed && is_new => Step::Start,
                _ if is_due => Step::Resume,
                Service::Starting { .. } if !is_awaited => Step::Discard,
                Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => return None,
            };
            Some((copy.name.clone(), step))
        });
        let stopped = self.copies.values().filter(|copy| count(Action::Stop(copy.name)) > 0 && self.may_go_on(copy)).map(|copy| (copy.name.clone(), Step::Stop));
        let steps = updated.chain(moved).chain(stopped).collect();
        let starting = actions.iter().filter_map(|(action, copies)| if let Action::Start { place, version } = action { Some(((*place).clone(), *version, *copies)) } else { None });
        Ok(Round { starting: starting.sorted().collect(), changes, steps })
    }

    fn may_go_on(&self, copy: &ProcessCopy<'_>) -> bool {
        let ProcessCopy { name, member, .. } = copy;
        !self.withheld.contains(&member.on) && !self.status.obstacles.contains_key(&member.on) && !self.status.copies.contains_key(*name)
    }

    pub(super) fn looks(&self, platform: &impl Platform) -> BTreeMap<String, Step> {
        let Versions { candidate, stable } = self.releases;
        let is_compared = candidate.is_none() || self.copies.values().any(|copy| copy.version == Version::Candidate);
        let is_comparable = |copy: &ProcessCopy<'_>| !copy.is_foreign() && copy.member.fitting(candidate).is_none();
        let has_same_image = |on: &ComputeTarget| [candidate, stable].map(|release| release.and_then(|release| release.images.get(on))).iter().all_equal();
        let is_unseen =
            |copy: &ProcessCopy<'_>| copy.availability.is_returning() || platform.running(&copy.member.on).zip(copy.member.id.as_deref()).is_some_and(|(running, id)| !running.contains(id));
        let steps = self.copies.values().filter(|copy| copy.availability.retains_work()).filter_map(|copy| match copy.member.service {
            Service::Serving | Service::Leaving { .. } if is_unseen(copy) => Some((copy.name.clone(), Step::Confirm)),
            Service::Serving if !is_compared && is_comparable(copy) && has_same_image(&copy.member.on) => Some((copy.name.clone(), Step::Adopt { version: Version::Candidate, applies: false })),
            Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => None,
        });
        steps.collect()
    }

    // --- [ANSWERS]

    pub(super) fn waiting(&self) -> Option<Waiting> {
        if self.status.is_down {
            let left = self.copies.values().find(|copy| self.state.ending(&copy.member.on).is_none())?;
            return Some(Waiting::Unavailable { on: left.member.on.clone(), availability: left.availability.clone() });
        }
        let reached = self.copies.values().filter(|copy| copy.availability.retains_work());
        let unsettled = reached.sorted_by_key(|copy| copy.member.awaited_until().is_none()).filter_map(|copy| {
            let (member, on) = (copy.member, copy.member.on.clone());
            match (member.awaited_until(), copy.replacement) {
                (Some(_), _) if self.is_renewing(copy.version) => Some(Waiting::Outdated { on, renewal: Renewal::Starting }),
                (Some(_), _) if self.is_former(copy) => Some(Waiting::Former { on, source: None }),
                (Some(until), _) => Some(Waiting::Starting { on, until }),
                (None, Some(_)) if member.service == Service::Serving => Some(Waiting::Outdated { on, renewal: member.retry.map_or(Renewal::Interrupting, |retry| Renewal::Postponed(retry.after)) }),
                (None, _) => None,
            }
        });
        let serving = self.serving();
        let unavailable = self.placed.iter().filter_map(|(on, copies)| {
            let (availability, on) = (self.state.availability_of(on), ComputeTarget::clone(on));
            match availability {
                Availability::Active => self.unprepared(&on).map(|missing| Waiting::Unprepared { on, missing }),
                Availability::Cordoned { cause: Cause::Return, .. } => None,
                Availability::Cordoned { .. } if serving.get(&on).is_some_and(|serving| serving >= copies) => None,
                Availability::Cordoned { .. } | Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } =>
                    Some(Waiting::Unavailable { on, availability }),
            }
        });
        let (placed, desired) = (self.placed.values().sum::<usize>(), self.desired);
        let short = (placed < desired).then_some(Waiting::Short { placed, desired });
        Waiting::first(unsettled.chain(unavailable).chain(short))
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
                let is_held = copy.replacement.is_none() || copy.member.copies.number().is_some() && !self.stands_aside();
                is_held && copy.member.copies.is_settled() && copy.is_updated()
            }
        };
        let is_through = |copy: &ProcessCopy<'_>| match copy.availability {
            Availability::Active | Availability::Cordoned { .. } => is_current(copy),
            Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => true,
            Availability::Absent => false,
        };
        let serving = self.serving();
        let is_met = if is_open { serving.values().sum::<usize>() == self.placed.values().sum::<usize>() } else { serving == self.placed };
        !self.is_undeclared() && self.withheld.is_empty() && is_met && self.copies.values().all(is_through) && self.workers().returning.is_empty() && self.is_published(operator)
    }

    pub(super) fn is_starting(&self) -> bool {
        let is_begun = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Starting { .. }) && copy.availability.retains_work();
        let serving = self.serving();
        let is_lacking = |on: &ComputeTarget, copies: usize| serving.get(on).copied().unwrap_or_default() < copies && self.state.availability_of(on).accepts_work() && self.unprepared(on).is_none();
        self.copies.values().any(is_begun) || self.placed.iter().any(|(on, copies)| is_lacking(on, *copies))
    }

    pub(super) fn is_left(&self) -> bool {
        let has_left = |copy: &ProcessCopy<'_>| matches!(copy.member.service, Service::Leaving { .. } | Service::Stopped) || copy.availability == Availability::Absent;
        self.is_undeclared() || self.copies.values().any(has_left)
    }

    // --- [SETBACKS]

    pub(super) fn drawn_port(&self, member: &Member, error: &DeploymentError) -> Option<NonZero<u16>> {
        let Some(DockerError::PortAllocated { port, .. }) = error.find() else { return None };
        let is_stated = self.declared.both().into_iter().flatten().any(|declared| declared.run.published == Some(*port));
        (!is_stated && member.ports.values().contains(port)).then_some(*port)
    }

    pub(super) fn setback(&self, version: Version, copy: &ProcessCopy<'_>, error: DeploymentError) -> Setback {
        let error = match Setback::new(Some(&copy.member.on), error) {
            Setback::Failure(error) if !self.status.is_down => error,
            setback => return setback,
        };
        let (name, on) = (copy.name.clone(), copy.member.on.clone());
        let is_successor = self.is_renewing(version) && (copy.member.copies.number().is_none() || copy.replacement.is_none());
        match version {
            _ if is_successor => Setback::Copy(name, Waiting::Outdated { on, renewal: Renewal::Failed(error) }),
            Version::Stable if self.releases.candidate.is_some() => Setback::Copy(name, Waiting::Former { on, source: Some(error) }),
            Version::Stable | Version::Candidate => Setback::Failure(error),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Replicas {
    pub(super) fn apply(&mut self, name: &str, change: Change) {
        let Self { members, drained, .. } = self;
        let Some(member) = members.get_mut(name) else { return };
        let now = Timestamp::now();
        match change {
            Change::Scaled { copies, until } => member.copies = member.copies.scaled(copies, until),
            Change::Leaving { until } => member.service = Service::Leaving { until },
            Change::Ending => {
                (member.service, member.fits) = (Service::Leaving { until: now }, BTreeSet::new());
                _ = drained.insert(member.release);
            }
            Change::Started { copy: Resumed { id, ports, .. }, until } => {
                (member.id, member.ports) = (Some(id), ports);
                (member.copies, member.service) = match until {
                    None => (member.copies.reached(), Service::Serving),
                    Some(_) if member.service == Service::Serving => (member.copies, member.service),
                    Some(until) => (member.copies, Service::Starting { until }),
                };
            }
            Change::Fitting { release, given } => {
                _ = member.fits.insert(release);
                given.into_iter().for_each(|credentials| (member.settings, member.credentials) = (release, credentials));
            }
            Change::Unfitting { release } => _ = member.fits.remove(&release),
            Change::Unscaled => member.copies = member.copies.kept(),
            Change::Postponed => member.retry = Some(Retry::next(member.retry, now)),
            Change::Stopped => member.service = Service::Stopped,
            Change::Removed => drop(members.remove(name)),
        }
    }
}

impl Snapshot {
    pub(super) fn availability_of(&self, on: &ComputeTarget) -> Availability {
        let Some(id) = on.try_as_machine_ref() else { return Availability::Active };
        let declared = self.declared.as_ref().and_then(|named| named.machines.find(id));
        let open = self.record(&Address::from(id).operation()).and_then(Record::open);
        let added = || open.map_or(Availability::Active, |request| Availability::Ordered { since: request.at });
        let is_known = open.is_some() || self.hosts.contains_key(id);
        if is_known { declared.map_or_else(added, |machine| self.availability(machine)) } else { Availability::Absent }
    }

    pub(super) fn ending(&self, on: &ComputeTarget) -> Option<Step> {
        match self.availability_of(on) {
            Availability::Active | Availability::Cordoned { .. } => Some(Step::Discard),
            Availability::Absent => Some(Step::Forget),
            Availability::Lost { .. } if on.try_as_machine_ref().is_some_and(|machine| self.is_off(machine.name())) => Some(Step::Forget),
            Availability::Lost { .. } | Availability::Off { .. } | Availability::Ordered { .. } => None,
        }
    }
}
