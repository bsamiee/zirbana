use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use tokio::time::Instant;
use zirbana::errors::{Subject, grouped};
use zirbana::machine::assets::{Asset, Disk};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{environment::Environment, machine::Reach, names::Name, quantities::Size};
use zirbana_accounts::Location;
use zirbana_compute::offers::{self, Storage};
use zirbana_compute::quotas::{Charge, Slots, charges};
use zirbana_docker::{Project, projects};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{self, Compute, Evidence, Limits, Quota, Reservation};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::{Allocation, Schedule, SearchLimits};
use zirbana_placement::selection::{Change, Role};
use zirbana_placement::services::{BucketPolicy, Hosting, ShareKind};
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Request;
use zirbana_reachability::networks::Host;
use zirbana_rollouts::autoscaling::Desired;

use super::{Demand, Inventory, Machine, causes, each, unread};
use crate::application::{launching, pods};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::containers::volumes::{self, transfer, versions};
use crate::errors::refused;
use crate::machines::failure_domains::{failure_domain, offered, shared_archives, shared_losses};
use crate::machines::filesystems::exports;
use crate::machines::hosts::{Engine, Facts, Provision, Reached};
use crate::machines::storage::{attachments::Place, reserved};
use crate::network::certificates::issuances;
use crate::network::connectivity::hosts::{Reported, reported};
use crate::network::connectivity::private_routes::private_only;
use crate::network::ingress::dns::{self, Destinations};
use crate::network::ingress::{CertificateFiles, Gateway, Settings, edge, returnable};
use crate::operator::Operator;
use crate::plan::notes::Note;
use crate::plan::{Planner, Review, resources};
use crate::services::members;
use crate::state::availability::{Availability, Cause};
use crate::state::volumes::VolumeEntry;
use crate::state::work::databases::Database;
use crate::state::work::routes::Exposure;
use crate::state::work::workloads::Process;
use crate::state::work::{Infrastructure, Resource, Work};
use crate::state::{Snapshot, claimed};
use crate::{DeploymentError, FailureClass, RecordError};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EVIDENCE]

pub(crate) fn evidence<'observed>(
    project: &Project,
    hosts: impl IntoIterator<Item = (&'observed Name, &'observed Facts, Option<&'observed projects::Observation>)>,
    state: Option<&Snapshot>,
) -> (Evidence, BTreeMap<Name, String>) {
    let hosts = hosts.into_iter().collect_vec();
    let booted = grouped::<_, _, BTreeSet<_>>(hosts.iter().filter_map(|&(name, host, _)| Some((host.machine.boot_id.0.as_ref().ok()?, [name]))));
    let shared = booted.into_values().filter(|names| names.len() > 1).flat_map(|names| {
        let reasons = names.iter().map(|&name| (name.clone(), format!("its host is also declared as {}", names.iter().filter(|other| **other != name).format(", "))));
        reasons.collect_vec()
    });
    let shared = shared.collect::<BTreeMap<_, _>>();
    let machines = hosts.iter().map(|&(name, host, _)| {
        let limits = host.limits();
        (name.clone(), Limits { availability: if shared.contains_key(name) { inventory::Availability::Unreachable } else { limits.availability }, ..limits })
    });
    let instances = state.into_iter().flat_map(|state| &state.services.instances).filter_map(|(name, held)| Some((name, held, held.ownership.as_deref()?)));
    let units = hosts.iter().flat_map(|&(machine, host, refreshed)| {
        let named = host.workloads(project, refreshed).map(move |(owner, compute)| {
            let address = match (state, owner.root()) {
                (Some(state), Segment::Instance(name)) => state.services.address(name),
                _ => owner.into_owned(),
            };
            (address, compute)
        });
        named.chain(host.invocations().cloned()).map(move |(owner, compute)| ((owner, machine), (1, compute)))
    });
    let samples = units.into_grouping_map().reduce(|(count, most), _, (copies, next)| (count + copies, most.reserve(next)));
    let running = grouped(samples.iter().map(|((owner, name), &(copies, _))| (owner.clone(), [((*name).clone(), copies)])));
    let compute = grouped(samples.into_iter().map(|((owner, name), (_, limits))| (owner, [(name.clone(), limits)])));
    let servers = instances.map(|(name, held, owned)| (held.address(name), (owned.category, (&owned.engine).into())));
    let retained = state.map_or_default(|state| {
        let services = state.services.instances.iter().flat_map(|(name, instance)| state.service_volumes(name).map(move |volume| (instance.address(name), volume)));
        let named = state.volumes.named.iter().map(VolumeEntry::from).map(|volume| (volume.owner(), volume));
        grouped(services.chain(named).filter_map(|(owner, volume)| Some((owner, [volume.local_machine()?.clone()]))))
    });
    (Evidence { machines: machines.collect(), running, compute, retained, servers: servers.collect(), ..Evidence::default() }, shared)
}

fn recorded<'run>(state: &Snapshot, serving: impl IntoIterator<Item = &'run ProcessReference>) -> Evidence {
    let serving = serving.into_iter().filter_map(|process| {
        let address = Address::from(process);
        let on = &Process::work(state.work(&address)?)?.on;
        Some((address, on))
    });
    let serving = serving.collect_vec();
    let on_machines = serving.iter().map(|(address, on)| (address.clone(), on.iter().filter_map(|(target, copies)| Some((target.try_as_machine_ref()?.name().clone(), copies.get()))).collect()));
    let in_clusters = serving.iter().filter_map(|(address, on)| Some((address.clone(), on.iter().find_map(|(target, copies)| Some((target.try_as_cluster_ref()?.clone(), copies.get())))?)));
    let claimed = state.volumes.named.iter().filter_map(|(id, volume)| Some((Address::from(id), (volume.storage.targets().into_iter().find_map(ComputeTarget::try_as_cluster)?, 1))));
    let others = state.records.iter().filter(|(address, _)| address.kind() != Kind::Process).filter_map(|(address, record)| Some((address, &record.current.as_ref()?.work)));
    let (placed, present): (Vec<_>, _) = others.partition_map(|(address, work)| {
        let workload = match address.segments() {
            [Segment::Instance(name), Segment::Runtime] => Segment::Instance(name.clone()).into(),
            _ => address.clone(),
        };
        match located(work).map(|on| (on.name().clone(), 1)).collect::<BTreeMap<_, _>>() {
            on if on.is_empty() => Either::Right(workload),
            on => Either::Left((workload, on)),
        }
    });
    Evidence {
        running: placed.into_iter().chain(on_machines).collect(),
        clustered: in_clusters.chain(claimed).collect(),
        present,
        messages: grouped(state.records.iter().flat_map(|(address, record)| record.live().filter_map(messages).map(|held| (address.clone(), held)))),
        installed: state.services.instances.iter().filter_map(|(name, held)| Some((name.0.clone(), held.cluster()?.installation.clone()))).collect(),
        ..Evidence::default()
    }
}

pub(crate) fn standing(operator: &Operator<'_>, named: &Environment, (inventory, state): (&Inventory, &Snapshot)) -> Evidence {
    let hosts = inventory.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?, None)));
    let ((observed, _), recorded) = (evidence(&operator.project, hosts, Some(state)), recorded(state, []));
    let machines = named.machines.iter().map(|declared| {
        let name = declared.id.name();
        let limits = observed
            .machines
            .get(name)
            .map_or_else(|| Limits { availability: inventory::Availability::Ordered, ..Limits::default() }, |limits| Limits { availability: inventory::Availability::Active, ..limits.clone() });
        (name.clone(), Limits { failure_domain: state.failure_domain(declared), ..limits })
    });
    let copies = state.replicas.iter().map(|(process, replicas)| {
        let present = replicas.present().filter_map(|member| Some((member.on.try_as_machine_ref()?.name().clone(), member.copies.count())));
        (process.clone(), present.into_grouping_map().sum().into_iter().collect::<BTreeMap<_, _>>())
    });
    let beside = observed.running.into_iter().chain(recorded.running).filter(|(workload, _)| !state.replicas.contains_key(workload));
    Evidence {
        machines: machines.collect(),
        hosts: Inventory::with_filesystems(named, &reported((operator.document, named), (inventory, Some(state)), |_| None), Some(state)),
        running: grouped::<_, _, BTreeMap<_, _>>(beside).into_iter().chain(copies).collect(),
        compute: observed.compute,
        assigned: state.replicas.iter().map(|(process, replicas)| (process.clone(), replicas.places.iter().collect())).collect(),
        retained: members::retained(named, state, observed.retained),
        servers: observed.servers,
        connections: state.services.instances.values().flat_map(|instance| instance.copies.clone()).collect(),
        ..recorded
    }
}

pub(crate) fn moving(named: &Environment, (inventory, state): (&Inventory, &Snapshot), moving: &BTreeMap<ProcessReference, Desired>, standing: Evidence) -> Evidence {
    let machines = named.machines.iter().map(|declared| {
        let name = declared.id.name();
        let seen = standing.machines.get(name).filter(|limits| limits.availability == inventory::Availability::Active).cloned();
        let offered = inventory.machines.get(name).filter(|machine| machine.observed.is_some()).map(|machine| machine.limits(declared, false));
        let availability = match (state.availability(declared), seen.is_some()) {
            _ if state.is_given_back(&declared.id) => inventory::Availability::Unreachable,
            (Availability::Active, true) => inventory::Availability::Active,
            (Availability::Cordoned { cause: Cause::Return, .. }, true) if state.takes_work_again(&declared.id) => inventory::Availability::Active,
            (Availability::Cordoned { cause: Cause::Return, .. }, true) if !declared.is_permanent() => inventory::Availability::Ordered,
            (Availability::Cordoned { cause: Cause::Retirement, .. }, true) => inventory::Availability::Retiring,
            (Availability::Cordoned { .. }, true) => inventory::Availability::Cordoned,
            (Availability::Off { .. } | Availability::Lost { .. }, _) => inventory::Availability::Lost,
            (Availability::Absent, _) => offered.as_ref().map_or(inventory::Availability::Absent, |offered| offered.availability),
            (Availability::Ordered { .. }, _) if offered.is_some() => inventory::Availability::Ordered,
            (Availability::Ordered { .. }, _) | (Availability::Active | Availability::Cordoned { .. }, false) => inventory::Availability::Unreachable,
        };
        (name.clone(), Limits { availability, ..seen.or(offered).unwrap_or_default() })
    });
    let desired = moving.iter().map(|(process, desired)| (Address::from(process), desired.copies)).collect::<BTreeMap<_, _>>();
    let assigned = standing.assigned.into_iter().filter(|(process, _)| !desired.contains_key(process)).collect();
    Evidence { machines: machines.collect(), desired, assigned, quotas: inventory.charged().0, ..standing }
}

pub(crate) async fn settled(intent: &Intent, named: &Environment, change: Change, standing: Evidence, deadline: Option<Instant>) -> Result<Placement, DeploymentError> {
    let machines = standing.machines.into_iter().map(|(name, Limits { availability, failure_domain, .. })| {
        let uncounted = Limits { availability, cpus: Some(u32::MAX), memory_bytes: Some(u64::MAX), gpus: Some(u32::MAX), disk_bytes: Some(u64::MAX), failure_domain, ..Limits::default() };
        (name, uncounted)
    });
    solved(intent.schedule(named, change, Evidence { machines: machines.collect(), connections: BTreeMap::new(), ..standing }), deadline).await
}

pub(crate) async fn solved(schedule: Schedule, deadline: Option<Instant>) -> Result<Placement, DeploymentError> {
    let limits = SearchLimits { time: deadline.map(|end| end.saturating_duration_since(Instant::now()) / 2), .. };
    let solved = tokio::task::spawn_blocking(move || schedule.solve(limits)).await;
    Ok(solved.map_err(std::io::Error::from)??)
}

fn located(work: &Work) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
    let (one, many) = match work {
        Work::Container(container) => (container.on.as_ref().and_then(ComputeTarget::try_as_machine_ref), None),
        Work::Daemon(daemon) => (daemon.on.as_ref(), None),
        Work::Volume(volume) => (volume.on.as_ref().and_then(ComputeTarget::try_as_machine_ref), None),
        Work::Server(server) => (None, Some(&server.on)),
        _ => (None, None),
    };
    one.into_iter().chain(many.into_iter().flatten())
}

fn messages(request: &Request<Infrastructure>) -> Option<BTreeSet<String>> { Some(Database::work(&request.work)?.messages.iter().map(|binding| binding.native_name.clone()).collect()) }

impl Machine {
    fn limits(&self, declared: &zirbana::machine::Machine, is_whole: bool) -> Limits {
        let (offer, server) = (self.observed.as_ref().map(|offering| &offering.offer), self.server.as_ref());
        let is_resized = self.provision == Some(Provision::Resize);
        let capacity = match self.host.as_ref().map(Facts::limits) {
            Some(reached) if !(is_resized && is_whole) => reached,
            reached => {
                let hardware = [server.filter(|_| !is_resized).map(|server| &server.observed.hardware), offer.map(|offer| &offer.hardware)];
                let known = || hardware.into_iter().flatten();
                Limits {
                    availability: self.availability(declared),
                    cpus: known().find_map(|held| held.vcpus),
                    memory_bytes: known().find_map(|held| held.memory_bytes),
                    gpus: known().find_map(|held| held.gpus),
                    disk_bytes: match (self.provision, declared.boot.as_ref(), offer.and_then(|offer| offer.storage)) {
                        (Some(Provision::Allocate | Provision::Initialize), Some(boot), _) => Some(boot.size.0.get()),
                        (Some(Provision::Allocate | Provision::Initialize), None, Some(Storage::Included(bytes))) => Some(bytes),
                        _ => reached.as_ref().and_then(|reached| reached.disk_bytes),
                    },
                    ..reached.unwrap_or_default()
                }
            }
        };
        let sold = offer.and_then(|offer| offer.locations.iter().filter(|location| location.availability == offers::Availability::Offered).exactly_one().ok()).map(offered);
        let running = server.map(|server| &server.location).filter(|location| **location != Location::default());
        let cost = self.observed.as_ref().and_then(|offering| offering.rate().ok());
        Limits { failure_domain: failure_domain(declared, running.or(sold.as_ref())), cost, ..capacity }
    }

    fn availability(&self, declared: &zirbana::machine::Machine) -> inventory::Availability {
        let offer = self.observed.as_ref().map(|offering| &offering.offer);
        let is_sold = offer.is_none_or(|offer| !offer.is_unavailable());
        match (self.provision, self.server.as_ref()) {
            (Some(Provision::Allocate), _) if is_sold => inventory::Availability::Unordered,
            (Some(Provision::Allocate), _) => inventory::Availability::Absent,
            (Some(Provision::Resize), _) if !is_sold => inventory::Availability::Unreachable,
            (Some(_), _) if self.starts() => inventory::Availability::Ordered,
            (None, None) if !(is_sold && offer.is_some() && declared.reach() == Reach::Priced) => inventory::Availability::Unreachable,
            _ => inventory::Availability::Active,
        }
    }

    pub(crate) fn architectures(&self) -> &[Arch] {
        let host = self.host.as_ref().map(|host| core::slice::from_ref(&host.machine.architecture));
        let server = self.server.as_ref().map(|server| server.observed.hardware.architectures.as_slice());
        let offer = self.observed.as_ref().map(|offering| offering.offer.hardware.architectures.as_slice());
        [host, server, offer].into_iter().flatten().find(|known| !known.is_empty()).unwrap_or_default()
    }

    pub(crate) fn runs(&self, supported: &[Arch]) -> bool {
        let known = self.architectures();
        known.is_empty() || known.iter().any(|architecture| supported.contains(architecture))
    }

    pub(crate) fn starts(&self) -> bool { self.host.is_none() && self.provision.is_some_and(Provision::is_reconnecting) }
}

// --- [ASSIGNMENT]

impl Inventory {
    pub(crate) async fn assign(&mut self, planner: &Planner<'_>, requested: &Intent, state: Option<&Snapshot>, reached: &BTreeMap<Name, Reached>, deadline: Option<Instant>) -> Option<Placement> {
        let Planner { operator, named, .. } = planner;
        let hosts = self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?, None)));
        let (observed, shared) = evidence(&operator.project, hosts, state);
        let serving = requested.processes.iter().filter(|run| !run.trigger.is_task()).map(|run| &run.process);
        let repaired = state.filter(|_| matches!(planner.review, Review::Repair(_)));
        let released = repaired.map_or_default(|state| recorded(state, requested.processes.iter().map(|run| &run.process)).assignments());
        let waiting = repaired.into_iter().flat_map(|state| state.waiting.values()).filter(|release| planner.restores(release)).flat_map(|release| &release.placed);
        let waiting = waiting.filter(|(_, on)| !on.is_empty()).map(|(process, on)| (process.clone(), on.iter().collect()));
        let reviewed = planner.review.saved().into_iter().flat_map(|saved| &saved.placed).map(|(workload, on)| (workload.clone(), Assignment::Machines(on.clone())));
        let recorded = state.map_or_default(|state| recorded(state, serving));
        let desired = state.into_iter().flat_map(|state| &state.replicas).map(|(process, replicas)| (process.clone(), replicas.desired.copies)).collect();
        let mut standing = recorded.running;
        standing.retain(|workload, on| {
            let docker = matches!(workload.kind(), Kind::Container | Kind::Process) || observed.running.contains_key(workload);
            on.retain(|name, _| {
                self.machines.get(name).is_none_or(|machine| machine.provision != Some(Provision::Allocate) && (!docker || machine.host.as_ref().and_then(Facts::containers).is_none()))
            });
            !on.is_empty()
        });
        let images = planner.images(requested).filter_map(|(user, image)| Some((user, self.platforms.get(&image.whole())?))).collect_vec();
        let machines = named.machines.iter().filter_map(|declared| {
            let name = declared.id.name();
            let machine = self.machines.get(name)?;
            let limits = machine.limits(declared, planner.is_whole());
            let incompatible = images.iter().filter(|(_, supported)| !machine.runs(supported)).map(|(user, _)| user.clone()).collect();
            let is_reviewed = planner.review.machine().is_some_and(|cut| *cut.machine == declared.id);
            let is_back = is_reviewed && state.is_some_and(|state| state.takes_work_again(&declared.id));
            let availability = match state.map(|state| state.availability(declared)) {
                Some(Availability::Off { .. } | Availability::Lost { .. }) => inventory::Availability::Lost,
                Some(Availability::Cordoned { cause: Cause::Retirement, .. }) => limits.availability.min(inventory::Availability::Retiring),
                Some(Availability::Cordoned { .. }) if !is_back => limits.availability.min(inventory::Availability::Cordoned),
                Some(Availability::Absent | Availability::Ordered { .. } | Availability::Active | Availability::Cordoned { .. }) | None => limits.availability,
            };
            let availability = match availability {
                _ if shared.contains_key(name) => inventory::Availability::Unreachable,
                inventory::Availability::Unordered | inventory::Availability::Ordered if is_reviewed => inventory::Availability::Active,
                availability => availability,
            };
            Some((name.clone(), Limits { availability, incompatible, ..limits }))
        });
        let hosts = reported((operator.document, named), (self, state), |_| None);
        let (quotas, notes) = self.charged();
        let evidence = Evidence {
            machines: machines.collect(),
            running: grouped(observed.running.into_iter().chain(standing)),
            compute: observed.compute,
            retained: match state {
                Some(state) => members::retained(named, state, observed.retained),
                None => observed.retained,
            },
            servers: observed.servers,
            hosts: Self::with_filesystems(named, &hosts, state),
            desired,
            quotas,
            assigned: released.into_iter().chain(waiting).chain(reviewed).collect(),
            ..recorded
        };
        self.notes.extend(notes);
        self.failures.extend(shared.into_iter().map(|(name, reason)| unread(Segment::Machine(name), reason)));

        let domains = evidence.machines.iter().filter_map(|(name, limits)| Some((name.clone(), limits.failure_domain.clone()?))).collect::<BTreeMap<_, _>>();
        let mut away = members::away(named, &evidence);
        let solved = solved(requested.schedule(named, planner.selecting(), evidence), deadline).await;
        let is_away = |conflict: &PlacementConflict| {
            let PlacementConflict::Unsuitable { machine, .. } = conflict else { return false };
            let at = Subject::from(Address::from(Segment::Machine(machine.clone())));
            let is_silent = || self.failures.iter().flat_map(causes).any(|(subject, class, _)| subject == Some(&at) && class.is_transient());
            state.is_some_and(|state| state.is_down(machine)) || is_silent()
        };
        let solved = solved.map_err(|error| match error.into_source::<PlanError>() {
            Ok(PlanError::Conflicts(conflicts)) if conflicts.iter().any(is_away) => DeploymentError::foreign(FailureClass::Unavailable, PlanError::Conflicts(conflicts)),
            Ok(refused) => refused.into(),
            Err(error) => error,
        });
        let mut placement = solved.map_err(|error| self.unscheduled = Some(error)).ok()?;
        for instance in &mut placement.resources.instances {
            let staying = away.remove(&instance.address()).unwrap_or_default();
            if let Hosting::Machines { on, .. } = &mut instance.hosting {
                staying.into_iter().for_each(|member| _ = on.insert(member));
            }
        }
        placement.selection = planner.within(placement.selection);
        if planner.review.machine().is_some() {
            placement.routes.clone_from(&requested.routes);
        }

        let includes_target = |target: &Address| planner.includes(&placement, &claimed(target));
        let published = placement.routes.iter().filter(|route| route.route.target.declared().is_some_and(includes_target));
        let unsupported = core::mem::take(&mut self.unsupported_ttls).into_iter().filter_map(|(zone, error)| {
            named.public_ingress(published.clone().filter(|route| route.zone.id() == &zone))?;
            Some(error.at(&named.id))
        });
        self.fail(unsupported);
        let included = placement.allocations().filter(|allocation| placement.selection.role(allocation.workload) == Some(Role::Included));
        let demands = included.map(|allocation| (allocation.machine.name(), demand(&allocation))).into_grouping_map().sum();
        self.machines.iter_mut().for_each(|(name, machine)| machine.requested = demands.get(name).copied().unwrap_or_default());
        self.notes.extend(placement.interruption.map(|_| Note::UnfinishedPlacement));
        let unplaced = placement.unmet.iter().map(|(process, unmet)| Note::UnplacedCopies {
            process: process.clone(),
            placed: unmet.placed,
            desired: unmet.desired,
            limits: unmet.limits.iter().map(ToString::to_string).collect(),
        });
        self.notes.extend(unplaced);
        self.notes.extend(shared_losses(named, &placement, &domains));
        self.notes.extend(shared_archives(named, &placement, &domains, &hosts).await);
        self.notes.extend(members::described(named, &placement, state, &domains));
        self.notes.extend(versions::waiting(operator.document, &placement, state).into_iter().map(|(volume, programs)| Note::AwaitedVersion { volume, programs }));
        self.notes.extend(state.into_iter().flat_map(|state| transfer::due(&placement, state)));
        self.failures.extend(pods::unsupported((operator.document, named), &placement));
        self.failures.extend(placement.refused.iter().map(|(address, conflicts)| DeploymentError::from(PlanError::Conflicts(conflicts.clone())).at(address.clone())));
        let uncertified = edge::uncertified(&operator.accounts, &self.zones, published).await;
        let unreachable = crate::network::ingress::unreachable(named, &placement, |machine| state.is_some_and(|state| state.is_down(machine)));
        self.failures.extend(unreachable.into_iter().chain(uncertified).map(|(subject, error)| error.at(subject)));
        self.failures.extend(state.into_iter().flat_map(|state| resources::placement_conflicts(&placement, state, &operator.topology(named, None))));
        self.failures.extend(state.into_iter().flat_map(|state| departing_storage(planner, state, &placement)));
        self.failures.extend(placement.resources.instances.iter().filter_map(|instance| members::shortfall(named, instance, &domains)));
        self.failures.extend(placement.resources.volumes.iter().filter_map(volumes::unsupported));
        self.failures.extend(state.into_iter().flat_map(|state| exports::replaced_sources(named, state)).map(|(address, reason)| refused(&address, reason)));
        self.notes.extend(unrouted_buckets(&placement));
        let engines = reached.iter().filter_map(|(name, reached)| Some((name, reached.containers()?))).collect::<BTreeMap<_, _>>();
        let placed = resources::replicas(&placement, state);
        let is_declared = |volume: &VolumeEntry<'_>| match volume {
            VolumeEntry::Anonymous(point, _) => placed.contains(&point.replica),
            VolumeEntry::Named(id, _) => placement.resources.volumes.iter().any(|declared| declared.id == **id),
        };
        let (declared, left) = state.into_iter().flat_map(|state| state.volumes.iter()).partition::<Vec<_>, _>(is_declared);
        let lost = declared.iter().filter_map(|volume| Some((volume.owner(), volume.lost(engines.get(volume.machine()?)?)?)));
        self.failures.extend(lost.map(|(owner, reason)| DeploymentError::from(RecordError::Retained(NEVec::new(reason))).at(owner)));
        let left = left.iter().filter(|volume| {
            let seen = volume.machine().and_then(|on| engines.get(on));
            placement.refused.is_empty() && (!volume.is_local() || seen.is_none_or(|seen| !seen.lacks_volume(volume.name())))
        });
        self.notes.extend(left.map(|volume| Note::UnusedVolume { name: volume.name().to_owned(), content: volume.to_string() }));
        self.review_targets(planner, &placement, state).await;
        self.read_entrances(planner, (&placement, state), &hosts, reached).await;
        self.read_names(planner, &placement, state).await;
        (!planner.is_whole()).then(|| self.narrow(|subject| resources::includes_subject(&placement.selection, true, (named, &placement.routes), subject)));
        Some(placement)
    }

    async fn read_entrances(
        &mut self,
        Planner { operator, named, bound, .. }: &Planner<'_>,
        (placement, state): (&Placement, Option<&Snapshot>),
        hosts: &BTreeMap<ComputeTarget, Host<Address>>,
        reached: &BTreeMap<Name, Reached>,
    ) {
        let returnable = self.returnable(operator, state).await;
        let routes = placement.routes.as_slice();
        let files = CertificateFiles::new(&operator.project, issuances(named, routes), state);
        let ip = |address: Address| self.assets.iter().find(|(held, _)| *held == address)?.1.as_ref()?.observed.ip();
        let has_private = routes.iter().any(|routed| routed.route.visibility == Visibility::Private);
        let is_joining =
            |entrance: &Id<{ Kind::Machine }>| has_private && hosts.get(&entrance.clone().into()).is_some_and(|host| host.interfaces.iter().any(|interface| interface.attachment.address.is_none()));
        let joining = placement.entrances.iter().filter(|entrance| is_joining(entrance)).collect::<BTreeSet<_>>();
        let (entered, unread): (Vec<_>, Vec<_>) = placement.entrances.iter().filter(|_| !routes.is_empty()).partition_map(|entrance| {
            let seen = self.machines.get(entrance.name()).zip(reached.get(entrance.name())).and_then(|(machine, reached)| {
                let reserved = reserved(named, entrance).map(ip).collect();
                let declared = named.machines.iter().find(|declared| declared.id == *entrance)?;
                let public = Reported { facts: Some(machine.host.as_ref()?), server: machine.server.as_ref() }.public(declared).unwrap_or_default();
                Some((Exposure::new((named, routes), hosts.get(&entrance.clone().into())?, entrance, public, reserved)?, &reached.engine))
            });
            seen.map_or_else(|| Either::Right(Note::UnreadEntrance { entrance: entrance.into() }), |(exposure, engine)| Either::Left((entrance, exposure, engine)))
        });
        let planned = each(&entered, *bound, async |(entrance, exposure, engine)| {
            let Some(Engine { docker, observed, .. }) = engine else { return None };
            let policy = launching(observed, BTreeSet::new());
            let planning = async {
                let settings = Settings::new(named, routes, exposure.clone(), &operator.accounts)?;
                Gateway::new(docker, &operator.project, entrance).planned((observed, &policy), &settings, &files, *bound).await
            };
            let planned = planning.await.map(|planned| match planned.state {
                ObservedState::Current => {
                    let is_joining = joining.contains(entrance);
                    let recorded = state.map(|state| [("withdrawal", returnable.contains(*entrance)), ("routes", !state.lacking(entrance).is_empty())]);
                    let due = recorded.into_iter().flatten().chain([("addresses", is_joining)]).filter(|(_, is_due)| *is_due).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>();
                    let effects = if is_joining { Some((Interruption::Service, DataEffect::Retained)) } else { planned.effects };
                    ResourceObservation { state: due.into(), effects, ..planned }
                }
                ObservedState::Absent | ObservedState::Differs(_) | ObservedState::Unread(_) => planned,
            });
            Some((Address::from(*entrance).child(Segment::Ingress), planned))
        });
        for (proxy, planned) in planned.await.into_iter().flatten() {
            let planned = self.settle(proxy.clone(), planned);
            self.observations.extend(planned.map(|planned| (proxy, planned)));
        }
        let exposed = entered.iter().map(|(_, exposure, _)| exposure).collect::<Exposure>();
        let has_gateway = named.ingress.as_ref().is_some_and(|ingress| ingress.gateways().next().is_some());
        let settled = routes.iter().filter(|routed| match routed.route.visibility {
            Visibility::Private => joining.is_empty(),
            Visibility::Public => !has_gateway,
        });
        self.failures.extend(exposed.refusals(settled).filter(|_| unread.is_empty()).map(|(subject, error)| error.at(subject)));
        let unresolved = private_only(routes).filter(|routed| !routed.is_published() && !exposed.private.is_empty()).map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
        self.notes.extend(unresolved.into_iter().map(|hostname| Note::UnmanagedName { hostname: hostname.clone(), addresses: exposed.private.clone() }));
        self.notes.extend(unread);
        self.exposures = entered.into_iter().map(|(entrance, exposure, _)| (entrance.clone(), exposure)).collect();
    }

    async fn returnable(&mut self, operator: &Operator<'_>, state: Option<&Snapshot>) -> BTreeSet<Id<{ Kind::Machine }>> {
        let returnable = OptionFuture::from(state.map(|state| returnable(operator, state))).await.transpose();
        returnable.map_or_else(
            |error| {
                self.failures.push(error);
                BTreeSet::new()
            },
            Option::unwrap_or_default,
        )
    }

    async fn read_names(&mut self, planner: &Planner<'_>, placement: &Placement, state: Option<&Snapshot>) {
        let (Some(state), Planner { operator, named, bound, review, .. }) = (state, planner) else { return };
        let is_included = |routed: &&Addressed| planner.is_whole() || routed.route.target.declared().is_some_and(|target| planner.includes(placement, &claimed(target)));
        let published = Addressed::published(&placement.routes);
        let announced = placement.routes.iter().filter(|routed| published.get(&routed.hostname) == Some(&routed.route.visibility));
        let announced = announced.filter(is_included).map(|routed| (&routed.hostname, Some(routed)));
        let hosts = state.names().filter(|_| planner.is_whole()).map(|(host, _)| (host, None)).chain(announced).collect::<BTreeMap<_, _>>();
        let returnable = self.returnable(operator, Some(state)).await;
        let leading = placement.entrances.iter().filter(|machine| state.entrance(machine).is_none_or(|entrance| entrance.withdrawal.is_none() || returnable.contains(*machine)));
        let exposure = leading.map(|machine| self.exposures.get(machine)).collect::<Option<Vec<_>>>().map(|exposures| exposures.into_iter().collect::<Exposure>());
        let destinations = Destinations { exposure, tunnels: &self.tunnels };
        let observed = Box::pin(dns::observe((*named, &operator.accounts, state), hosts, &destinations, review.reports_drift(), *bound)).await;
        for (address, observed) in observed {
            let observed = self.settle(address.clone(), observed);
            self.observations.extend(observed.map(|observed| (address, observed)));
        }
    }

    fn charged(&self) -> (Vec<Quota>, Vec<Note>) {
        let machines = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate));
        let machines = machines.filter_map(|(name, machine)| Some((Address::from(Segment::Machine(name.clone())), machine.observed.as_ref()?)));
        let machines = machines.map(|(address, offering)| (address, offering.quotas.as_slice(), offering.reservations.as_slice()));
        let orders = machines.chain(self.quotas.iter().map(|(address, quotas)| (address.clone(), quotas.as_slice(), <&[_]>::default()))).collect_vec();
        let unlisted = orders.iter().filter(|(_, quotas, _)| quotas.is_empty()).map(|(order, ..)| Note::UnlistedQuota { order: order.clone() });
        let unlisted = unlisted.collect_vec();
        let (quotas, varying): (Vec<_>, Vec<_>) = charges(orders)
            .into_iter()
            .map(|Charge { scope, name, remaining, is_steady, required, slots }| {
                let varying = (!is_steady).then(|| Note::VaryingQuota { scope: scope.to_string(), name: name.to_owned(), remaining });
                let reservations = slots.into_iter().map(|Slots { orders, available, units }| Reservation { orders, available, units }).collect();
                (Quota { scope: scope.to_string(), name: name.to_owned(), remaining, orders: required, reservations }, varying)
            })
            .unzip();
        (quotas, varying.into_iter().flatten().chain(unlisted).collect())
    }
}

fn departing_storage(planner: &Planner<'_>, state: &Snapshot, placement: &Placement) -> Vec<DeploymentError> {
    let included = |owner: &Address| planner.is_whole() || owner.ancestors().any(|part| placement.selection.role(&part) == Some(Role::Included));
    let is_moving = |disk: &&Disk| Place::of(Asset::Disk(disk), state.into()).left().is_some();
    let moving = planner.named.disks.iter().filter(is_moving).map(|disk| Address::from(&disk.id)).collect::<BTreeSet<_>>();
    state
        .volumes
        .iter()
        .filter_map(|volume| {
            let disk = Address::from(volume.disk()?);
            let departure = moving.get(&disk)?.child(Segment::Attachment).child(Segment::Release);
            let owner = volume.owner();
            let is_kept = |address: &Address| state.protection(address).is_some() || !included(address);
            let mounted = state.records.iter().filter(|(address, _)| is_kept(address)).find(|(_, record)| record.live().any(|request| request.dependencies.contains(&owner)));
            let remaining = mounted.map(|(address, _)| address).or_else(|| (!included(&owner) && placement.dependencies.declares(&owner)).then_some(&owner))?;
            let reason = format!("{remaining} holds {owner} on {disk}. Include the workload in this apply before moving the disk");
            Some(DeploymentError::reported(FailureClass::Refused, reason).at(departure))
        })
        .collect()
}

fn unrouted_buckets(placement: &Placement) -> impl Iterator<Item = Note> {
    let stored = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (on, &instance.shares)));
    let public = stored.flat_map(|(on, shares)| {
        shares
            .iter()
            .filter(|share| placement.selection.role(&share.owner) == Some(Role::Included) && !share.is_read() && matches!(share.kind, ShareKind::Bucket(BucketPolicy { public: true, .. })))
            .map(move |share| (on, share))
    });
    public.map(|(on, share)| Note::UnroutedBucket { bucket: share.owner.clone(), machine: on.into() })
}

fn demand(Allocation { workload, copies, compute, .. }: &Allocation<'_>) -> Demand {
    let (kind, copies) = (workload.kind(), *copies as u128);
    let counted = |is_counted: bool| u128::from(is_counted) * copies;
    let Compute { cpus, memory, gpus, .. } = *compute;
    Demand {
        replicas: counted(kind == Kind::Process),
        containers: counted(kind == Kind::Container),
        services: counted(kind == Kind::Instance),
        daemons: counted(kind == Kind::Daemon),
        cpus: cpus.map_or(Decimal::ZERO, |count| Decimal::from(u128::from(count.thousandths().get()) * copies) / Decimal::ONE_THOUSAND),
        memory_bytes: memory.map_or(0, |Size(bytes)| u128::from(bytes.get()) * copies),
        gpus: gpus.map_or(0, |count| u128::from(count.get()) * copies),
        unspecified_cpu: counted(kind != Kind::Volume && cpus.is_none()),
        unspecified_memory: counted(kind != Kind::Volume && memory.is_none()),
    }
}
