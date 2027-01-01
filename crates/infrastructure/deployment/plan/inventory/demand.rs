use core::mem::discriminant;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use ipnet::{IpNet, Ipv4Net};
use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use oci_spec::image::Arch;
use tokio::time::Instant;
use zirbana::errors::grouped;
use zirbana::filesystem::Source;
use zirbana::machine::assets::{Asset, Disk};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{machine::Reach, names::Name};
use zirbana_accounts::Location;
use zirbana_compute::offers::{self, Storage};
use zirbana_costs::quotas::QuotaDemand;
use zirbana_docker::projects;
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{self, Compute, Evidence, Limits, Server, Workload};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::{Allocation, Schedule, SearchLimits};
use zirbana_placement::{MachineConflict, PlacementConflict, PlanError};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_reachability::networks::{Attachment, Host, Interface, Network, Topology};
use zirbana_rollouts::autoscaling::Desired;

use super::losses::{shared_archives, shared_losses};
use super::{Demand, Finding, Findings, Inventory, Machine, unread};
use crate::changes::observation::ResourceObservation;
use crate::containers::volumes::{permissions, transfer, versions};
use crate::errors::refused;
use crate::filesystems::hosted;
use crate::host::{Run, each};
use crate::machines::hosts::{Engine, Facts, Provision};
use crate::machines::servers::failure_domain;
use crate::machines::storage::attachments::Place;
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::private_routes::private_only;
use crate::notes::Note;
use crate::operator::Operator;
use crate::plan::Draft;
use crate::services::members;
use crate::state::availability::{Availability, Target};
use crate::state::volumes::{VolumeEntry, VolumeKey};
use crate::state::work::databases::Share;
use crate::state::work::lifecycle::ChangeKind;
use crate::state::work::routes::Exposure;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::Process;
use crate::state::{Snapshot, claimed};
use crate::{DeploymentError, FailureClass};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EVIDENCE]

impl Operator<'_> {
    pub(crate) fn observed<'seen>(&self, state: Option<&Snapshot>, host: impl Fn(&Name) -> Option<(&'seen Facts, Option<&'seen projects::Observation>)>) -> (Evidence, BTreeMap<Name, String>) {
        let hosts = self.environment.machines.iter().filter_map(|declared| Some((&declared.id, host(declared.id.name())?))).collect_vec();
        let booted = grouped::<_, _, BTreeSet<_>>(hosts.iter().filter_map(|&(machine, (host, _))| Some((host.machine.boot_id.0.as_ref().ok()?, [machine.name()]))));
        let shared = booted.into_values().filter(|names| names.len() > 1).flat_map(|names| {
            let reasons = names.iter().map(|&name| (name.clone(), format!("its host is also declared as {}", names.iter().filter(|other| **other != name).format(", "))));
            reasons.collect_vec()
        });
        let shared = shared.collect::<BTreeMap<_, _>>();
        let machines = hosts.iter().map(|&(machine, (host, _))| {
            let limits = host.limits();
            (machine.clone(), Limits { availability: if shared.contains_key(machine.name()) { inventory::Availability::Unreachable } else { limits.availability }, ..limits })
        });

        let copies = hosts.iter().flat_map(|&(machine, (host, refreshed))| {
            host.workloads(refreshed).map(move |(owner, compute)| {
                let workload = match (state, owner.root()) {
                    (Some(state), Segment::Instance(name)) => state.services.address(name),
                    _ => owner,
                };
                (workload, Workload::copy(machine.clone(), compute))
            })
        });
        let servers = state.into_iter().flat_map(|state| state.services.instances.iter().map(move |held| (state, held))).map(|(state, (name, instance))| {
            let installation = instance.cluster.as_ref().map(|cluster| cluster.installation.clone());
            let server = instance.ownership.as_deref().map(|owned| Server { category: owned.category, engine: owned.engine, installation });
            (instance.address(name), Workload { server, stored: members::stored(self.environment, state, name), .. })
        });
        let volumes = state.into_iter().flat_map(|state| state.volumes.iter());
        let volumes = volumes.filter_map(|volume| Some((volume.id()?.into(), Workload { stored: [Id::from(volume.local_machine()?.clone())].into(), .. })));
        (Evidence { machines: machines.collect(), ..copies.chain(servers).chain(volumes).collect() }, shared)
    }

    pub(crate) fn evidence(&self, inventory: &Inventory, state: &Snapshot) -> Evidence {
        let (observed, _) = self.observed(Some(state), |machine| Some((inventory.host(machine)?, None)));
        let machines = self.environment.machines.iter().map(|declared| {
            let limits = observed.machines.get(&declared.id);
            let availability = limits.map_or(inventory::Availability::Ordered, |_| inventory::Availability::Active);
            (declared.id.clone(), Limits { availability, failure_domain: state.failure_domain(declared), ..limits.cloned().unwrap_or_default() })
        });
        let (machines, hosts) = (machines.collect(), self.located_hosts(inventory, Some(state)));
        let mut evidence = recorded(state, [], |_| true).refreshed(Evidence { machines, hosts, ..observed }, |_| false);
        for (process, replicas) in &state.replicas {
            let running = replicas.present().map(|member| (member.on.clone(), member.copies.count())).collect::<Assignment>();
            let known = evidence.workloads.entry(process.clone()).or_default();
            (known.running, known.assigned) = (Some(running).filter(|on| !on.0.is_empty()), Some(Assignment(replicas.places.clone())));
        }
        let shares = state.services.instances.values().flat_map(|instance| &instance.copies);
        evidence.extend(shares.map(|(database, &copies)| (database.clone(), Workload { connections: Some(copies), .. })));
        evidence
    }

    fn located_hosts(&self, inventory: &Inventory, state: Option<&Snapshot>) -> Vec<Host<Address>> {
        let (environment, hosts) = (self.environment, self.reported_hosts(inventory.into(), state));
        let supplied = environment.shared_filesystems.iter().filter_map(|filesystem| {
            let scope = filesystem.source.provider_scope()?;
            Some((Address::from(&filesystem.id), hosted::networks(filesystem, environment, state), discriminant(&scope.account)))
        });
        let supplied = supplied.collect_vec();
        let interface = |network: Network, range: IpNet| Interface::new(network, Attachment { range, address: None });
        let undeclared = |filesystem: &Address, machine: &Address| interface(Network { name: machine.to_string(), declared_by: filesystem.to_string(), .. }, Ipv4Net::default().into());
        let located = environment.machines.iter().filter_map(|machine| Some((Address::from(&machine.id), discriminant(&machine.capacity.provider_scope()?.account)))).collect::<BTreeMap<_, _>>();
        let joined = hosts.hosts().flat_map(|host| &host.interfaces).map(|interface| &interface.network).filter(|network| !network.is_encrypted());
        let joined = joined.map(|network| (network.name.as_str(), network)).collect::<BTreeMap<_, _>>();
        let filesystems = supplied.iter().map(|(address, networks, supplier)| {
            let interfaces = match networks {
                Some(networks) => {
                    let subnets = networks.iter().flat_map(|network| network.subnets.iter().map(move |subnet| (network.id.name().as_ref(), subnet.cidr)));
                    subnets.filter_map(|(network, range)| Some(interface((*joined.get(network)?).clone(), range))).collect()
                }
                None => located.iter().filter(|(_, provider)| *provider == supplier).map(|(machine, _)| undeclared(address, machine)).collect(),
            };
            Host { id: address.clone(), interfaces, .. }
        });
        let machines = hosts.hosts().map(|host| {
            let near = supplied.iter().filter(|(_, networks, supplier)| networks.is_none() && located.get(&host.id) == Some(supplier));
            let near = near.map(|(filesystem, ..)| undeclared(filesystem, &host.id));
            Host { interfaces: host.interfaces.iter().cloned().chain(near).collect(), ..host.clone() }
        });
        machines.chain(filesystems).collect()
    }

    pub(crate) fn moving_evidence(&self, inventory: &Inventory, state: &Snapshot, moving: &BTreeMap<ProcessReference, Desired>) -> Evidence {
        let machines = self.environment.machines.iter().map(|declared| {
            let target = state.target(declared);
            let machine = inventory.machines.get(declared.id.name()).filter(|machine| !target.is_given_back() && (machine.host.is_some() || machine.offer.machine().is_some()));
            let seen = machine.map(|machine| machine.limits(declared, false));
            let limits = if target.takes_work_again() { seen.unwrap_or_default() } else { target.limits(seen) };
            (declared.id.clone(), Limits { failure_domain: limits.failure_domain.or_else(|| state.failure_domain(declared)), ..limits })
        });
        let mut evidence = Evidence { machines: machines.collect(), quotas: inventory.charged().0, ..self.evidence(inventory, state) };
        for (process, desired) in moving {
            let known = evidence.workloads.entry(process.into()).or_default();
            (known.desired, known.assigned) = (Some(desired.copies), None);
        }
        evidence
    }

    pub(crate) async fn place(&self, intent: &Intent, chosen: Option<NEBTreeSet<Address>>, current: Evidence) -> Result<Placement, DeploymentError> {
        let machines = current.machines.into_iter().map(|(machine, Limits { availability, failure_domain, .. })| {
            let uncounted = Limits { availability, cpus: Some(u32::MAX), memory_bytes: Some(u64::MAX), gpus: Some(u32::MAX), disk_bytes: Some(u64::MAX), failure_domain, ..Limits::default() };
            (machine, uncounted)
        });
        let workloads = current.workloads.into_iter().map(|(workload, known)| (workload, Workload { connections: None, ..known }));
        self.run.solve(intent.schedule(&self.view, chosen, Evidence { machines: machines.collect(), workloads: workloads.collect(), ..current })).await
    }
}

impl Run {
    pub(crate) async fn solve(&self, schedule: Schedule) -> Result<Placement, DeploymentError> {
        let limits = SearchLimits { time: self.deadline().map(|end| end.saturating_duration_since(Instant::now()) / 2), .. };
        let solved = tokio::task::spawn_blocking(move || schedule.solve(limits)).await;
        Ok(solved.map_err(std::io::Error::from)??)
    }
}

impl Machine {
    pub(crate) fn architectures(&self) -> &[Arch] {
        let host = self.host.as_ref().map(|host| core::slice::from_ref(&host.machine.platform.architecture));
        let server = self.server.as_ref().map(|server| server.observed.hardware.architectures.as_slice());
        let offer = self.offer.machine().map(|offer| offer.hardware.architectures.as_slice());
        [host, server, offer].into_iter().flatten().find(|known| !known.is_empty()).unwrap_or_default()
    }

    pub(crate) fn runs(&self, supported: &[Arch]) -> bool {
        let known = self.architectures();
        known.is_empty() || known.iter().any(|architecture| supported.contains(architecture))
    }

    pub(crate) fn starts(&self) -> bool { self.host.is_none() && self.provision.is_some_and(Provision::is_reconnecting) }

    fn limits(&self, declared: &zirbana::machine::Machine, is_whole: bool) -> Limits {
        let (offer, server) = (self.offer.machine(), self.server.as_ref());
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
        let sold = offer.and_then(|offer| offer.locations.iter().filter(|place| place.availability == offers::Availability::Offered).exactly_one().ok()).map(|place| &place.location);
        let running = server.map(|server| &server.location).filter(|location| **location != Location::default());
        let cost = offer.and_then(|offer| offer.estimate.cost().ok());
        Limits { failure_domain: failure_domain(declared, running.or(sold)), cost, ..capacity }
    }

    fn availability(&self, declared: &zirbana::machine::Machine) -> inventory::Availability {
        let offer = self.offer.machine();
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
}

impl Target<'_> {
    fn limits(&self, seen: Option<Limits>) -> Limits {
        let availability = match (&self.availability, seen.as_ref().map_or_default(|seen| seen.availability)) {
            (Availability::Off { .. } | Availability::Lost { .. }, _) => inventory::Availability::Lost,
            (Availability::Absent, _) if seen.is_none() => inventory::Availability::Absent,
            (Availability::Cordoned { cause: ChangeKind::Retirement, .. }, seen) => seen.min(inventory::Availability::Retiring),
            (Availability::Cordoned { .. } | Availability::Returning { .. }, seen) => seen.min(inventory::Availability::Cordoned),
            (Availability::Absent | Availability::Ordered { .. } | Availability::Active, seen) => seen,
        };
        Limits { availability, ..seen.unwrap_or_default() }
    }
}

fn recorded<'run>(state: &Snapshot, serving: impl IntoIterator<Item = &'run ProcessReference>, stands: impl Fn(&ComputeTarget) -> bool) -> Evidence {
    let serving = serving.into_iter().filter_map(|process| {
        let address = Address::from(process);
        let on = state.work_of::<Process>(&address)?.run.on.clone();
        (!on.0.is_empty()).then_some((address, Workload { running: Some(on), .. }))
    });
    let claimed = state.volumes.iter().filter_map(|volume| {
        let (cluster, _) = volume.claim()?;
        Some((volume.owner(), Workload { running: Some(Assignment::from_iter([(cluster.clone(), 1)])), .. }))
    });
    let others = state.records.iter().filter(|(address, _)| address.kind() != Kind::Process).map(|(address, record)| {
        let kind = StepKind::of(address);
        let is_placed = matches!(kind, Some(StepKind::Container(_) | StepKind::Daemon(_) | StepKind::ServerRuntime(_) | StepKind::Volume(_)));
        let running = record.current.as_ref().map(|request| request.work.machines().filter(|_| is_placed).map(|on| (on.clone(), 1)).collect());
        let messages = record.live().filter_map(|request| Some(request.work_of::<Share>()?.kind.messages().map(|binding| binding.native_name.clone()).collect::<BTreeSet<_>>()));
        let workload = if let Some(StepKind::ServerRuntime(name)) = kind { StepKind::Server(name).into() } else { address.clone() };
        (workload, Workload { running, messages: messages.reduce(|one, other| &one | &other), .. })
    });
    others.chain(claimed).chain(serving).map(|(workload, known)| (workload, known.standing(&stands))).collect()
}

// --- [ASSIGNMENT]

impl Draft<'_> {
    pub(crate) async fn assign(&self) -> (Result<Placement, DeploymentError>, Findings) {
        let state = self.known();
        let (observed, shared) = self.observed(state, |machine| Some((self.inventory.host(machine)?, None)));
        let serving = self.intent.processes.iter().filter(|run| !run.trigger.is_task()).map(|run| &run.process);
        let repaired = state.filter(|_| self.review.is_repair());
        let released = repaired.map_or_default(|state| recorded(state, self.intent.processes.iter().map(|run| &run.process), |_| true).workloads);
        let released = released.into_iter().filter_map(|(workload, known)| Some((workload, known.running.filter(|on| on.copies() > 0)?)));
        let waiting = repaired.into_iter().flat_map(|state| state.waiting.values()).filter(|release| self.resumes(release)).flat_map(|release| &release.placed);
        let waiting = waiting.filter(|(_, on)| !on.is_empty()).map(|(process, on)| (process.clone(), Assignment(on.clone())));
        let reviewed = self.review.saved().into_iter().flat_map(|saved| &saved.placed);
        let reviewed = reviewed.map(|(workload, on)| (workload.clone(), on.iter().map(|(machine, &copies)| (machine.clone(), copies)).collect()));
        let assigned = released.chain(waiting).chain(reviewed).map(|(workload, on)| (workload, Workload { assigned: Some(on), .. }));
        let desired = state.into_iter().flat_map(|state| &state.replicas).map(|(process, replicas)| (process.clone(), Workload { desired: Some(replicas.desired.copies), .. }));

        let images = self.images().filter_map(|(user, image)| Some((user, self.inventory.platforms.get(&image.whole())?))).collect_vec();
        let machines = self.environment.machines.iter().filter_map(|declared| {
            let machine = self.inventory.machines.get(declared.id.name())?;
            let incompatible = images.iter().filter(|(_, supported)| !machine.runs(supported)).map(|(user, _)| user.clone()).collect();
            let is_reviewed = self.review.machine().is_some_and(|cut| *cut.machine == declared.id);
            let limits = machine.limits(declared, self.is_whole());
            let limits = match state.map(|state| state.target(declared)) {
                Some(target) if !(is_reviewed && target.takes_work_again()) => target.limits(Some(limits)),
                Some(_) | None => limits,
            };
            let availability = match limits.availability {
                _ if shared.contains_key(declared.id.name()) => inventory::Availability::Unreachable,
                inventory::Availability::Unordered | inventory::Availability::Ordered if is_reviewed => inventory::Availability::Active,
                availability => availability,
            };
            Some((declared.id.clone(), Limits { availability, incompatible, ..limits }))
        });
        let (quotas, notes) = self.inventory.charged();
        let hosts = self.located_hosts(&self.inventory, state);
        let is_there = |on: &ComputeTarget| on.try_as_machine_ref().and_then(|on| self.inventory.machines.get(on.name())).is_none_or(|machine| machine.provision != Some(Provision::Allocate));
        let recorded = state.map_or_default(|state| recorded(state, serving, is_there));
        let later = Evidence { machines: machines.collect(), hosts, quotas, ..observed };
        let mut evidence = recorded.refreshed(later, |machine| self.inventory.host(machine.name()).is_some_and(|host| host.engine().is_some()));
        let returning = self.review.machine().zip(state).into_iter().flat_map(|(cut, state)| {
            let on = ComputeTarget::from(cut.machine.clone());
            state.replicas.iter().filter_map(move |(process, replicas)| Some((process.clone(), on.clone(), *replicas.places.get(&on)?)))
        });
        evidence.extend(assigned.chain(desired));
        for (process, on, copies) in returning {
            evidence.workloads.entry(process).or_default().running.get_or_insert_default().0.insert(on, copies);
        }
        let mut findings = shared.into_iter().map(|(name, reason)| unread(Segment::Machine(name), reason)).collect::<Findings>();
        findings.extend(notes);

        let solved = self.run.solve(self.intent.schedule(&self.view, self.selecting(), evidence)).await;
        let is_away = |conflict: &PlacementConflict| {
            let PlacementConflict::Machine { name: machine, conflict: MachineConflict::Unsuitable { .. } } = conflict else { return false };
            let at = Address::from(StepKind::Machine(machine));
            let is_silent = || self.inventory.failures.iter().flat_map(DeploymentError::causes).any(|cause| cause.class().is_transient() && cause.part().as_ref() == Some(&at));
            state.is_some_and(|state| state.target(machine).is_down()) || is_silent()
        };
        let solved = solved.map_err(|error| match error.only() {
            Some(PlanError::Conflicts(conflicts)) if conflicts.iter().any(is_away) => DeploymentError::reported(FailureClass::Unavailable, error),
            Some(_) | None => error,
        });
        let placement = solved.map(|mut placement| {
            placement.selection = self.within(placement.selection);
            if self.review.machine().is_some() {
                placement.intent.routes.clone_from(&self.intent.routes);
            }
            placement
        });
        (placement, findings)
    }

    pub(crate) async fn review_placement(&mut self, placement: &Placement) {
        let hosts = self.reported_hosts((&self.inventory).into(), self.known());
        let mut findings = self.placement_findings(placement, &hosts).await;
        let returnable = OptionFuture::from(self.known().map(|state| self.returnable_entrances(state))).await.transpose();
        let returnable = findings.settle(&self.environment.id, returnable).flatten().unwrap_or_default();
        let (exposures, entered) = self.entrances(placement, &hosts, &returnable).await;
        findings.extend([entered]);
        if let Some(connectivity) = self.connectivity_of(placement) {
            findings.extend([self.mount_targets(&connectivity).await, self.names(&connectivity, &exposures, &returnable).await]);
        }
        let included = placement.allocations.iter().filter(|allocation| placement.selection.includes(&allocation.workload));
        let allocated = included.map(|allocation| (allocation.machine.name(), allocation)).into_group_map();
        let Self { planner, inventory, .. } = self;
        inventory.record(findings);
        inventory.exposures = exposures;
        inventory.machines.iter_mut().for_each(|(name, machine)| machine.requested = Some(demand(allocated.get(name).map_or_default(Vec::as_slice))));
        if !planner.is_whole() {
            inventory.narrow(|address| planner.reaches(placement, address));
        }
    }

    async fn placement_findings(&self, placement: &Placement, hosts: &Topology<Address>) -> Findings {
        let (environment, state, mut findings) = (self.environment, self.known(), Findings::default());
        let published = placement.routes.iter().filter(|route| route.route.target.declared().is_some_and(|target| self.includes(&placement.selection, &claimed(target))));
        findings.extend(placement.interruption.map(|_| Note::UnfinishedPlacement));
        findings.extend(placement.unmet.iter().map(|(process, unmet)| Note::UnplacedCopies {
            process: process.clone(),
            placed: unmet.placed,
            desired: unmet.desired,
            limits: unmet.limits.iter().map(ToString::to_string).collect(),
        }));
        findings.extend(placement.refused.iter().map(|(address, conflicts)| DeploymentError::from(PlanError::Conflicts(conflicts.clone())).at(address.clone())));
        findings.extend(shared_losses(environment, placement));
        findings.extend(shared_archives(environment, placement, hosts).await);
        let (members, exposed) = members::review(environment, placement, state);
        findings.extend(members);
        findings.extend(exposed);
        findings.extend(self.unclustered(placement));
        findings.extend(placement.resources.volumes.iter().filter_map(|volume| permissions(volume).err()));
        findings.extend(versions::waiting(placement, state).into_iter().map(|(volume, programs)| Note::AwaitedVersion { volume, programs }));
        findings.extend(unrouted_buckets(placement));
        let uncertified = self.uncertified_tunnels(&self.inventory.zones, published).await;
        findings.extend(uncertified.into_iter().map(|(subject, error)| error.at(subject)).chain(self.unanswered_routes(placement)));
        let Some(state) = state else { return findings };
        findings.extend(transfer::due(placement, state));
        findings.extend(state.placement_conflicts(placement));
        findings.extend(self.departing_storage(placement, state));
        findings.extend(self.replaced_sources(state));
        let placed = state.placed_replicas(placement);
        let is_declared = |volume: &VolumeEntry<'_>| match volume.key {
            VolumeKey::Image(point) => placed.contains(&point.replica),
            VolumeKey::Declared(id) => placement.resources.volumes.iter().any(|declared| declared.id == *id),
        };
        let (declared, left) = state.volumes.iter().partition::<Vec<_>, _>(is_declared);
        let lost = declared.iter().filter_map(|volume| Some((volume.owner(), volume.lost(&self.inventory.engine(volume.machine()?)?.observed)?)));
        findings.extend(lost.filter_map(|(owner, reason)| Some(DeploymentError::retained([reason]).err()?.at(owner))));
        let left = left.iter().filter(|volume| {
            let seen = volume.machine().and_then(|on| self.inventory.engine(on));
            placement.refused.is_empty() && (!volume.is_local() || seen.is_none_or(|engine| !engine.observed.lacks_volume(volume.name())))
        });
        findings.extend(left.map(|volume| Note::UnusedVolume { name: volume.name().to_owned(), content: volume.to_string() }));
        findings
    }

    fn departing_storage(&self, placement: &Placement, state: &Snapshot) -> Vec<DeploymentError> {
        let included = |owner: &Address| self.is_whole() || owner.ancestors().any(|part| placement.selection.includes(&part));
        let is_moving = |disk: &&Disk| Place::of(Asset::Disk(disk), state.into()).left().is_some();
        let moving = self.environment.disks.iter().filter(is_moving).map(|disk| Address::from(&disk.id)).collect::<BTreeSet<_>>();
        let departing = state.volumes.iter().filter_map(|volume| {
            let (disk, owner) = (moving.get(&Address::from(volume.disk()?))?, volume.owner());
            let is_kept = |address: &Address| state.protection(address).is_some() || !included(address);
            let mounted = state.live().find(|(address, request)| request.dependencies.contains(&owner) && is_kept(address));
            let remaining = mounted.map(|(address, _)| address).or_else(|| (!included(&owner) && placement.dependencies.declares(&owner)).then_some(&owner))?;
            let reason = format!("{remaining} holds {owner} on {disk}. Include the workload in this apply before moving the disk");
            Some(refused(&StepKind::AttachmentRelease(disk.root()).into(), reason))
        });
        departing.collect()
    }

    async fn entrances(&self, placement: &Placement, hosts: &Topology<Address>, returnable: &BTreeSet<Id<{ Kind::Machine }>>) -> (BTreeMap<Id<{ Kind::Machine }>, Exposure>, Findings) {
        let state = self.known();
        let files = self.certificate_files(state);
        let ip = |address: Address| self.inventory.assets.get(&address)?.as_ref()?.observed.ip();
        let has_private = self.view.routes().any(|routed| routed.route.visibility() == Visibility::Private);
        let is_joining =
            |entrance: &Id<{ Kind::Machine }>| has_private && hosts.host(&entrance.into()).is_some_and(|host| host.interfaces.iter().any(|interface| interface.attachment.address.is_none()));
        let joining = placement.entrances.iter().filter(|entrance| is_joining(entrance)).collect::<BTreeSet<_>>();
        let (entered, unread): (BTreeMap<_, _>, Vec<_>) = placement.entrances.iter().filter(|_| !placement.routes.is_empty()).partition_map(|entrance| {
            let exposure = self.inventory.host(entrance.name()).and_then(|_| self.exposure(hosts.host(&entrance.into())?, self.find(entrance)?, ip));
            exposure.map_or_else(|| Either::Right(Note::UnreadEntrance { entrance: entrance.into() }), |exposure| Either::Left((entrance.clone(), exposure)))
        });
        let planned = each(&entered, self.run.parallel, async |(entrance, exposure)| {
            let Engine { docker, observed, .. } = self.inventory.engine(entrance.name())?;
            let planning = async { self.gateway(docker, entrance, observed, exposure.clone()).await?.planned(&files).await };
            let planned = planning.await.map(|planned| match planned.state {
                ObservedState::Current => {
                    let is_joining = joining.contains(&entrance);
                    let recorded = state.map(|state| [("withdrawal", returnable.contains(entrance)), ("routes", !state.lacking(entrance).is_empty())]);
                    let due = recorded.into_iter().flatten().chain([("addresses", is_joining)]).filter(|(_, is_due)| *is_due).map(|(field, _)| field.to_owned()).collect::<BTreeSet<_>>();
                    let effects = if is_joining { Some((Interruption::Service, DataEffect::Retained)) } else { planned.effects };
                    ResourceObservation { state: due.into(), effects, ..planned }
                }
                ObservedState::Absent | ObservedState::Differs(_) | ObservedState::Unread(_) => planned,
            });
            Some((Address::from(StepKind::Proxy(entrance.name())), planned))
        });
        let mut findings = planned.await.into_iter().flatten().collect::<Findings>();
        let exposed = entered.values().collect::<Exposure>();
        let settled = placement.routes.iter().filter(|routed| joining.is_empty() || routed.route.visibility() == Visibility::Public);
        findings.extend(exposed.refusals(self.environment.ingress.as_ref(), settled).filter(|_| unread.is_empty()).map(|(subject, error)| error.at(subject)));
        let unresolved = private_only(placement.routes.iter()).filter(|routed| !routed.is_published() && !exposed.private.is_empty()).map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
        findings.extend(unresolved.into_iter().map(|hostname| Note::UnmanagedName { hostname: hostname.clone(), addresses: exposed.private.clone() }));
        findings.extend(unread);
        (entered, findings)
    }

    async fn mount_targets(&self, connectivity: &Connectivity<'_>) -> Findings {
        let plain = self.environment.shared_filesystems.iter().filter(|filesystem| matches!(filesystem.source, Source::GoogleFilestore(_) | Source::NfsExport { .. }));
        let plain = plain.map(|filesystem| (Address::from(&filesystem.id), connectivity.mounting(&filesystem.id).iter().map(Address::from).collect::<BTreeSet<_>>()));
        let plain = plain.filter(|(_, machines)| !machines.is_empty()).map(|(filesystem, machines)| Note::UnencryptedMount { filesystem, machines });
        let targets = hosted::target_orders(connectivity, &self.inventory.hosted, self.priced()).await;
        let open = targets.iter().filter_map(|target| Some(Note::OpenMountTarget { target: target.address.clone(), network: target.open_to.clone()? }));
        let mut findings = plain.chain(open).collect::<Findings>();
        findings.extend(hosted::refusals(connectivity, &self.inventory.hosted));
        let offers = targets.into_iter().filter_map(|target| Some((target.address, target.offer?)));
        let offers = offers.map(|(address, (estimate, limits))| Findings::offered(&address, Some(estimate), limits));
        let ordered = offers.collect::<Findings>();
        let orders = ordered.0.iter().filter_map(Finding::try_as_offer_ref).filter_map(|(address, offer)| Some((address.clone(), offer.quotas()?)));
        let exceeded = QuotaDemand::of(orders).into_iter().map(|demand| (demand.units(|_| true), demand)).filter(|(needed, demand)| *needed > demand.remaining);
        findings.extend(exceeded.flat_map(|(needed, QuotaDemand { scope, name, remaining, required, .. })| {
            let reason = format!("{name} ({scope}) has {remaining} left, and this plan needs {needed}");
            required.into_keys().map(move |order| refused(&order, reason.clone()))
        }));
        findings.extend([ordered]);
        findings
    }

    async fn names(&self, Connectivity { placement, state, .. }: &Connectivity<'_>, exposures: &BTreeMap<Id<{ Kind::Machine }>, Exposure>, returnable: &BTreeSet<Id<{ Kind::Machine }>>) -> Findings {
        let is_included = |routed: &&Addressed| self.is_whole() || routed.route.target.declared().is_some_and(|target| self.includes(&placement.selection, &claimed(target)));
        let announced = Addressed::published(&placement.routes).filter(is_included).map(|routed| (&routed.hostname, Some(routed)));
        let hosts = state.names().filter(|_| self.is_whole()).map(|(host, _)| (host, None)).chain(announced).collect::<BTreeMap<_, _>>();
        let leading = placement.entrances.iter().filter(|machine| state.entrance(machine).is_none_or(|entrance| entrance.withdrawal.is_none() || returnable.contains(*machine)));
        let exposure = leading.map(|machine| exposures.get(machine)).collect::<Option<Exposure>>();
        let reads = !self.review.restores();
        let mut findings = Box::pin(self.observe_names(state, hosts, exposure.as_ref(), &self.inventory.tunnels, reads)).await.into_iter().collect::<Findings>();
        findings.extend(OptionFuture::from(reads.then(|| Box::pin(self.obstacles_of_moves(state)))).await.unwrap_or_default());
        findings
    }
}

impl Inventory {
    fn charged(&self) -> (Vec<QuotaDemand<Address>>, Vec<Note>) {
        let machines = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate));
        let machines = machines.map(|(name, machine)| (Address::from(StepKind::Machine(name)), &machine.offer));
        let orders = machines.chain(self.offers.iter().map(|(address, offer)| (address.clone(), offer))).filter_map(|(address, offer)| Some((address, offer.quotas()?))).collect_vec();
        let unlisted = orders.iter().filter(|(_, quotas)| quotas.is_empty()).map(|(order, _)| Note::UnlistedQuota { order: order.clone() });
        let unlisted = unlisted.collect_vec();
        let demands = QuotaDemand::of(orders);
        let varying = demands.iter().filter(|demand| !demand.is_steady);
        let varying = varying.map(|QuotaDemand { scope, name, remaining, .. }| Note::VaryingQuota { scope: scope.clone(), name: name.clone(), remaining: *remaining });
        let notes = varying.chain(unlisted).collect();
        (demands, notes)
    }
}

fn unrouted_buckets(placement: &Placement) -> impl Iterator<Item = Note> {
    let stored = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().cartesian_product(&instance.shares));
    let public = stored.filter(|(_, share)| placement.selection.includes(&share.owner) && share.policy().is_some_and(|policy| policy.public));
    public.map(|(on, share)| Note::UnroutedBucket { bucket: share.owner.clone(), machine: on.into() })
}

fn demand(allocations: &[&Allocation]) -> Demand {
    let running = || allocations.iter().filter(|allocation| allocation.workload.kind() != Kind::Volume);
    let unlimited = |is_open: fn(&Compute) -> bool| running().filter(|allocation| is_open(&allocation.compute)).map(|allocation| allocation.copies).sum();
    let Compute { cpus, memory, gpus, .. } = Compute::total(&allocations.iter().map(|allocation| (allocation.compute, allocation.copies)));
    Demand {
        workloads: running().map(|allocation| (allocation.workload.kind(), allocation.copies)).into_grouping_map().sum().into_iter().collect(),
        cpus,
        memory,
        gpus,
        unspecified_cpu: unlimited(|compute| compute.cpus.is_none()),
        unspecified_memory: unlimited(|compute| compute.memory.is_none()),
    }
}
