use core::cmp::Reverse;
use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use sqlx::PgConnection;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::api::Protocol;
use zirbana::app::process::Ready;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::resource::Request;
use zirbana::resource::queue::Role;
use zirbana::route::{Addressed, Visibility};
use zirbana::volume::Access;
use zirbana_docker::DockerError;
use zirbana_jobs::postgres::schema::Schema;
use zirbana_jobs::{JobsError, WorkerOrigin};
use zirbana_kubernetes::KubernetesError;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::Evidence;
use zirbana_placement::resources::Run as Declaration;
use zirbana_provisioning::graph;
use zirbana_provisioning::record::Record;
use zirbana_reverse_proxy::traefik;
use zirbana_rollouts::autoscaling::Desired;
use zirbana_rollouts::copies::{self, Action, Members, Place, Split, State, Version, Versions, Weight, Workload};
use zirbana_ssh::{Client, SshError};
use zirbana_state::records::Revision;
use zirbana_state::{Holder, Scope, StateFailure};

use super::pods;
use super::runtime::{Platform, Presence, Resumed, Runtime, Supply, Unprepared};
use crate::DeploymentError;
use crate::containers::volumes::users;
use crate::continuity::replacement;
use crate::host::{Run, boxed};
use crate::machines::configuration::{self, open_copies, settle_copies, unopened};
use crate::machines::connections::{Unreached, unreached};
use crate::machines::filesystems;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::callers::CurrentAddresses;
use crate::network::connectivity::names::Names;
use crate::network::ingress::{self, Entrances, LedRoute, PublishError};
use crate::operator::Operator;
use crate::services::RecordSource;
use crate::services::postgres::queues::session;
use crate::services::routers::entrances::admit;
use crate::state::availability::{Availability, Cause};
use crate::state::release::{Contents, ReleaseVersion};
use crate::state::replicas::{Copies, Drain, Member, Replicas, Retry, Service, after};
use crate::state::retention::OpenJobs;
use crate::state::volumes::{NamedStorage, NamedVolume};
use crate::state::work::continuity::Database;
use crate::state::work::workloads::Generation;
use crate::state::work::{Resource, databases, routes};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ANSWERS]

#[derive(Debug, derive_more::Display)]
pub(crate) enum Waiting {
    #[display("is claimed {_0}")]
    Claimed(Box<Holder>),
    #[display("waits for {on}, which is {availability}")]
    Unavailable { on: ComputeTarget, availability: Availability },
    #[display("has a place for {placed} of its {desired} copies")]
    Short { placed: usize, desired: usize },
    #[display("waits for {missing}, as {on} starts no copy before that")]
    Unprepared { on: ComputeTarget, missing: Address },
    #[display("starts a copy on {on}, which has until {until} to become ready")]
    Starting { on: ComputeTarget, until: Timestamp },
    #[display("waits for a copy of its former version on {on}{}", source.as_ref().map_or_default(|source| format!(": {}", Report::new(source))))]
    Former { on: ComputeTarget, source: Option<DeploymentError> },
    #[display("has a copy with a former volume or address on {on}, {renewal}")]
    Outdated { on: ComputeTarget, renewal: Renewal },
    #[display("still has copies that could not be ended: {}", Report::new(_0))]
    Running(DeploymentError),
    #[display("waits for an answer: {}", Report::new(_0))]
    Silent(DeploymentError),
}

impl Waiting {
    pub(crate) const fn holds(&self) -> bool { !matches!(self, Self::Former { .. } | Self::Outdated { .. }) }

    pub(crate) const fn passes(&self) -> bool { matches!(self, Self::Claimed(_) | Self::Starting { .. } | Self::Running(_)) }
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
    pub fleet: BTreeMap<ProcessReference, Workload<ComputeTarget, (String, usize)>>,
    pub waiting: BTreeMap<ProcessReference, Waiting>,
    pub failed: BTreeMap<ProcessReference, DeploymentError>,
}

#[derive(Debug, thiserror::Error)]
#[error("{on} has not ended every copy yet")]
struct Unended {
    on: ComputeTarget,
    source: DeploymentError,
}

#[derive(Debug, thiserror::Error)]
#[error("port {port} of {on} is taken")]
struct Taken {
    on: ComputeTarget,
    port: NonZero<u16>,
    source: DeploymentError,
}

#[derive(Debug, thiserror::Error)]
#[error("copy {copy} on {on} failed")]
struct Former {
    copy: String,
    on: ComputeTarget,
    is_successor: bool,
    source: DeploymentError,
}

// --- [PROGRESS]

enum Fault {
    Port(ComputeTarget, NonZero<u16>),
    Place(ComputeTarget, Waiting),
    Process(Waiting),
    Former(Former),
    Version(DeploymentError),
}

impl Fault {
    fn judge(error: DeploymentError) -> Result<Self, DeploymentError> {
        if let Some(Taken { on, port, .. }) = error.find() {
            return Ok(Self::Port(on.clone(), *port));
        }
        if let Some(Unended { on, .. }) = error.find() {
            return Ok(Self::Place(on.clone(), Waiting::Running(error)));
        }
        match (error.find::<StateFailure>(), error.find::<Unprepared>(), error.find::<Unreached>()) {
            (Some(StateFailure::Held { holder, .. }), ..) => Ok(Self::Process(Waiting::Claimed(holder.clone()))),
            (Some(_), ..) => Err(error),
            (None, Some(Unprepared { on, missing }), _) => Ok(Self::Place(on.clone(), Waiting::Unprepared { on: on.clone(), missing: missing.clone() })),
            (None, None, _) if !is_silent(&error) => Ok(error.into_source().map_or_else(Self::Version, Self::Former)),
            (None, None, Some(Unreached { on, .. })) => Ok(Self::Place(on.clone(), Waiting::Silent(error))),
            (None, None, None) => Ok(Self::Process(Waiting::Silent(error))),
        }
    }
}

#[derive(Clone, Copy)]
enum Extent {
    Publication,
    Starts,
    Process,
}

struct Obstacle {
    waiting: Waiting,
    is_closed: bool,
}

#[derive(Default)]
struct Progress {
    down: BTreeSet<ProcessReference>,
    obstacles: BTreeMap<ProcessReference, BTreeMap<ComputeTarget, Obstacle>>,
    waiting: BTreeMap<ProcessReference, Waiting>,
    former: BTreeMap<ProcessReference, BTreeMap<String, Waiting>>,
    failed: BTreeMap<ProcessReference, Vec<DeploymentError>>,
    busy: Option<BTreeSet<String>>,
    asked: BTreeSet<String>,
    taken: BTreeMap<ComputeTarget, BTreeSet<NonZero<u16>>>,
    fitting: BTreeMap<ProcessReference, BTreeMap<ComputeTarget, Option<usize>>>,
    replacing: Option<BTreeSet<ProcessReference>>,
    addresses: CurrentAddresses,
}

impl Progress {
    fn has_ended(&self, process: &ProcessReference) -> bool { self.waiting.contains_key(process) || self.failed.contains_key(process) }

    fn places(&self, process: &ProcessReference, is_met: impl Fn(&Obstacle) -> bool) -> BTreeSet<ComputeTarget> {
        self.obstacles.get(process).into_iter().flatten().filter(|(_, obstacle)| is_met(obstacle)).map(|(on, _)| on.clone()).collect()
    }

    fn with(mut self, faults: impl IntoIterator<Item = (ProcessReference, DeploymentError)>, extent: Extent) -> Result<Self, DeploymentError> {
        for (process, error) in faults {
            match (Fault::judge(error)?, extent) {
                (Fault::Port(on, port), _) => _ = self.taken.entry(on).or_default().insert(port),
                (Fault::Place(on, waiting), Extent::Publication | Extent::Starts) => {
                    let places = self.obstacles.entry(process).or_default();
                    let was_closed = places.get(&on).is_some_and(|earlier| earlier.is_closed);
                    places.insert(on, Obstacle { waiting, is_closed: was_closed || matches!(extent, Extent::Starts) });
                }
                (Fault::Place(_, waiting) | Fault::Process(waiting), _) => _ = self.waiting.entry(process).or_insert(waiting),
                (Fault::Version(source) | Fault::Former(Former { source, .. }), _) if self.down.contains(&process) => _ = self.waiting.entry(process).or_insert(Waiting::Running(source)),
                (Fault::Former(Former { copy, on, is_successor, source }), _) => {
                    let waiting = if is_successor { Waiting::Outdated { on, renewal: Renewal::Failed(source) } } else { Waiting::Former { on, source: Some(source) } };
                    self.former.entry(process).or_default().entry(copy).or_insert(waiting);
                }
                (Fault::Version(error), _) => self.failed.entry(process).or_default().push(error),
            }
        }
        Ok(self)
    }

    fn without(mut self, emptied: &BTreeSet<ProcessReference>) -> Self {
        self.obstacles.retain(|process, _| !emptied.contains(process));
        self.waiting.retain(|process, _| !emptied.contains(process));
        self
    }

    fn finished(self, fleet: BTreeMap<ProcessReference, Workload<ComputeTarget, (String, usize)>>) -> Converged {
        let Self { obstacles, waiting, former, failed, .. } = self;
        let obstacles = obstacles.into_iter().filter_map(|(process, places)| Some((process, places.into_values().next()?.waiting)));
        let former = former.into_iter().filter_map(|(process, copies)| Some((process, copies.into_values().next()?)));
        let waiting = waiting.into_iter().chain(obstacles).chain(former).into_grouping_map().reduce(|reason, _, next| match reason {
            Waiting::Former { .. } | Waiting::Outdated { .. } => next,
            reason => reason,
        });
        let failed = failed.into_iter().filter_map(|(process, errors)| Some((process, DeploymentError::all(errors).err()?)));
        Converged { fleet, waiting: waiting.into_iter().collect(), failed: failed.collect() }
    }
}

// --- [PROCESSES]

struct Declared {
    run: Declaration<()>,
    shared: BTreeSet<Id<{ Kind::Volume }>>,
    protocol: traefik::Protocol,
}

impl Declared {
    fn new(state: &Snapshot, reference: &ProcessReference, Contents { app, routes, .. }: &Contents) -> Option<Self> {
        let process = app.process(&reference.process).filter(|process| !process.run.is_task())?;
        let (named, address) = (state.declared.as_deref(), Address::from(reference));
        let is_routed = routes.iter().any(|route| route.target.declared() == Some(&address));
        let is_fixed = !is_routed && !named.is_some_and(|named| named.preview);
        let run = Declaration::of(app, reference.clone(), &named.map_or_else(|| process.clone(), |named| named.sized(reference, process)));
        let protocol = match process.protocol() {
            Protocol::Http1 => traefik::Protocol::Http1,
            Protocol::Http2 => traefik::Protocol::Http2,
        };
        let volumes = named.into_iter().flat_map(|named| &named.volumes).filter(|volume| !matches!(volume.access, Access::SingleMachine));
        Some(Self { run: Declaration { published: run.published.filter(|_| is_fixed), ..run }, shared: volumes.map(|volume| volume.id.clone()).collect(), protocol })
    }

    fn exclusive(&self) -> BTreeSet<Exclusive<'_>> {
        let Declaration { published, mounts, gpus, .. } = &self.run;
        let volumes = mounts.values().filter(|volume| !self.shared.contains(*volume)).map(Exclusive::Volume);
        published.map(Exclusive::Port).into_iter().chain(volumes).chain(gpus.map(|_| Exclusive::Gpus)).collect()
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Exclusive<'run> {
    Port(NonZero<u16>),
    Volume(&'run Id<{ Kind::Volume }>),
    Gpus,
}

struct Visited<'process> {
    weight: NonZero<u32>,
    members: BTreeMap<&'process String, &'process Member>,
    routes: routes::Routes,
}

struct Process<'state> {
    reference: &'state ProcessReference,
    address: Address,
    replicas: &'state Replicas,
    split: Split,
    releases: Versions<Option<ReleaseVersion<'state>>>,
    declared: Versions<Option<Declared>>,
    has_storage: bool,
    is_down: bool,
    awaits_files: bool,
    withheld: BTreeSet<ComputeTarget>,
    closed: BTreeSet<ComputeTarget>,
    silent: BTreeSet<ComputeTarget>,
    busy: BTreeSet<String>,
    asked: BTreeSet<String>,
    failing: BTreeSet<String>,
    fitting: BTreeMap<ComputeTarget, Option<usize>>,
    outdated: BTreeSet<String>,
    replaced: BTreeSet<String>,
    replaceable: BTreeSet<String>,
}

impl<'state> Process<'state> {
    fn read(state: &'state Snapshot, reference: &'state ProcessReference, progress: &Progress) -> Option<Self> {
        let address = Address::from(reference);
        let (split, releases) = state.versions(&reference.app);
        let declared = |release: Option<ReleaseVersion<'_>>| release.and_then(|release| Declared::new(state, reference, release.contents));
        let declared = Versions { candidate: declared(releases.candidate), stable: declared(releases.stable) };
        let has_storage = state.volumes.mounted_by(&address).next().is_some();
        let (closed, silent) = (progress.places(reference, |obstacle| obstacle.is_closed), progress.places(reference, |obstacle| matches!(obstacle.waiting, Waiting::Silent(_))));
        let (is_down, busy, asked) = (progress.down.contains(reference), progress.busy.clone().unwrap_or_default(), progress.asked.clone());
        let failing = progress.former.get(reference).into_iter().flat_map(BTreeMap::keys).cloned().collect();
        let fitting = progress.fitting.get(reference).cloned().unwrap_or_default();
        let replicas = state.replicas.get(&address)?;
        let mounted = [&declared.candidate, &declared.stable].into_iter().flatten().map(|declared| declared.run.mounts.values()).collect_vec();
        let awaits_files = !mounted.is_empty() && mounted.into_iter().all(|volumes| state.volumes.unpublished(volumes).is_some());
        let withheld = users::withheld(state, reference);
        let newest = releases.candidate.or(releases.stable).map(|release| release.release);
        let is_misled = |member: &Member| newest.is_some_and(|newest| member.fits.contains(&newest)) && progress.addresses.is_misled(member);
        let is_new = |name: &String, member: &Member| member.copies.number().is_some() && progress.asked.contains(name);
        let is_outdated = |name: &String, member: &Member| !is_new(name, member) && (member.is_outdated(state) || progress.addresses.is_unbound(member) || is_misled(member));
        let outdated = replicas.members.iter().filter(|(name, member)| is_outdated(name, member)).map(|(name, _)| name.clone()).collect();
        let (replaced, replaceable) = (BTreeSet::new(), BTreeSet::new());
        let process = Self {
            reference,
            address,
            replicas,
            split,
            releases,
            declared,
            has_storage,
            is_down,
            awaits_files,
            withheld,
            closed,
            silent,
            busy,
            asked,
            failing,
            fitting,
            outdated,
            replaced,
            replaceable,
        };
        let Some(stopping) = &progress.replacing else { return Some(process) };

        let (now, stands_aside) = (Timestamp::now(), process.stands_aside());
        let numbered = process.outdated.iter().filter_map(|name| Some((name, process.replicas.members.get(name)?))).filter(|(_, member)| member.copies.number().is_some());
        let is_returning = |member: &Member| matches!(available(state, &member.on), Availability::Cordoned { cause: Cause::Return, .. });
        let is_free = |member: &Member| member.service != Service::Serving || stopping.contains(reference) || is_returning(member);
        let (replaced, serving): (Vec<_>, Vec<_>) = numbered.partition(|(_, member)| is_free(member));
        let replaceable = serving.into_iter().filter(|(_, member)| stands_aside && member.retry.is_none_or(|retry| retry.after <= now)).map(|(name, _)| name.clone()).collect();
        Some(Self { replaced: replaced.into_iter().map(|(name, _)| name.clone()).collect(), replaceable, ..process })
    }

    // --- [VERSIONS]

    fn fits(&self, member: &Member, version: Version) -> bool { self.releases[version].is_some_and(|release| member.fits.contains(&release.release)) }

    fn is_foreign(&self, member: &Member) -> bool { !self.fits(member, Version::Candidate) && !self.fits(member, Version::Stable) }

    fn has_candidate(&self) -> bool { self.replicas.members.values().any(|member| self.fits(member, Version::Candidate) && !self.fits(member, Version::Stable)) }

    fn is_unchanged(&self) -> bool { !self.has_candidate() && self.replicas.members.values().any(|member| self.fits(member, Version::Candidate) && self.fits(member, Version::Stable)) }

    fn version_of(&self, member: &Member) -> Version {
        match self.releases.candidate {
            Some(_) if self.fits(member, Version::Candidate) && !self.is_unchanged() => Version::Candidate,
            Some(_) => Version::Stable,
            None if self.fits(member, Version::Stable) => Version::Stable,
            None => Version::Candidate,
        }
    }

    fn is_former(&self, member: &Member) -> bool { self.replicas.is_former(member, self.releases.candidate.map(|release| release.release)) }

    fn blamed(&self, version: Version, (name, member): (&str, &Member), error: DeploymentError) -> DeploymentError {
        let is_of_copy = !is_silent(&error) && error.find::<StateFailure>().is_none() && error.find::<Unprepared>().is_none() && error.find::<Taken>().is_none() && error.find::<Unended>().is_none();
        let former = |is_successor, source: DeploymentError| DeploymentError::foreign(source.class(), Former { copy: name.to_owned(), on: member.on.clone(), is_successor, source });
        match (version, self.releases.candidate) {
            _ if is_of_copy && self.is_renewing(version) && (member.copies.number().is_none() || !self.outdated.contains(name)) => former(true, error),
            (Version::Stable, Some(_)) if is_of_copy => former(false, error),
            (Version::Stable | Version::Candidate, _) => error,
        }
    }

    fn is_renewing(&self, version: Version) -> bool {
        self.outdated.iter().filter_map(|name| self.replicas.members.get(name)).any(|member| member.service == Service::Serving && self.version_of(member) == version)
    }

    fn stands_aside(&self) -> bool { !self.excludes() && self.surge() > 0 }

    fn release_of(&self, member: &Member) -> Uuid {
        let version = self.version_of(member);
        self.releases[version].filter(|_| self.fits(member, version)).map_or(member.release, |release| release.release)
    }

    fn only(&self) -> Option<Version> {
        match (&self.declared.candidate, &self.declared.stable) {
            (Some(_), Some(_)) if self.is_unchanged() => Some(Version::Stable),
            (Some(_), Some(_)) => None,
            (Some(_), None) => Some(Version::Candidate),
            (None, Some(_) | None) => Some(Version::Stable),
        }
    }

    fn current(&self, member: &Member) -> Option<Version> {
        let version = if self.is_unchanged() && self.split == Split::Both(Weight::WHOLE) { Version::Candidate } else { self.version_of(member) };
        self.fits(member, version).then_some(version)
    }

    fn next(&self) -> Version {
        match self.split {
            Split::Both(_) if !self.is_unchanged() => Version::Candidate,
            Split::Both(_) | Split::Stable => Version::Stable,
        }
    }

    fn counted(&self, on: &ComputeTarget, version: Version) -> Option<&'state String> {
        let is_counted = |member: &Member| matches!(member.copies, Copies::Counted { .. }) && member.on == *on;
        self.replicas.members.iter().find(|(_, member)| is_counted(member) && self.version_of(member) == version && !self.is_foreign(member)).map(|(name, _)| name)
    }

    // --- [PLACES]

    const fn is_declared(&self) -> bool { !self.awaits_files && (self.declared.candidate.is_some() || self.declared.stable.is_some()) }

    const fn desired(&self) -> usize { if self.is_declared() { self.replicas.desired.copies } else { 0 } }

    fn placed(&self) -> impl Iterator<Item = (&ComputeTarget, usize)> {
        let is_declared = self.is_declared();
        self.replicas.places.iter().filter(move |(_, copies)| is_declared && **copies > 0).map(|(on, copies)| (on, *copies))
    }

    fn present(&self, on: &ComputeTarget) -> usize { self.replicas.present().filter(|member| member.on == *on).map(|member| member.copies.count()).sum() }

    fn serves(&self, on: &ComputeTarget) -> usize { self.replicas.serving().filter(|(_, member)| member.on == *on).map(|(_, member)| member.copies.ready()).sum() }

    fn unprepared(&self, state: &Snapshot, on: &ComputeTarget) -> Option<Address> {
        let next = self.next();
        let is_present = self.replicas.present().any(|member| member.on == *on && self.fits(member, next));
        let declared = self.declared[next].as_ref().filter(|_| !is_present)?;
        let runtime = match on {
            ComputeTarget::Machine(machine) => Address::from(machine).child(Segment::Runtime),
            ComputeTarget::Cluster(cluster) => cluster.into(),
        };
        let is_prepared = state.record(&runtime).is_some_and(|record| {
            let is_checked = record.latest.as_ref().is_none_or(|request| request.outputs().is_some() || request.action == graph::Action::Check && request.outcome.is_none());
            record.outputs().is_some() && is_checked
        });
        let stands = |storage: &NamedStorage| match (storage, on) {
            (NamedStorage::Shared { filesystem, .. }, ComputeTarget::Machine(machine)) => filesystems::stands(state, filesystem, machine.name()),
            (NamedStorage::Shared { .. } | NamedStorage::Machine { .. } | NamedStorage::Cluster { .. } | NamedStorage::Disk { .. }, _) => true,
        };
        let is_mounted = |volume: &Id<{ Kind::Volume }>| state.volumes.named.get(volume).is_some_and(|NamedVolume { storage, .. }| storage.targets().contains(on) && stands(storage));
        let missing = || declared.run.mounts.values().find(|volume| !is_mounted(volume)).map(Address::from);
        (!is_prepared).then_some(runtime).or_else(missing)
    }

    const fn is_undeclared(&self) -> bool { self.releases.candidate.is_none() && self.declared.stable.is_none() }

    fn is_open(&self, state: &Snapshot, on: &ComputeTarget) -> bool { !self.withheld.contains(on) && !self.closed.contains(on) && !self.silent.contains(on) && self.unprepared(state, on).is_none() }

    fn is_even(&self, state: &Snapshot) -> bool {
        let is_open = |on: &ComputeTarget| available(state, on).accepts_work() && self.is_open(state, on);
        let is_replacing = !self.replaced.is_empty() || !self.replaceable.is_empty();
        !is_replacing && self.releases.candidate.is_none() && self.replicas.serving().all(|(_, member)| self.fits(member, Version::Stable)) && self.placed().all(|(on, _)| is_open(on))
    }

    fn is_settled(&self, state: &Snapshot, environment: &Environment) -> bool {
        if self.is_down {
            return self.replicas.members.is_empty();
        }
        let is_open = self.releases.candidate.is_some();
        let is_standing = |member: &Member| match member.service {
            Service::Starting { .. } | Service::Leaving { .. } => false,
            Service::Stopped => is_open && !self.is_foreign(member) && !member.is_outdated(state),
            Service::Serving if member.is_outdated(state) && (self.stands_aside() || member.copies.number().is_none()) => false,
            Service::Serving => member.copies.is_settled() && self.current(member).is_some_and(|version| self.releases[version].is_some_and(|release| release.release == member.settings)),
        };
        let reached = self.replicas.serving().filter(|(_, member)| available(state, &member.on).retains_work());
        let serving = reached.map(|(_, member)| (&member.on, member.copies.ready())).into_grouping_map().sum();
        let placed = self.placed().collect::<HashMap<_, _>>();
        let is_met = if is_open { serving.values().sum::<usize>() == placed.values().sum::<usize>() } else { serving == placed };
        let is_through = |member: &Member| match available(state, &member.on) {
            Availability::Active | Availability::Cordoned { .. } => is_standing(member),
            Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => true,
            Availability::Absent => false,
        };
        !self.is_undeclared()
            && self.withheld.is_empty()
            && is_met
            && self.replicas.members.values().all(is_through)
            && self.workers(state).0.is_empty()
            && self.unpublished(state, environment, None).is_none()
    }

    fn is_exclusive(&self, on: &ComputeTarget) -> bool {
        match on {
            ComputeTarget::Machine(_) => self.excludes(),
            ComputeTarget::Cluster(_) => self.fitting.get(on) == Some(&Some(0)),
        }
    }

    fn excludes(&self) -> bool {
        self.has_storage
            || match (&self.declared.candidate, &self.declared.stable) {
                (Some(candidate), Some(stable)) => !candidate.exclusive().is_disjoint(&stable.exclusive()),
                (Some(only), None) | (None, Some(only)) => !only.exclusive().is_empty(),
                (None, None) => false,
            }
    }

    fn surge(&self) -> usize {
        let strategy = self.releases.candidate.or(self.releases.stable).and_then(|release| release.contents.strategy());
        strategy.map_or(self.desired(), |strategy| strategy.surge(self.desired()))
    }

    fn room(&self, state: &Snapshot, platform: &impl Platform) -> Result<BTreeMap<ComputeTarget, Option<usize>>, DeploymentError> {
        let (clusters, machines): (Vec<_>, Vec<_>) = self.placed().partition(|(on, _)| matches!(on, ComputeTarget::Cluster(_)));
        let clusters = clusters.into_iter().map(|(on, copies)| {
            let others = self.replicas.present().filter(|member| member.on == *on && !self.fits(member, self.next())).map(|member| member.copies.count()).sum::<usize>();
            let fitting = self.fitting.get(on).copied().flatten().filter(|_| others > 0);
            (on.clone(), fitting.map(|fitting| (others + fitting).saturating_sub(copies)))
        });
        match (machines.is_empty() || self.excludes(), self.is_even(state)) {
            (true, _) => return Ok(clusters.collect()),
            (false, true) => return Ok(clusters.chain(machines.iter().map(|(on, _)| ((*on).clone(), Some(self.present(on) - self.serves(on))))).collect()),
            (false, false) => (),
        }
        let running = state.replicas.iter().map(|(process, replicas)| {
            let machines = replicas.present().filter_map(|member| Some((member.on.try_as_machine_ref()?.name().clone(), member.copies.count())));
            (process.clone(), machines.into_grouping_map().sum().into_iter().collect())
        });
        let evidence = platform.evidence();
        let assigned = state.replicas.iter().map(|(process, replicas)| (process.clone(), replicas.places.iter().collect())).collect();
        let evidence = Evidence { running: evidence.running.into_iter().chain(running).collect(), assigned, ..evidence };
        let fitting = platform.placement().surge(&self.address, self.surge(), &evidence)?;
        let beside = fitting.iter().flat_map(Assignment::targets).map(|(on, copies)| (on, copies.get())).collect::<BTreeMap<_, _>>();
        let room = machines.iter().map(|(on, copies)| ((*on).clone(), Some((self.present(on) + beside.get(*on).copied().unwrap_or_default()).saturating_sub(*copies))));
        Ok(clusters.chain(room).collect())
    }

    fn members(&self, on: &ComputeTarget, version: Version, has_room: bool) -> Members<(String, usize)> {
        let own = self.replicas.members.iter().filter(|(_, member)| member.on == *on && self.version_of(member) == version);
        let published = self.declared[version].as_ref().and_then(|declared| declared.run.published);
        let has_app_port = |member: &Member| member.ports.values().any(|&port| Some(port) == published);
        let copies = own.sorted_by_key(|(_, member)| (has_app_port(member), Reverse((member.since, member.copies.number())))).flat_map(|(name, member)| {
            let is_replaced = self.replaced.contains(name) || has_room && self.replaceable.contains(name);
            let (is_busy, is_superseded, is_silent) = (self.busy.contains(name), self.is_foreign(member) || is_replaced, self.silent.contains(&member.on));
            let ready = if is_silent || member.service != Service::Serving { 0 } else { member.copies.ready() };
            let other = if member.service == Service::Stopped && !is_silent && !is_replaced { State::Stopped } else { State::Draining };
            (0..member.copies.count()).map(move |copy| copies::Member { id: (name.clone(), copy), state: if copy < ready { State::Serving } else { other }, is_busy, is_superseded })
        });
        Members::Each(copies.collect())
    }

    fn workload(&self, state: &Snapshot, room: &BTreeMap<ComputeTarget, Option<usize>>) -> Workload<ComputeTarget, (String, usize)> {
        let placed = self.placed().collect::<BTreeMap<_, _>>();
        let has_room = room.values().any(|room| room.is_none_or(|room| room > 0));
        let targets = placed.keys().copied().chain(self.replicas.members.values().map(|member| &member.on)).collect::<BTreeSet<_>>();
        let places = targets.into_iter().filter(|on| !self.withheld.contains(*on)).filter_map(|on| {
            let copies = placed.get(on).copied().unwrap_or_default();
            let (desired, room) = match available(state, on) {
                Availability::Active | Availability::Cordoned { cause: Cause::Return, .. } if self.is_open(state, on) => (copies, room.get(on).copied().unwrap_or(Some(0))),
                Availability::Active | Availability::Cordoned { .. } => (0, Some(0)),
                Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => return None,
            };
            let members = Versions { candidate: self.members(on, Version::Candidate, has_room), stable: self.members(on, Version::Stable, has_room) };
            Some((on.clone(), Place { desired, room, is_exclusive: self.is_exclusive(on), members }))
        });
        Workload { desired: self.desired(), surge: self.surge(), only: self.only(), places: places.collect() }
    }

    fn unavailable(&self, state: &Snapshot) -> Option<Waiting> {
        if self.is_down {
            let mut left = self.replicas.members.values().filter(|member| ending(state, &member.on).is_none());
            return left.next().map(|Member { on, .. }| Waiting::Unavailable { on: on.clone(), availability: available(state, on) });
        }
        let is_successor = |member: &Member| self.is_renewing(self.version_of(member));
        let starting = |is_met: &dyn Fn(&Member) -> bool| {
            let mut reached = self.replicas.members.values().filter(|member| is_met(member) && available(state, &member.on).retains_work());
            reached.find_map(|member| Some((member.on.clone(), member.awaited_until()?)))
        };
        let outdated = || {
            let mut serving =
                self.outdated.iter().filter_map(|name| self.replicas.members.get(name)).filter(|member| member.service == Service::Serving && available(state, &member.on).retains_work());
            let renewal = |member: &Member| member.retry.map_or(Renewal::Interrupting, |retry| Renewal::Postponed(retry.after));
            serving.next().map(|member| Waiting::Outdated { on: member.on.clone(), renewal: renewal(member) })
        };
        let unavailable = || {
            self.placed().find_map(|(on, copies)| {
                let (availability, on) = (available(state, on), on.clone());
                match availability {
                    Availability::Active => self.unprepared(state, &on).map(|missing| Waiting::Unprepared { on, missing }),
                    Availability::Cordoned { cause: Cause::Return, .. } => None,
                    Availability::Cordoned { .. } if self.serves(&on) >= copies => None,
                    Availability::Cordoned { .. } | Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } =>
                        Some(Waiting::Unavailable { on, availability }),
                }
            })
        };
        let short = || Some(self.placed().map(|(_, copies)| copies).sum::<usize>()).filter(|placed| *placed < self.desired()).map(|placed| Waiting::Short { placed, desired: self.desired() });
        let own = starting(&|member| !self.is_former(member) && !is_successor(member)).map(|(on, until)| Waiting::Starting { on, until });
        let own = own.or_else(unavailable).or_else(short);
        let own = own.or_else(|| starting(&|member| self.is_former(member) && !is_successor(member)).map(|(on, _)| Waiting::Former { on, source: None }));
        own.or_else(|| starting(&is_successor).map(|(on, _)| Waiting::Outdated { on, renewal: Renewal::Starting })).or_else(outdated)
    }

    // --- [VISITORS]

    fn leading(&self) -> &'static [Version] {
        match self.split {
            Split::Stable => &[Version::Stable],
            Split::Both(weight) if weight == Weight::WHOLE => &[Version::Candidate],
            Split::Both(_) => &[Version::Candidate, Version::Stable],
        }
    }

    fn routes(&self, version: Version, (state, environment): (&Snapshot, &Environment)) -> routes::Routes {
        let own = [version, Version::Stable, Version::Candidate].into_iter().filter(|version| self.declared[*version].is_some()).take(1);
        let leading = if self.is_unchanged() { Either::Left(self.leading().iter().copied()) } else { Either::Right(own) };
        let is_own = |routed: &Addressed| routed.route.target.declared() == Some(&self.address);
        let former = self.releases.stable.filter(|_| self.leading().contains(&Version::Stable));
        let former = former.into_iter().flat_map(|release| release.contents.addressed(environment)).filter(|routed| !is_own(routed)).collect_vec();
        let others = || state.published().filter(|(workload, _)| workload.root() != self.address.root());
        let is_held = |led: LedRoute<'_>| former.iter().any(|known| LedRoute::from(known).address() == led.address()) || others().any(|(_, publication)| publication.carries(led));
        let routed = leading.filter_map(|version| self.releases[version]).flat_map(|release| release.contents.addressed(environment)).filter(is_own);
        let routed = routed.unique_by(|Addressed { hostname, route, .. }| (hostname.clone(), route.visibility == Visibility::Public, route.path.clone()));
        ingress::answerable(environment, state, &routed.filter(|routed| !is_held(routed.into())).collect_vec())
    }

    fn lacks(&self, state: &Snapshot, environment: &Environment, is_meant: impl Fn(LedRoute<'_>) -> bool) -> bool {
        let is_free = |led: LedRoute<'_>| state.published().all(|(_, publication)| !publication.carries(led));
        let unpublished = self.unpublished(state, environment, None).filter(|_| !self.is_down).unwrap_or_default();
        unpublished.values().filter(|version| !version.members.is_empty()).any(|version| version.routes.led().any(|led| is_meant(led) && is_free(led)))
    }

    fn is_visited(&self, state: &Snapshot, member: &Member) -> bool {
        let is_open = match available(state, &member.on) {
            Availability::Active => true,
            Availability::Cordoned { cause, .. } => cause != Cause::Return,
            Availability::Absent | Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => false,
        };
        !self.is_down && member.service == Service::Serving && is_open && !self.silent.contains(&member.on)
    }

    fn carrying(&self, state: &Snapshot) -> Versions<usize> {
        let carried = |version: Version| {
            let members = self.replicas.members.values().filter(|member| self.is_visited(state, member) && self.version_of(member) == version);
            members.map(|member| member.copies.ready()).sum()
        };
        Versions { candidate: carried(Version::Candidate), stable: carried(Version::Stable) }
    }

    fn weights(&self, state: &Snapshot) -> Versions<Option<Weight>> {
        let Versions { candidate, stable } = self.carrying(state);
        let desired = self.desired();
        let everywhere = Place { desired, room: None, is_exclusive: false, members: Versions { candidate: Members::<()>::Count(candidate), stable: Members::Count(stable) } };
        Workload { desired, surge: 0, only: None, places: BTreeMap::from([((), everywhere)]) }.weights(self.split)
    }

    fn unpublished(&self, state: &Snapshot, environment: &Environment, names: Option<&BTreeMap<Id<{ Kind::Cluster }>, Names>>) -> Option<BTreeMap<Revision, Visited<'_>>> {
        let publication = state.publication(&self.address);
        let known = publication.map_or_default(routes::Publication::names);
        let names = names.unwrap_or(&known);
        let is_fronted = !self.is_undeclared() && !state.fronting(&self.address).is_empty();
        let visited = self.visited(state, environment, is_fronted || !names.is_empty());
        let recorded = visited.iter().map(|(revision, Visited { weight, members, routes })| {
            let backends = members.iter().map(|(name, member)| (member.container(name).to_owned(), member.on.clone())).collect();
            (*revision, routes::Version { weight: *weight, backends, routes: routes.clone() })
        });
        let is_published = match publication {
            Some(publication) =>
                !visited.is_empty() && !publication.is_switching() && !state.lacks_fronts(&self.address) && known == *names && publication.split == recorded.collect::<BTreeMap<_, _>>(),
            None => names.is_empty() && visited.values().all(|version| version.members.is_empty()),
        };
        (!is_published).then_some(visited)
    }

    fn visited(&self, state: &Snapshot, environment: &Environment, is_called: bool) -> BTreeMap<Revision, Visited<'_>> {
        let (weights, known) = (self.weights(state), (state, environment));
        let revision = |release: Uuid| state.releases.find(release).map_or(Revision { at: Timestamp::UNIX_EPOCH, id: release }, |identity| identity.revision);
        let serving = self.replicas.members.iter().filter(|(_, member)| self.is_visited(state, member)).map(|(name, member)| ((self.version_of(member), self.release_of(member)), [(name, member)]));
        let serving = grouped::<_, _, BTreeMap<_, _>>(serving);
        let others = |release: Uuid| {
            let held = [self.releases.candidate, self.releases.stable].into_iter().flatten().map(|held| held.release);
            serving.keys().map(|(_, other)| *other).chain(held).filter(move |other| *other != release)
        };
        let answered = |release: Uuid, members: &BTreeMap<&String, &Member>| {
            let copies = members.iter().map(|(name, member)| member.container(name)).collect::<BTreeSet<_>>();
            let mut published = state.publication(&self.address)?.split.iter();
            let (known, _) = published.find(|(_, version)| version.backends.keys().map(String::as_str).eq(copies.iter().copied()))?;
            others(release).all(|other| other != known.id).then_some(*known)
        };
        let named = |version: Version, release: Uuid| serving.get(&(version, release)).and_then(|members| answered(release, members)).unwrap_or_else(|| revision(release));
        let count = |members: &BTreeMap<&String, &Member>| members.values().map(|member| member.copies.ready() as u64).sum::<u64>();
        let copies = |version: Version| serving.iter().filter(|((held, _), _)| *held == version).map(|(_, members)| count(members)).sum::<u64>();
        let shares = serving.iter().filter_map(|((version, release), members)| {
            let whole = NonZero::<u64>::from(NonZero::<u32>::from(weights[*version]?)).get();
            let part = u32::try_from(whole * count(members) / copies(*version).max(1)).ok().and_then(NonZero::new);
            Some((named(*version, *release), Visited { weight: part.unwrap_or(NonZero::<u32>::MIN), members: members.clone(), routes: self.routes(*version, known) }))
        });
        let leading = if self.is_unchanged() { &[Version::Stable][..] } else { self.leading() };
        let vacant = leading.iter().filter_map(|version| {
            let release = self.releases[*version]?.release;
            Some((named(*version, release), Visited { weight: NonZero::<u32>::MIN, members: BTreeMap::new(), routes: self.routes(*version, known) }))
        });
        vacant.chain(shares).filter(|(_, version)| is_called || !version.routes.is_empty()).collect()
    }

    fn databases(&self, state: &Snapshot) -> BTreeSet<Database> {
        [self.releases.candidate, self.releases.stable].into_iter().flatten().flat_map(|release| received(state, &release.contents.app)).collect()
    }

    fn workers(&self, state: &Snapshot) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
        let Replicas { members, drained, .. } = self.replicas;
        let working = members.values().filter(|member| matches!(member.service, Service::Starting { .. } | Service::Serving)).map(|member| member.release).collect::<BTreeSet<_>>();
        let going = members.values().map(|member| member.release).filter(|release| !working.contains(release)).collect();
        if self.is_down || self.databases(state).is_empty() { (BTreeSet::new(), BTreeSet::new()) } else { (working.into_iter().filter(|release| drained.contains_key(release)).collect(), going) }
    }

    fn deadline(&self, member: &Member) -> Timestamp {
        let startup = self.declared[self.version_of(member)].as_ref().map_or(Ready::within(), |declared| declared.run.keep.starts_within());
        match member.copies {
            Copies::Numbered(_) => after(Timestamp::now(), startup),
            Copies::Counted { .. } => pods::until(startup),
        }
    }

    fn listener(&self, member: &Member) -> Option<(NonZero<u16>, traefik::Protocol)> {
        let declared = self.declared[self.version_of(member)].as_ref().or(self.declared.stable.as_ref()).or(self.declared.candidate.as_ref());
        Some((member.ports.keys().next().copied().or(declared?.run.port)?, declared?.protocol))
    }
}

// --- [ROUNDS]

#[derive(Clone, Copy)]
enum Step {
    Start,
    Resume,
    Compare,
    Update(Version),
    Confirm,
    Stop,
    Discard,
    Forget,
}

enum Change {
    Started { copy: Resumed, until: Option<Timestamp> },
    Fitting { release: Uuid, given: Option<BTreeSet<Generation>> },
    Unfitting { release: Uuid },
    Unscaled,
    Postponed,
    Stopped,
    Removed,
}

#[derive(Default)]
struct Round {
    starting: Vec<(ComputeTarget, Version, usize)>,
    scaled: BTreeMap<String, usize>,
    leaving: BTreeSet<String>,
    ending: BTreeSet<String>,
    steps: BTreeMap<String, Step>,
}

impl Round {
    fn down(state: &Snapshot, process: &Process<'_>) -> Self {
        let leaves = |member: &Member| process.is_down || process.withheld.contains(&member.on);
        let members = process.replicas.members.iter().filter(|(_, member)| leaves(member));
        let is_ending = |member: &Member| member.fits.is_empty() && matches!(member.service, Service::Leaving { .. });
        let unmarked = members.clone().filter(|(_, member)| !is_ending(member)).map(|(name, _)| name.clone());
        let reached = members.filter(|(_, member)| !process.closed.contains(&member.on) && !process.silent.contains(&member.on));
        let steps = reached.filter_map(|(name, member)| Some((name.clone(), ending(state, &member.on)?)));
        Self { ending: unmarked.collect(), steps: steps.collect(), ..Self::default() }
    }

    fn new(state: &Snapshot, process: &Process<'_>, workload: &Workload<ComputeTarget, (String, usize)>) -> Self {
        let (actions, members, now) = (workload.actions(process.split), &process.replicas.members, Timestamp::now());
        let is_reached = |member: &Member| !process.closed.contains(&member.on) && !process.silent.contains(&member.on) && available(state, &member.on).retains_work();
        let is_returning = |member: &Member| matches!(available(state, &member.on), Availability::Cordoned { cause: Cause::Return, .. });
        let goes_back = process.split == Split::Stable && process.releases.candidate.is_some();
        let spare = if process.replicas.serving().any(|(_, member)| is_returning(member)) && !process.excludes() && !goes_back {
            process.carrying(state).total().saturating_sub(workload.desired)
        } else {
            usize::MAX
        };

        let started = actions.iter().filter_map(|action| if let Action::Start { place, version } = action { Some((*place, *version)) } else { None });
        let started = started.filter(|(_, version)| *version == Version::Candidate || process.failing.is_empty()).sorted().dedup_with_count();
        let (added, starting): (HashMap<_, _>, Vec<_>) = started.partition_map(|(copies, (on, version))| match process.counted(on, version) {
            Some(name) => Either::Left((name.clone(), copies)),
            None => Either::Right((on.clone(), version, copies)),
        });
        let resumed = actions.iter().filter_map(|action| if let Action::Resume((name, _)) = action { Some(name.clone()) } else { None }).counts();
        let drained = actions.iter().filter_map(|action| if let Action::Drain((name, _)) = action { Some(name.clone()) } else { None });
        let (visited, others): (Vec<_>, Vec<_>) = drained.partition(|name| members.get(name).is_some_and(|member| process.is_visited(state, member)));
        let drained = others.into_iter().chain(visited.into_iter().take(spare)).counts();

        let count = |counts: &HashMap<String, usize>, name: &String| counts.get(name).copied().unwrap_or_default();
        let next = |name: &String, member: &Member| {
            let ready = if member.service == Service::Serving { member.copies.ready() } else { 0 };
            (ready + count(&resumed, name) + count(&added, name)).saturating_sub(count(&drained, name))
        };
        let leaving = members.iter().filter(|(name, member)| drained.contains_key(*name) && next(name, member) == 0).map(|(name, _)| name.clone()).collect();
        let scaled = members.iter().filter(|(name, member)| is_reached(member) && !process.failing.contains(*name)).filter_map(|(name, member)| {
            let Copies::Counted { wanted, .. } = member.copies else { return None };
            Some((name.clone(), next(name, member))).filter(|(_, copies)| *copies > 0 && *copies != wanted)
        });
        let scaled = scaled.collect::<BTreeMap<_, _>>();

        let reached = || members.iter().filter(|(_, member)| is_reached(member));
        let outdated = reached().filter(|(_, member)| member.service == Service::Serving).filter_map(|(name, member)| {
            let version = process.current(member)?;
            (process.releases[version]?.release != member.settings).then(|| (name.clone(), Step::Update(version)))
        });
        let moved = reached().filter_map(|(name, member)| {
            let is_awaited = resumed.contains_key(name) || added.contains_key(name);
            let is_renewed = member.service == Service::Serving && member.copies.number().is_none() && process.outdated.contains(name) && member.retry.is_none_or(|retry| retry.after <= now);
            let is_growing = !member.copies.is_settled() && next(name, member) > 0;
            let is_due = scaled.contains_key(name) || (is_awaited || is_growing) && !process.asked.contains(name);
            let step = match (is_due, member.service) {
                (true, _) if member.id.is_none() && matches!(member.copies, Copies::Counted { .. }) => Step::Start,
                _ if is_renewed && !process.asked.contains(name) => Step::Start,
                (true, _) => Step::Resume,
                (false, Service::Starting { .. }) if !is_awaited => Step::Discard,
                (false, _) => return None,
            };
            Some((name.clone(), step))
        });
        let stopped = actions.iter().filter_map(|action| if let Action::Stop((name, _)) = action { Some((name.clone(), Step::Stop)) } else { None });
        let down = Self::down(state, process);
        let steps = outdated.chain(moved).chain(stopped).chain(down.steps).filter(|(name, _)| !process.failing.contains(name)).collect();
        Self { starting, scaled, leaving, steps, ..down }
    }

    const fn is_empty(&self) -> bool { self.starting.is_empty() && self.leaving.is_empty() && self.ending.is_empty() && self.steps.is_empty() }
}

struct Publishing {
    unlocated: Vec<(ProcessReference, DeploymentError)>,
    unpublished: Vec<(ProcessReference, DeploymentError)>,
    absent: BTreeMap<Address, BTreeSet<String>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONVERGENCE]

pub(crate) async fn place(run: &Run, operator: &Operator<'_>, assigned: &BTreeMap<ProcessReference, (Desired, Assignment)>) -> Result<Option<Waiting>, DeploymentError> {
    let scope = Scope::write(assigned.keys().map(|process| Address::from(process).operation()));
    let command = format!("place {}", assigned.keys().format(", "));
    let placing = operator.claimed(run, scope, command, async |claim| {
        let recording = claim.update(|next| {
            for (process, (desired, assignment)) in assigned {
                let places = assignment.targets().map(|(on, copies)| (on, copies.get())).collect();
                let address = Address::from(process);
                let (members, drained) = next.replicas.remove(&address).map_or_default(|Replicas { members, drained, .. }| (members, drained));
                next.replicas.insert(address, Replicas { desired: *desired, places, members, drained });
            }
            Ok::<_, DeploymentError>(())
        });
        recording.await
    });
    match placing.await {
        Err(DeploymentError::Store(StateFailure::Held { holder, .. })) => Ok(Some(Waiting::Claimed(holder))),
        placed => placed.map(|()| None),
    }
}

pub(crate) async fn compare(run: &Run, operator: &Operator<'_>, platform: &impl Platform, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
    claimed(run, operator, platform, processes, async |convergence| boxed(|| convergence.compare()).await).await
}

pub(crate) async fn converge(run: &Run, operator: &Operator<'_>, platform: &impl Platform, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
    replace(run, operator, platform, processes, &BTreeSet::new()).await
}

pub(crate) async fn replace(
    run: &Run,
    operator: &Operator<'_>,
    platform: &impl Platform,
    processes: &BTreeSet<ProcessReference>,
    stopping: &BTreeSet<ProcessReference>,
) -> Result<Converged, DeploymentError> {
    claimed(run, operator, platform, processes, async |convergence| boxed(|| convergence.converge(stopping)).await).await
}

pub(crate) async fn reap(run: &Run, operator: &Operator<'_>, platform: &impl Platform, processes: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
    let state = run.bounded(async || operator.state().await).await?;
    let has_left = |member: &Member| matches!(member.service, Service::Leaving { .. } | Service::Stopped) || available(&state, &member.on) == Availability::Absent;
    let is_left = |process: &Process<'_>| process.is_undeclared() || process.replicas.members.values().any(has_left);
    let left = processes.iter().filter(|process| Process::read(&state, process, &Progress::default()).as_ref().is_some_and(is_left)).cloned().collect::<BTreeSet<_>>();
    if left.is_empty() {
        return Ok(Converged::default());
    }
    claimed(run, operator, platform, &left, async |convergence| boxed(|| convergence.reap()).await).await
}

pub(crate) async fn hand_over(run: &Run, operator: &Operator<'_>, platform: &impl Platform, (claim, before): (&Claim, &Snapshot), owner: &Address) -> Result<Converged, DeploymentError> {
    let state = claim.current().await?;
    let former = before.published().filter(|(workload, _)| workload.root() == owner.root()).map(|(_, publication)| publication).collect::<Vec<_>>();
    let is_given = |led: LedRoute<'_>| former.iter().any(|publication| publication.carries(led));
    let taking = selected(operator, &state, |process, environment| process.lacks(&state, environment, |led| process.address.root() == owner.root() || is_given(led)))?;
    if taking.is_empty() {
        return Ok(Converged::default());
    }
    claimed(run, operator, platform, &taking, async |convergence| boxed(|| convergence.take_over()).await).await
}

pub(crate) fn unsettled(operator: &Operator<'_>, state: &Snapshot) -> Result<BTreeSet<ProcessReference>, DeploymentError> {
    selected(operator, state, |process, environment| !process.is_settled(state, environment))
}

fn selected(operator: &Operator<'_>, state: &Snapshot, is_chosen: impl Fn(&Process<'_>, &Environment) -> bool) -> Result<BTreeSet<ProcessReference>, DeploymentError> {
    let copied = state.replicas.keys().filter_map(|workload| ProcessReference::try_from(workload).ok()).collect::<BTreeSet<_>>();
    let progress = Progress { down: down(operator, state, &copied)?, ..Progress::default() };
    let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: operator.name() })?;
    let is_selected = |reference: &ProcessReference| Process::read(state, reference, &progress).is_some_and(|process| is_chosen(&process, environment));
    Ok(copied.iter().filter(|process| is_selected(process)).cloned().collect())
}

pub(crate) fn has_to_stop(state: &Snapshot, process: &ProcessReference) -> bool {
    Process::read(state, process, &Progress::default()).is_some_and(|process| process.is_declared() && !process.stands_aside())
}

pub(crate) fn is_unprepared(state: &Snapshot, process: &ProcessReference, on: &ComputeTarget) -> bool {
    Process::read(state, process, &Progress::default()).is_some_and(|process| process.unprepared(state, on).is_some())
}

pub(crate) fn is_starting(state: &Snapshot, process: &ProcessReference) -> bool {
    let progress = Progress::default();
    let is_due = |process: Process<'_>| {
        let is_begun = |member: &Member| matches!(member.service, Service::Starting { .. }) && available(state, &member.on).retains_work();
        let lacks_copies = |(on, copies): (&ComputeTarget, usize)| available(state, on).accepts_work() && process.serves(on) < copies && process.unprepared(state, on).is_none();
        process.replicas.members.values().any(is_begun) || process.placed().any(lacks_copies)
    };
    Process::read(state, process, &progress).is_some_and(is_due)
}

pub(crate) fn serving<'state>(state: &'state Snapshot, process: &'state ProcessReference) -> Vec<(&'state ComputeTarget, Uuid)> {
    let read = Process::read(state, process, &Progress::default());
    read.map_or_default(|process| process.replicas.serving().map(|(_, member)| (&member.on, process.release_of(member))).collect())
}

fn fleet(
    platform: &impl Platform,
    state: &Snapshot,
    processes: &BTreeSet<ProcessReference>,
    fitting: BTreeMap<ProcessReference, BTreeMap<ComputeTarget, Option<usize>>>,
) -> Result<BTreeMap<ProcessReference, Workload<ComputeTarget, (String, usize)>>, DeploymentError> {
    let progress = Progress { fitting, ..Progress::default() };
    let copied = processes.iter().filter_map(|process| Process::read(state, process, &progress));
    copied.map(|process| Ok((process.reference.clone(), process.workload(state, &process.room(state, platform)?)))).collect()
}

async fn claimed<P: Platform>(
    run: &Run,
    operator: &Operator<'_>,
    platform: &P,
    processes: &BTreeSet<ProcessReference>,
    work: impl AsyncFnOnce(&Convergence<'_, P>) -> Result<Converged, DeploymentError>,
) -> Result<Converged, DeploymentError> {
    let environment = operator.environment.ok_or_else(|| DeploymentError::Unplanned { name: operator.name() })?;
    let scope = Scope::write(processes.iter().map(|process| Address::from(process).operation()));
    let command = format!("run {}", processes.iter().format(", "));
    let working = operator.claimed(run, scope, command, async |claim| {
        let convergence = Convergence { run, operator, environment, platform, claim, processes };
        run.bounded(async || work(&convergence).await).await
    });
    match working.await {
        Err(DeploymentError::Store(StateFailure::Held { holder, .. })) =>
            Ok(Converged { waiting: processes.iter().map(|process| (process.clone(), Waiting::Claimed(holder.clone()))).collect(), ..Converged::default() }),
        worked => worked,
    }
}

struct Convergence<'run, P> {
    run: &'run Run,
    operator: &'run Operator<'run>,
    environment: &'run Environment,
    platform: &'run P,
    claim: &'run Claim,
    processes: &'run BTreeSet<ProcessReference>,
}

impl<P: Platform> Convergence<'_, P> {
    fn read<'state>(&'state self, state: &'state Snapshot, progress: &Progress) -> Vec<Process<'state>> {
        self.processes.iter().filter_map(|process| Process::read(state, process, progress)).collect()
    }

    async fn compare(&self) -> Result<Converged, DeploymentError> {
        let progress = self.examined().await?;
        let fleet = fleet(self.platform, &self.claim.state(), self.processes, progress.fitting.clone())?;
        Ok(progress.finished(fleet))
    }

    async fn converge(&self, stopping: &BTreeSet<ProcessReference>) -> Result<Converged, DeploymentError> {
        let addresses = {
            let state = self.claim.state();
            let members = self.processes.iter().filter_map(|process| state.replicas.get(&Address::from(process))).flat_map(|replicas| replicas.members.values());
            self.platform.connectivity(&state).current_addresses(members, |machine| self.platform.running(&machine.clone().into()).is_some())
        };
        let mut progress = Progress { replacing: Some(stopping.clone()), addresses, ..self.examined().await? };
        loop {
            let state = self.claim.state();
            let processes = self.read(&state, &progress);
            let calculated = processes.iter().filter(|process| !progress.has_ended(process.reference)).map(|process| {
                if process.is_down {
                    return Ok((process, Round::down(&state, process)));
                }
                let room = process.room(&state, self.platform);
                room.map(|room| (process, Round::new(&state, process, &process.workload(&state, &room)))).map_err(|error| (process.reference.clone(), error))
            });
            let (rounds, uncalculated): (Vec<_>, Vec<_>) = calculated.partition_result();
            let is_choosing = |(process, round): &(&Process<'_>, Round)| !round.leaving.is_empty() && !process.databases(&state).is_empty();
            if progress.busy.is_none() && rounds.iter().any(is_choosing) {
                progress.busy = Some(self.busy(&state, &processes).await);
                continue;
            }
            let rounds = rounds.into_iter().filter(|(_, round)| !round.is_empty()).collect::<Vec<_>>();
            let recording = rounds.iter().map(async |(process, round)| (process.reference, self.begin(process, round, &progress.taken).await));
            let (begun, unbegun): (BTreeMap<_, _>, Vec<_>) = join_all(recording).await.into_iter().map(|(process, (steps, errors))| ((process, steps), attributed(process, errors))).unzip();
            progress = progress.with(uncalculated.into_iter().chain(unbegun.into_iter().flatten()), Extent::Starts)?;
            let unopened = self.open(&progress).await?;
            progress = progress.with(unopened, Extent::Starts)?;

            let recorded = self.claim.state();
            let publishing = self.read(&recorded, &progress).into_iter().filter(|process| !progress.has_ended(process.reference)).collect::<Vec<_>>();
            let Publishing { unlocated, unpublished, absent } = self.publish(&recorded, &publishing).await;
            for (process, copies) in &absent {
                self.record(process, copies.iter().map(|copy| (copy, Change::Stopped)).collect()).await?;
            }
            let (unwithdrawn, unpublished): (Vec<_>, Vec<_>) = unpublished.into_iter().partition(|(process, _)| progress.down.contains(process));
            for (process, error) in unwithdrawn {
                tracing::warn!(%process, error = %Report::new(error), "could not take the copies out of the routes, and ends them all the same");
            }
            progress = progress.with(unlocated, Extent::Publication)?.with(unpublished, Extent::Process)?;
            if rounds.is_empty() && absent.is_empty() {
                break;
            }
            progress.asked.extend(begun.values().flatten().filter(|(_, step)| matches!(step, Step::Start | Step::Resume)).map(|(name, _)| name.clone()));
            let current = self.read(&recorded, &progress);
            let performing = current.iter().filter(|process| !progress.has_ended(process.reference)).filter_map(|process| Some((process, begun.get(process.reference)?)));
            let performed = join_all(performing.map(async |(process, steps)| attributed(process.reference, self.perform(process, steps).await))).await;
            progress = progress.with(performed.into_iter().flatten(), Extent::Starts)?;
        }
        let state = self.claim.state();
        let processes = self.read(&state, &progress);
        self.mark(&state, &processes, |process, release| process.replicas.drained.get(&release) != Some(&Drain::Acknowledged)).await?;
        let unavailable = processes.iter().filter(|process| !progress.has_ended(process.reference)).filter_map(|process| Some((process.reference.clone(), process.unavailable(&state)?)));
        let unavailable = unavailable.collect::<Vec<_>>();
        progress.waiting.extend(unavailable);
        let emptied = processes.iter().filter(|process| process.is_down && process.replicas.members.is_empty()).map(|process| process.reference.clone()).collect();
        let fleet = fleet(self.platform, &state, self.processes, progress.fitting.clone())?;
        Ok(progress.without(&emptied).finished(fleet))
    }

    // --- [MEMBERS]

    async fn examined(&self) -> Result<Progress, DeploymentError> {
        let progress = Progress { down: down(self.operator, &self.claim.state(), self.processes)?, ..Progress::default() };
        let unexamined = self.examine(&progress).await;
        let (fitting, unmeasured) = self.measure(&progress).await;
        Progress { fitting, ..progress }.with(unexamined.into_iter().chain(unmeasured), Extent::Starts)
    }

    async fn measure(&self, progress: &Progress) -> (BTreeMap<ProcessReference, BTreeMap<ComputeTarget, Option<usize>>>, Vec<(ProcessReference, DeploymentError)>) {
        let state = self.claim.state();
        let processes = self.read(&state, progress);
        let changing = processes.iter().filter(|process| !process.is_down && !process.is_even(&state));
        let places =
            changing.flat_map(|process| process.placed().filter(|(on, _)| matches!(on, ComputeTarget::Cluster(_)) && process.unprepared(&state, on).is_none()).map(move |(on, _)| (process, on)));
        let measured = places.filter_map(|(process, on)| Some((process, on, process.releases[process.next()]?, process.declared[process.next()].as_ref()?)));
        let measured = measured.map(async |(process, on, release, declared)| {
            let measuring = async { self.runtime(on).await?.fitting(process.counted(on, process.next()), &declared.run, &release).await };
            match measuring.await {
                Ok(fitting) => Either::Left((process.reference.clone(), [(on.clone(), fitting)])),
                Err(error) => Either::Right((process.reference.clone(), located_at(on, error))),
            }
        });
        let (fitting, unmeasured): (Vec<_>, Vec<_>) = join_all(measured).await.into_iter().partition_map(core::convert::identity);
        (grouped(fitting), unmeasured)
    }

    async fn examine(&self, progress: &Progress) -> Vec<(ProcessReference, DeploymentError)> {
        let state = self.claim.state();
        let processes = self.read(&state, progress);
        let examined = processes.iter().filter(|process| !process.is_down).map(async |process| {
            let images = |on: &ComputeTarget| [process.releases.candidate, process.releases.stable].map(|release| release.and_then(|release| release.images.get(on)));
            let is_compared = process.has_candidate() || process.releases.candidate.is_none();
            let is_comparable = |member: &Member| !is_compared && process.fits(member, Version::Stable) && !process.fits(member, Version::Candidate) && images(&member.on).iter().all_equal();
            let is_returning = |member: &Member| matches!(available(&state, &member.on), Availability::Cordoned { cause: Cause::Return, .. });
            let is_unseen = |member: &Member| is_returning(member) || self.platform.running(&member.on).zip(member.id.as_deref()).is_some_and(|(running, id)| !running.contains(id));
            let steps = process.replicas.members.iter().filter(|(_, member)| available(&state, &member.on).retains_work()).filter_map(|(name, member)| match member.service {
                Service::Serving | Service::Leaving { .. } if is_unseen(member) => Some((name.clone(), Step::Confirm)),
                Service::Serving if is_comparable(member) => Some((name.clone(), Step::Compare)),
                Service::Starting { .. } | Service::Serving | Service::Leaving { .. } | Service::Stopped => None,
            });
            attributed(process.reference, self.perform(process, &steps.collect::<BTreeMap<_, _>>()).await)
        });
        join_all(examined).await.into_iter().flatten().collect()
    }

    async fn begin(
        &self,
        process: &Process<'_>,
        Round { starting, scaled, leaving, ending, steps }: &Round,
        taken: &BTreeMap<ComputeTarget, BTreeSet<NonZero<u16>>>,
    ) -> (BTreeMap<String, Step>, Vec<DeploymentError>) {
        let reaching = starting.iter().map(async |(on, version, copies)| {
            let runtime = self.runtime(on).await?;
            let occupied = runtime.occupied_ports().await.map_err(|error| located_at(on, error))?;
            Ok::<_, DeploymentError>((runtime, (on, taken.get(on).into_iter().flatten().copied().chain(occupied).collect::<BTreeSet<_>>()), *version, *copies))
        });
        let (reached, unreached): (Vec<_>, Vec<_>) = join_all(reaching).await.into_iter().partition_result();
        let both = [process.releases.candidate, process.releases.stable].into_iter().flatten().map(|release| release.release);
        let both = both.filter(|_| process.is_unchanged()).collect::<BTreeSet<_>>();
        let now = Timestamp::now();
        let recording = self.claim.update(|next| {
            let undeclared = || DeploymentError::Unplanned { name: process.reference.process.clone() };
            let mut started = BTreeMap::new();
            for (runtime, (on, occupied), version, copies) in &reached {
                let (release, declared) = process.releases[*version].zip(process.declared[*version].as_ref()).ok_or_else(undeclared)?;
                let fits = both.iter().copied().chain([release.release]).collect();
                let members = runtime.members((on, occupied), &declared.run, (release.release, &fits), *copies, next);
                started.extend(members.keys().map(|name| (name.clone(), Step::Start)));
                let recorded = &mut next.replicas.get_mut(&process.address).ok_or_else(undeclared)?.members;
                for (name, member) in members {
                    recorded.entry(name).or_insert(member);
                }
            }
            let Some(Replicas { members, drained, .. }) = next.replicas.get_mut(&process.address) else { return Ok(started) };
            for (_, member) in members.iter().filter(|(name, _)| process.is_down && ending.contains(*name)) {
                drained.entry(member.release).or_insert(Drain::Requested);
            }
            for (name, member) in members {
                match (ending.contains(name), leaving.contains(name)) {
                    (true, _) => (member.service, member.fits) = (Service::Leaving { until: now }, BTreeSet::new()),
                    (false, true) => member.service = Service::Leaving { until: member.drained_by(now) },
                    (false, false) => {
                        let until = process.deadline(member);
                        scaled.get(name).into_iter().for_each(|copies| member.copies = member.copies.scaled(*copies, until));
                    }
                }
            }
            Ok::<_, DeploymentError>(started)
        });
        let recorded = OptionFuture::from((!reached.is_empty() || !scaled.is_empty() || !leaving.is_empty() || !ending.is_empty()).then_some(recording)).await.transpose();
        let (started, unrecorded) = match recorded {
            Ok(started) => (started.unwrap_or_default(), None),
            Err(error) => (BTreeMap::new(), Some(error)),
        };
        (iter::chain(steps.iter().map(|(name, step)| (name.clone(), *step)), started).collect(), unreached.into_iter().chain(unrecorded).collect())
    }

    async fn perform(&self, process: &Process<'_>, steps: &BTreeMap<String, Step>) -> Vec<DeploymentError> {
        let members = steps.iter().filter_map(|(name, step)| Some((name, process.replicas.members.get(name)?, *step))).filter(|(_, member, _)| !process.closed.contains(&member.on));
        let performing = stream::iter(members).map(async |(name, member, step)| (name, boxed(|| self.settle(process, (name, member), step)).await));
        let performed = performing.buffer_unordered(self.run.parallel.get()).collect::<Vec<_>>().await;
        let (changes, errors): (Vec<_>, Vec<_>) = performed.into_iter().map(|(name, (change, error))| (change.map(|change| (name, change)), error)).unzip();
        let has_failed = errors.iter().flatten().any(|error| error.find::<Former>().is_some_and(|former| former.is_successor));
        let postponed = process.outdated.iter().filter(|_| has_failed).map(|name| (name, Change::Postponed));
        let changes = changes.into_iter().flatten().chain(postponed).collect::<Vec<_>>();
        let has_left = changes.iter().any(|(_, change)| matches!(change, Change::Removed));
        let recording = (!changes.is_empty()).then(|| self.record(&process.address, changes));
        let recorded = OptionFuture::from(recording).await.unwrap_or(Ok(()));
        let unruled = OptionFuture::from((has_left && recorded.is_ok()).then(|| self.close(&process.address))).await.unwrap_or_default();
        errors.into_iter().flatten().chain(recorded.err()).chain(unruled).collect()
    }

    async fn record(&self, process: &Address, changes: Vec<(&String, Change)>) -> Result<(), DeploymentError> {
        let recording = self.claim.update(|next| {
            let Some(Replicas { members, .. }) = next.replicas.get_mut(process) else { return Ok(()) };
            for (name, change) in changes {
                let Some(member) = members.get_mut(name) else { continue };
                match change {
                    Change::Started { copy: Resumed { id, ports, .. }, until } => {
                        (member.id, member.ports) = (Some(id), ports);
                        (member.copies, member.service) = match (until, member.service) {
                            (None, _) => (member.copies.reached(), Service::Serving),
                            (Some(_), Service::Serving) => (member.copies, Service::Serving),
                            (Some(until), Service::Starting { .. } | Service::Leaving { .. } | Service::Stopped) => (member.copies, Service::Starting { until }),
                        };
                    }
                    Change::Unscaled => member.copies = member.copies.kept(),
                    Change::Postponed => member.retry = Some(Retry::next(member.retry, Timestamp::now())),
                    Change::Fitting { release, given } => {
                        member.fits.insert(release);
                        given.into_iter().for_each(|credentials| (member.settings, member.credentials) = (release, credentials));
                    }
                    Change::Unfitting { release } => _ = member.fits.remove(&release),
                    Change::Stopped => member.service = Service::Stopped,
                    Change::Removed => drop(members.remove(name)),
                }
            }
            Ok(())
        });
        recording.await
    }

    // --- [CONTAINERS]

    async fn runtime(&self, on: &ComputeTarget) -> Result<Runtime<'_>, DeploymentError> { self.platform.runtime(on, self.claim).await.map_err(|source| unreached(on, source)) }

    async fn settle(&self, process: &Process<'_>, (name, member): (&str, &Member), step: Step) -> (Option<Change>, Option<DeploymentError>) {
        let version = match step {
            Step::Compare => Version::Candidate,
            Step::Update(version) => version,
            Step::Start | Step::Resume | Step::Confirm | Step::Stop | Step::Discard | Step::Forget => process.version_of(member),
        };
        let (change, error) = match self.step(process, (name, member), step).await {
            Ok(change) => (change, None),
            Err(failure) if is_silent(&failure) => (None, Some(located_at(&member.on, failure))),
            Err(failure) if failure.find::<StateFailure>().is_some() => (None, Some(failure)),
            Err(failure) if matches!(failure.find(), Some(KubernetesError::Pending { .. })) =>
                (None, Some(DeploymentError::foreign(failure.class(), Unended { on: member.on.clone(), source: failure }))),
            Err(failure) if matches!((step, member.service), (Step::Resume, Service::Serving)) => match self.unscale(name, member).await {
                Ok(()) => (Some(Change::Unscaled), Some(failure)),
                Err(cleanup) => (None, Some(located_at(&member.on, failure.cleanup(cleanup)))),
            },
            Err(failure) if matches!((step, member.service), (Step::Start | Step::Resume, Service::Starting { .. } | Service::Stopped)) => match self.discard(name, member).await {
                Ok(()) => (Some(Change::Removed), Some(contested(process, member, failure))),
                Err(cleanup) => (None, Some(located_at(&member.on, failure.cleanup(cleanup)))),
            },
            Err(failure) => (None, Some(failure)),
        };
        (change, error.map(|error| process.blamed(version, (name, member), error)))
    }

    async fn step(&self, process: &Process<'_>, (name, member): (&str, &Member), step: Step) -> Result<Option<Change>, DeploymentError> {
        let container = member.container(name);
        match step {
            Step::Start => self.start(process, (name, member)).await.map(|copy| {
                let begun = if let Service::Starting { until } = member.service { until } else { process.deadline(member) };
                Some(Change::Started { until: (!copy.is_ready).then_some(begun), copy })
            }),
            Step::Resume => {
                let runtime = self.runtime(&member.on).await?;
                let Some(Presence { id, is_active, started }) = runtime.find(container).await? else { return Ok(Some(Change::Removed)) };
                let is_returning = matches!(available(&self.claim.state(), &member.on), Availability::Cordoned { cause: Cause::Return, .. });
                let booted = self.platform.booted(&member.on);
                let is_cut_off = is_returning || started.is_none_or(|started| booted.is_some_and(|booted| started < booted));
                let begun = member.awaited_until().filter(|_| is_active || !is_cut_off);
                let copy = runtime.resume(&id, member, begun).await?;
                Ok(Some(Change::Started { until: (!copy.is_ready).then(|| begun.unwrap_or_else(|| process.deadline(member))), copy }))
            }
            Step::Compare => self.adopt(process, (name, member), Version::Candidate, false).await,
            Step::Update(version) => self.adopt(process, (name, member), version, true).await.map(|change| change.or_else(|| Some(Change::Unfitting { release: process.releases[version]?.release }))),
            Step::Confirm => Ok(match self.runtime(&member.on).await?.find(container).await? {
                Some(Presence { is_active: true, .. }) => None,
                Some(Presence { is_active: false, .. }) => Some(Change::Stopped),
                None => Some(Change::Removed),
            }),
            Step::Stop => {
                self.runtime(&member.on).await?.stop(container).await?;
                match member.copies {
                    Copies::Numbered(_) if process.outdated.contains(name) => self.discard(name, member).await.map(|()| Some(Change::Removed)),
                    Copies::Numbered(_) => Ok(Some(Change::Stopped)),
                    Copies::Counted { .. } => Ok(Some(Change::Removed)),
                }
            }
            Step::Discard => self.discard(name, member).await.map(|()| Some(Change::Removed)),
            Step::Forget => Ok(Some(Change::Removed)),
        }
    }

    async fn start(&self, process: &Process<'_>, (name, member): (&str, &Member)) -> Result<Resumed, DeploymentError> {
        let release = process.releases[process.version_of(member)].ok_or_else(|| DeploymentError::Unplanned { name: process.reference.process.clone() })?;
        let entering = member.on.try_as_machine_ref().map(|on| Box::pin(admit(self.run, (self.operator, self.claim), self.platform, (&process.address, on))));
        OptionFuture::from(entering).await.transpose()?;
        let (runtime, state) = (self.runtime(&member.on).await?, self.claim.current().await?);
        let starting = self.platform.supply(&state, (process.reference, &release, &member.on), async |Supply { version, paths, credentials }| {
            let volumes = version.process.mounts.values().filter_map(|volume| Some((volume.clone(), state.volumes.named.get(volume)?.source()))).collect::<BTreeMap<_, _>>();
            let addresses = member.on.try_as_machine_ref().map(|machine| self.platform.connectivity(&state).addresses(machine));
            let is_serving = member.service == Service::Serving;
            let giving = self.claim.update(|next| {
                if let Some(member) = next.replicas.get_mut(&process.address).and_then(|replicas| replicas.members.get_mut(name)) {
                    (member.paths, member.addresses) = (paths, addresses);
                    (member.credentials, member.volumes) = if is_serving { (&credentials | &member.credentials, member.volumes.clone()) } else { (credentials.clone(), volumes.clone()) };
                }
                Ok::<_, DeploymentError>(())
            });
            giving.await?;
            let state = self.claim.current().await?;
            let connectivity = self.platform.connectivity(&state);
            let closed = self.rule(&connectivity, (&process.address, &unopened(&connectivity, &process.address)), open_copies).await;
            let own = closed.into_iter().find(|error| error.find::<Unreached>().is_none_or(|unreached| unreached.on == member.on));
            own.map_or(Ok(()), Err)?;
            let calls = connectivity.placement.dependencies.calls().filter(|(_, caller)| **caller == process.address).map(|(called, _)| called).collect::<BTreeSet<_>>();
            let naming = matches!(member.on, ComputeTarget::Cluster(_)).then(|| ingress::complete(self.run, self.operator, Some(self.claim), &connectivity, |workload| calls.contains(workload)));
            OptionFuture::from(naming).await.transpose()?;
            let ran = match runtime.run(&version, name, member).await {
                Err(error) if error.find::<Unprepared>().is_some_and(|unprepared| unprepared.missing == process.address) => {
                    let copies = member.copies.number().map_or(0, NonZero::get);
                    let reserving = async |claim: &Claim| self.platform.runtime(&member.on, claim).await?.reserve(&version, copies).await;
                    Box::pin(self.operator.briefly(self.claim, &process.address, format_args!("reserve the volumes of {}", process.reference), reserving)).await?;
                    self.claim.current_at(&process.address).await?;
                    runtime.run(&version, name, member).await
                }
                ran => ran,
            };
            let is_renewed = is_serving && ran.as_ref().is_ok_and(|copy| copy.is_ready);
            let given = is_renewed.then(|| {
                self.claim.update(|next| {
                    let member = next.replicas.get_mut(&process.address).and_then(|replicas| replicas.members.get_mut(name));
                    member.into_iter().for_each(|member| (member.credentials, member.volumes, member.retry) = (credentials.clone(), volumes.clone(), None));
                    Ok::<_, DeploymentError>(())
                })
            });
            OptionFuture::from(given).await.transpose()?;
            ran
        });
        starting.await
    }

    async fn adopt(&self, process: &Process<'_>, (name, member): (&str, &Member), version: Version, applies: bool) -> Result<Option<Change>, DeploymentError> {
        let Some(release) = process.releases[version] else { return Ok(None) };
        let (runtime, state) = (self.runtime(&member.on).await?, self.claim.current().await?);
        let adopting = self.platform.supply(&state, (process.reference, &release, &member.on), async |Supply { version, credentials, .. }| {
            let fits = runtime.adopt(&version, name, member, applies).await?;
            Ok(fits.then(|| Change::Fitting { release: release.release, given: applies.then_some(credentials) }))
        });
        adopting.await
    }

    async fn discard(&self, name: &str, member: &Member) -> Result<(), DeploymentError> { self.runtime(&member.on).await?.discard(member.container(name)).await }

    async fn unscale(&self, name: &str, member: &Member) -> Result<(), DeploymentError> {
        let kept = Member { copies: member.copies.kept(), ..member.clone() };
        self.runtime(&member.on).await?.resume(member.container(name), &kept, None).await.map(drop)
    }

    // --- [FIREWALL]

    async fn open(&self, progress: &Progress) -> Result<Vec<(ProcessReference, DeploymentError)>, DeploymentError> {
        let state = self.claim.current().await?;
        let connectivity = self.platform.connectivity(&state);
        let opening = self.processes.iter().filter(|process| !progress.has_ended(process) && !progress.down.contains(*process)).map(async |process| {
            let address = Address::from(process);
            let silent = progress.places(process, |obstacle| matches!(obstacle.waiting, Waiting::Silent(_)));
            let machines = unopened(&connectivity, &address).into_iter().filter(|machine| !silent.contains(&machine.clone().into())).collect();
            attributed(process, self.rule(&connectivity, (&address, &machines), open_copies).await)
        });
        Ok(join_all(opening).await.into_iter().flatten().collect())
    }

    async fn close(&self, process: &Address) -> Vec<DeploymentError> {
        let state = match self.claim.current().await {
            Ok(state) => state,
            Err(error) => return vec![error.into()],
        };
        let connectivity = self.platform.connectivity(&state);
        self.rule(&connectivity, (process, &connectivity.reached(process)), settle_copies).await
    }

    async fn rule(
        &self,
        connectivity: &Connectivity<'_>,
        (process, machines): (&Address, &BTreeSet<Id<{ Kind::Machine }>>),
        change: impl AsyncFn(&Claim, &Connectivity<'_>, &Address, (&Machine, &Client)) -> Result<(), DeploymentError>,
    ) -> Vec<DeploymentError> {
        let refused = configuration::rule((&self.operator.connections(self.environment), self.claim, connectivity), (process, machines), change).await;
        refused.into_iter().map(|(on, error)| located_at(&on, error)).collect()
    }

    // --- [VISITORS]

    async fn take_over(&self) -> Result<Converged, DeploymentError> {
        let (state, progress) = (self.claim.state(), Progress::default());
        let Publishing { unlocated, unpublished, .. } = self.publish(&state, &self.read(&state, &progress)).await;
        Ok(progress.with(unlocated, Extent::Publication)?.with(unpublished, Extent::Process)?.finished(BTreeMap::new()))
    }

    async fn publish(&self, state: &Snapshot, processes: &[Process<'_>]) -> Publishing {
        let (connections, connectivity) = (self.operator.connections(self.environment), self.platform.connectivity(state));
        let entrances = Entrances::new(&connections, self.claim);
        let unpublished = processes.iter().filter_map(|process| Some((process, process.unpublished(state, self.environment, Some(&connectivity.names(&process.address)))?)));
        let (gone, routed): (Vec<_>, Vec<_>) = unpublished.partition(|(_, visited)| visited.is_empty());
        let locating = routed.into_iter().map(async |(process, visited)| {
            let locating = visited.into_iter().map(async |(revision, Visited { weight, members, routes })| {
                let locating = members.into_iter().map(async |(name, member)| {
                    let locating = async {
                        let (port, protocol) = process.listener(member).ok_or_else(|| DeploymentError::Unplanned { name: process.reference.process.clone() })?;
                        self.runtime(&member.on).await?.backend(member.container(name), (&member.on, port, protocol), &connectivity.places(&process.address), &connectivity).await
                    };
                    locating.await.map_err(|error| (name, member, located_at(&member.on, error)))
                });
                let (backends, errors): (Vec<_>, Vec<_>) = join_all(locating).await.into_iter().partition_result();
                ((revision, ingress::Version { weight, backends, routes }), errors)
            });
            let (versions, errors): (Vec<_>, Vec<_>) = join_all(locating).await.into_iter().unzip();
            let is_absent = |member: &Member, error: &DeploymentError| {
                (process.is_former(member) || process.is_unchanged()) && (matches!(error.find(), Some(DockerError::Missing { .. })) || matches!(error.find(), Some(KubernetesError::Absent { .. })))
            };
            let (absent, errors): (Vec<_>, Vec<_>) = errors.into_iter().flatten().partition(|(_, member, error)| is_absent(member, error));
            let errors = errors.into_iter().map(|(name, member, error)| process.blamed(process.version_of(member), (name, member), error)).collect::<Vec<_>>();
            let absent = absent.into_iter().map(|(name, ..)| name.clone()).collect::<BTreeSet<_>>();
            ((process, versions.into_iter().collect::<ingress::Split>(), errors), (process.address.clone(), absent))
        });
        let (located, absent): (Vec<_>, BTreeMap<_, _>) = join_all(locating).await.into_iter().unzip();
        let (answered, unanswered): (Vec<_>, Vec<_>) = located.into_iter().partition(|(_, split, errors)| errors.is_empty() || split.values().any(|version| !version.backends.is_empty()));
        let splits = answered.iter().map(|(process, split, _)| (process.address.clone(), split.clone())).collect::<BTreeMap<_, _>>();
        let left = gone.iter().map(|(process, ..)| process.address.clone()).collect::<BTreeSet<_>>();
        let publishing = (!splits.is_empty()).then(|| Box::pin(entrances.publish(&splits, &connectivity)));
        let published = OptionFuture::from(publishing).await.transpose().map(drop);
        let withdrawing = (!left.is_empty()).then(|| Box::pin(entrances.withdraw(&left)));
        let withdrawn = OptionFuture::from(withdrawing).await.unwrap_or(Ok(()));
        let shared = |outcome: Result<(), PublishError>, processes: Vec<&ProcessReference>| {
            let error = outcome.err().map(|error| Arc::new(DeploymentError::from(error)));
            error.into_iter().flat_map(|error| processes.iter().map(|process| ((*process).clone(), Arc::clone(&error).into())).collect::<Vec<_>>()).collect::<Vec<_>>()
        };
        let unpublished = shared(published, answered.iter().map(|(process, ..)| process.reference).collect());
        let unwithdrawn = shared(withdrawn, gone.iter().map(|(process, ..)| process.reference).collect());
        let [unlocated, unanswered] = [answered, unanswered].map(|processes| processes.into_iter().flat_map(|(process, _, errors)| attributed(process.reference, errors)));
        Publishing {
            unlocated: unlocated.collect(),
            unpublished: unanswered.chain(unpublished).chain(unwithdrawn).collect(),
            absent: absent.into_iter().filter(|(_, copies)| !copies.is_empty()).collect(),
        }
    }

    // --- [WORKERS]

    async fn ask<T>(&self, database: &Database, work: impl AsyncFn(&mut PgConnection) -> Result<T, JobsError>) -> Option<T> {
        let asked = self.operator.administer(self.run, self.claim.into(), &database.instance, async |server| session(&server, &database.name, None, work).await);
        asked.await.inspect_err(|error| tracing::warn!(%database, error = %Report::new(error), "could not ask what its workers handle")).ok()
    }

    async fn busy(&self, state: &Snapshot, processes: &[Process<'_>]) -> BTreeSet<String> {
        let databases = processes.iter().filter(|process| !process.is_down).flat_map(|process| process.databases(state)).collect::<BTreeSet<_>>();
        let asking = databases.iter().map(async |database| self.ask(database, async |connection| Schema::default().statistics(connection).await).await);
        let workers = join_all(asking).await.into_iter().flatten().flat_map(|statistics| statistics.workers);
        workers.filter(|worker| !worker.handling.is_empty()).filter_map(|worker| worker.replica).collect()
    }

    async fn mark(&self, state: &Snapshot, processes: &[Process<'_>], is_asked: impl Fn(&Process<'_>, Uuid) -> bool) -> Result<HashSet<WorkerOrigin>, DeploymentError> {
        let marking = processes.iter().filter_map(|process| {
            let (returning, going) = process.workers(state);
            let going = going.into_iter().filter(|release| is_asked(process, *release)).collect::<BTreeSet<_>>();
            (!returning.is_empty() || !going.is_empty()).then_some((process, returning, going))
        });
        let marking = marking.collect::<Vec<_>>();
        if marking.is_empty() {
            return Ok(HashSet::new());
        }
        let recording = self.claim.update(|next| {
            let Snapshot { replicas, releases, .. } = next;
            for (process, _, going) in &marking {
                let Some(Replicas { members, drained, .. }) = replicas.get_mut(&process.address) else { continue };
                let present = [process.releases.candidate, process.releases.stable].into_iter().flatten().map(|release| release.release);
                let present = present.chain(members.values().map(|member| member.release)).collect::<BTreeSet<_>>();
                for release in going {
                    drained.entry(*release).or_insert(Drain::Requested);
                }
                drained.retain(|release, _| present.contains(release) || releases.find(*release).is_some());
            }
            Ok::<_, DeploymentError>(())
        });
        recording.await?;

        let origins = |process: &Process<'_>, releases: &BTreeSet<Uuid>| {
            let process = process.address.to_string();
            releases.iter().map(|release| WorkerOrigin { process: process.clone(), release: release.to_string() }).collect::<Vec<_>>()
        };
        let asked = marking.iter().flat_map(|(process, returning, going)| {
            let (returning, going) = (origins(process, returning), origins(process, going));
            process.databases(state).into_iter().map(move |database| (database, [(returning.clone(), going.clone())]))
        });
        let asking = grouped::<_, _, Vec<_>>(asked).into_iter().map(async |(database, origins)| {
            let (returning, going): (Vec<_>, Vec<_>) = origins.into_iter().unzip();
            let (returning, going) = (returning.concat(), going.concat());
            let schema = Schema::default();
            let work = async |connection: &mut PgConnection| {
                schema.resume(&mut *connection, &returning).await?;
                schema.drain(&mut *connection, &going).await?;
                if going.is_empty() { Ok(Vec::new()) } else { schema.open_work(&mut *connection).await }
            };
            let needed = self.ask(&database, work).await.map(|open| {
                let needed = open.into_iter().filter(|work| work.needs(|origin| going.contains(origin))).flat_map(|work| work.origins);
                needed.collect::<HashSet<_>>()
            });
            (database, needed.ok_or(going))
        });
        let answers = join_all(asking).await.into_iter().collect::<BTreeMap<_, _>>();
        let is_answered = |process: &Process<'_>| process.databases(state).iter().all(|database| answers.get(database).is_some_and(Result::is_ok));
        let acknowledging = self.claim.update(|next| {
            for (process, returning, going) in marking.iter().filter(|(process, ..)| is_answered(process)) {
                let Some(Replicas { drained, .. }) = next.replicas.get_mut(&process.address) else { continue };
                drained.retain(|release, _| !returning.contains(release));
                drained.extend(going.iter().map(|release| (*release, Drain::Acknowledged)));
            }
            Ok::<_, DeploymentError>(())
        });
        acknowledging.await?;
        Ok(answers.into_values().flat_map(|answer| answer.unwrap_or_else(HashSet::from_iter)).collect())
    }

    // --- [ENDS]

    async fn reap(&self) -> Result<Converged, DeploymentError> {
        let state = self.claim.state();
        let progress = Progress { down: down(self.operator, &state, self.processes)?, ..Progress::default() };
        let processes = self.read(&state, &progress);
        let Publishing { unlocated, unpublished, .. } = self.publish(&state, &processes).await;
        let progress = progress.with(unlocated, Extent::Publication)?.with(unpublished, Extent::Process)?;
        let reaping = processes.iter().filter(|process| !progress.has_ended(process.reference)).collect::<Vec<_>>();
        let needed = self.mark(&state, &processes, |_, _| true).await?;
        let is_needed = |process: &Process<'_>, member: &Member| needed.contains(&WorkerOrigin { process: process.address.to_string(), release: member.release.to_string() });
        let now = Timestamp::now();
        let left = reaping.iter().flat_map(|process| process.replicas.members.iter().map(move |(name, member)| (*process, name, member)));
        let open = left.filter(|(_, _, member)| matches!(member.service, Service::Leaving { until } if until > now));
        let open = open.map(|(_, name, member)| (member.container(name).to_owned(), member.on.clone())).collect::<BTreeMap<_, _>>();
        let connections = self.operator.connections(self.environment);
        let entrances = Entrances::new(&connections, self.claim);
        let counted = OptionFuture::from((!open.is_empty()).then(|| entrances.connections(&open))).await.unwrap_or_default();
        let is_idle = |name: &str, member: &Member| {
            let container = member.container(name);
            !counted.open.contains_key(container) && !counted.routed.contains(container) && !counted.unobserved.contains_key(&member.on)
        };
        let ending = reaping.iter().map(async |process| {
            let has_ended = |name: &str, member: &Member| match member.service {
                Service::Starting { .. } | Service::Serving => false,
                Service::Stopped => process.releases.candidate.is_none() || process.is_foreign(member) || process.outdated.contains(name),
                Service::Leaving { until } => !is_needed(process, member) && (until <= now || is_idle(name, member)),
            };
            let steps = process.replicas.members.iter().filter_map(|(name, member)| match available(&state, &member.on) {
                Availability::Absent => Some((name.clone(), Step::Forget)),
                Availability::Active | Availability::Cordoned { .. } => has_ended(name, member).then(|| (name.clone(), Step::Discard)),
                Availability::Ordered { .. } | Availability::Off { .. } | Availability::Lost { .. } => None,
            });
            attributed(process.reference, self.perform(process, &steps.collect::<BTreeMap<_, _>>()).await)
        });
        let ended = join_all(ending).await.into_iter().flatten().collect::<Vec<_>>();
        let progress = progress.with(ended, Extent::Starts)?;
        entrances.settle(&reaping.iter().map(|process| process.address.clone()).collect()).await?;
        let undeclared = reaping.iter().filter(|process| process.is_undeclared()).map(|process| process.address.clone()).collect::<Vec<_>>();
        let forgetting = self.claim.update(|next| {
            next.replicas.retain(|process, replicas| !(replicas.members.is_empty() && undeclared.contains(process)));
            Ok::<_, DeploymentError>(())
        });
        forgetting.await?;
        Ok(progress.finished(BTreeMap::new()))
    }
}

// --- [QUESTIONS]

fn down(operator: &Operator<'_>, state: &Snapshot, processes: &BTreeSet<ProcessReference>) -> Result<BTreeSet<ProcessReference>, DeploymentError> {
    let restoring = replacement::waiting(operator, state)?;
    let is_down = |process: &&ProcessReference| state.is_stopped() || restoring.iter().any(|workload| workload.contains(&Address::from(*process)));
    Ok(processes.iter().filter(is_down).cloned().collect())
}

fn ending(state: &Snapshot, on: &ComputeTarget) -> Option<Step> {
    match available(state, on) {
        Availability::Active | Availability::Cordoned { .. } => Some(Step::Discard),
        Availability::Absent => Some(Step::Forget),
        Availability::Lost { .. } if on.try_as_machine_ref().is_some_and(|machine| state.is_off(machine.name())) => Some(Step::Forget),
        Availability::Lost { .. } | Availability::Off { .. } | Availability::Ordered { .. } => None,
    }
}

fn available(state: &Snapshot, on: &ComputeTarget) -> Availability {
    let Some(id) = on.try_as_machine_ref() else { return Availability::Active };
    let declared = state.declared.as_ref().and_then(|named| named.machines.iter().find(|machine| machine.id == *id));
    let open = state.record(&Address::from(id).operation()).and_then(Record::open);
    let added = || open.map_or(Availability::Active, |request| Availability::Ordered { since: request.at });
    let is_known = open.is_some() || state.hosts.contains_key(id);
    if is_known { declared.map_or_else(added, |machine| state.availability(machine)) } else { Availability::Absent }
}

fn received(state: &Snapshot, app: &App) -> BTreeSet<Database> {
    let requests = app.resources.iter().filter(|(_, request)| matches!(request.queue_role(), Some(Role::Private | Role::Receiver)) || matches!(request, Request::Stream(_)));
    let homes = requests.filter_map(|(key, request)| {
        let logical = request.address(&app.id, key);
        let message = state.work(&logical).and_then(databases::Message::work);
        let (instance, name) = state.services.home(message.map_or(&logical, |message| &message.store))?;
        Some(Database { instance: instance.clone().into(), name: name.to_owned() })
    });
    homes.collect()
}

pub(crate) async fn open_jobs(run: &Run, operator: &Operator<'_>, (state, records): (&Snapshot, RecordSource<'_>)) -> OpenJobs {
    let contents = state.archived().filter_map(|(_, request)| Contents::work(&request.work));
    let databases = contents.flat_map(|contents| received(state, &contents.app)).collect::<BTreeSet<_>>();
    let asking = databases.iter().map(async |database| {
        let work = async |connection: &mut PgConnection| Schema::default().open_work(connection).await;
        let asked = operator.administer(run, records, &database.instance, async |server| session(&server, &database.name, None, work).await);
        asked.await.inspect_err(|error| tracing::warn!(%database, error = %Report::new(error), "could not ask which versions its open jobs need"))
    });
    join_all(asking).await.into_iter().collect()
}

fn attributed(process: &ProcessReference, errors: Vec<DeploymentError>) -> Vec<(ProcessReference, DeploymentError)> { errors.into_iter().map(|error| (process.clone(), error)).collect() }

fn located_at(on: &ComputeTarget, error: DeploymentError) -> DeploymentError { if is_silent(&error) && error.find::<Unreached>().is_none() { unreached(on, error) } else { error } }

fn is_silent(error: &DeploymentError) -> bool {
    error.leaves(None).all(|(_, leaf)| {
        leaf.find::<Unreached>().is_some()
            || leaf.find::<SshError>().is_some()
            || leaf.find::<DockerError>().is_some_and(DockerError::is_disconnected)
            || leaf
                .find::<KubernetesError>()
                .is_some_and(|failure| !matches!(failure, KubernetesError::Pending { .. }) && (failure.is_transient() || failure.status().is_some_and(|status| status.code == 401)))
            || matches!(leaf.find(), Some(PublishError::Unattended | PublishError::Unserved { .. }))
    })
}

fn contested(process: &Process<'_>, member: &Member, failure: DeploymentError) -> DeploymentError {
    let is_stated = |port: NonZero<u16>| [&process.declared.candidate, &process.declared.stable].into_iter().flatten().any(|declared| declared.run.published == Some(port));
    let port = match failure.find() {
        Some(DockerError::PortAllocated { port, .. }) => Some(*port).filter(|port| member.ports.values().contains(port) && !is_stated(*port)),
        _ => None,
    };
    match port {
        Some(port) => DeploymentError::foreign(failure.class(), Taken { on: member.on.clone(), port, source: failure }),
        None => failure,
    }
}
