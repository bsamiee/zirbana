use std::collections::{BTreeMap, BTreeSet};

use futures::future::OptionFuture;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use tokio::time::Instant;
use zirbana::errors::grouped;
use zirbana::machine::assets::{Asset, Disk};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana::{machine::Reach, names::Name, quantities::Size};
use zirbana_accounts::Location;
use zirbana_compute::offers::{self, Storage};
use zirbana_compute::quotas::{QuotaDemand, Slots, demands};
use zirbana_docker::{Project, projects};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::inventory::{self, Compute, Evidence, Limits, Quota, Reservation};
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::{Allocation, Schedule, SearchLimits};
use zirbana_placement::selection::Change;
use zirbana_placement::services::{BucketPolicy, Hosting, ShareKind};
use zirbana_placement::{PlacementConflict, PlanError};
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_provisioning::record::Request;
use zirbana_rollouts::autoscaling::Desired;

use super::{Demand, Findings, Inventory, Machine, Unresolved, unread};
use crate::application::container::launching;
use crate::changes::observation::ResourceObservation;
use crate::containers::volumes::{self, transfer, versions};
use crate::errors::refused;
use crate::host::{Run, each};
use crate::machines::failure_domains::{failure_domain, shared_archives, shared_losses};
use crate::machines::hosts::{Engine, Facts, Provision};
use crate::machines::storage::{attachments::Place, reserved};
use crate::network::connectivity::Connectivity;
use crate::network::connectivity::hosts::Reported;
use crate::network::connectivity::private_routes::private_only;
use crate::network::ingress::Gateway;
use crate::operator::Operator;
use crate::plan::Draft;
use crate::plan::notes::Note;
use crate::services::members;
use crate::state::availability::{Availability, Cause};
use crate::state::volumes::VolumeEntry;
use crate::state::work::Infrastructure;
use crate::state::work::databases::Share;
use crate::state::work::routes::Exposure;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::Process;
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
    let instances = state.into_iter().flat_map(|state| &state.services.instances).filter_map(|(name, instance)| Some((name, instance, instance.ownership.as_deref()?)));
    let units = hosts.iter().flat_map(|&(machine, host, refreshed)| {
        host.workloads(project, refreshed).map(move |(owner, compute)| {
            let address = match (state, owner.root()) {
                (Some(state), Segment::Instance(name)) => state.services.address(name),
                _ => owner,
            };
            ((address, machine), (1, compute))
        })
    });
    let samples = units.into_grouping_map().reduce(|(count, most), _, (copies, next)| (count + copies, most.reserve(next)));
    let running = grouped(samples.iter().filter_map(|((owner, name), &(copies, _))| Some((owner.clone(), [(Id::<{ Kind::Machine }>::try_from((*name).clone()).ok()?, copies)]))));
    let compute = grouped(samples.into_iter().map(|((owner, name), (_, limits))| (owner, [(name.clone(), limits)])));
    let servers = instances.map(|(name, instance, owned)| (instance.address(name), (owned.category, (&owned.engine).into())));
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
        let on = state.work_of::<Process>(&address)?.run.on.clone();
        Some((address, on))
    });
    let claimed = state.volumes.named.iter().filter_map(|(id, volume)| {
        let (cluster, _) = volume.claim()?;
        Some((Address::from(id), Assignment::from_iter([(cluster.clone(), 1)])))
    });
    let others = state.records.iter().filter(|(address, _)| address.kind() != Kind::Process).filter_map(|(address, record)| Some((address, &record.current.as_ref()?.work)));
    let (placed, present): (Vec<_>, _) = others.partition_map(|(address, work)| {
        let (kind, on) = (StepKind::of(address), work.machines().map(|on| (on.clone(), 1)));
        let workload = if let Some(StepKind::ServerRuntime(name)) = kind { StepKind::Server(name).into() } else { address.clone() };
        let on = on.filter(|_| matches!(kind, Some(StepKind::Container(_) | StepKind::Daemon(_) | StepKind::ServerRuntime(_) | StepKind::Volume(_)))).collect::<Assignment>();
        if on.copies() == 0 { Either::Right(workload) } else { Either::Left((workload, on)) }
    });
    Evidence {
        running: placed.into_iter().chain(claimed).chain(serving).collect(),
        present,
        messages: grouped(state.records.iter().flat_map(|(address, record)| record.live().filter_map(messages).map(|messages| (address.clone(), messages)))),
        installed: state.services.instances.iter().filter_map(|(name, instance)| Some((name.0.clone(), instance.cluster()?.installation.clone()))).collect(),
        ..Evidence::default()
    }
}

fn messages(request: &Request<Infrastructure>) -> Option<BTreeSet<String>> { Some(request.work_of::<Share>()?.kind.messages().map(|binding| binding.native_name.clone()).collect()) }

impl Operator<'_> {
    pub(crate) fn evidence(&self, inventory: &Inventory, state: &Snapshot) -> Evidence {
        let hosts = inventory.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?, None)));
        let ((observed, _), recorded) = (evidence(&self.project, hosts, Some(state)), recorded(state, []));
        let machines = self.environment.machines.iter().map(|declared| {
            let limits = observed.machines.get(declared.id.name());
            let availability = limits.map_or(inventory::Availability::Ordered, |_| inventory::Availability::Active);
            (declared.id.name().clone(), Limits { availability, failure_domain: state.failure_domain(declared), ..limits.cloned().unwrap_or_default() })
        });
        let copies = state.replicas.iter().map(|(process, replicas)| (process.clone(), replicas.present().map(|member| (member.on.clone(), member.copies.count())).collect()));
        let seen = observed.running.into_iter().map(|(workload, on)| (recorded.running.get(&workload).cloned().unwrap_or_default(), workload, on));
        let seen = seen.map(|(recorded, workload, on)| (workload, on.or(recorded))).collect_vec();
        let beside = recorded.running.into_iter().chain(seen).filter(|(workload, _)| !state.replicas.contains_key(workload));
        Evidence {
            machines: machines.collect(),
            hosts: self.with_filesystems(&self.reported_hosts(inventory.into(), Some(state)), Some(state)),
            running: beside.chain(copies).collect(),
            compute: observed.compute,
            assigned: state.replicas.iter().map(|(process, replicas)| (process.clone(), Assignment(replicas.places.clone()))).collect(),
            retained: members::retained(self.environment, state, observed.retained),
            servers: observed.servers,
            connections: state.services.instances.values().flat_map(|instance| instance.copies.clone()).collect(),
            ..recorded
        }
    }

    pub(crate) fn moving_evidence(&self, inventory: &Inventory, state: &Snapshot, moving: &BTreeMap<ProcessReference, Desired>, current: Evidence) -> Evidence {
        let machines = self.environment.machines.iter().map(|declared| {
            let name = declared.id.name();
            let seen = current.machines.get(name).filter(|limits| limits.availability == inventory::Availability::Active).cloned();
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
        let assigned = current.assigned.into_iter().filter(|(process, _)| !desired.contains_key(process)).collect();
        Evidence { machines: machines.collect(), desired, assigned, quotas: inventory.charged().0, ..current }
    }

    pub(crate) async fn place(&self, intent: &Intent, change: Change, current: Evidence) -> Result<Placement, DeploymentError> {
        let machines = current.machines.into_iter().map(|(name, Limits { availability, failure_domain, .. })| {
            let uncounted = Limits { availability, cpus: Some(u32::MAX), memory_bytes: Some(u64::MAX), gpus: Some(u32::MAX), disk_bytes: Some(u64::MAX), failure_domain, ..Limits::default() };
            (name, uncounted)
        });
        self.run.solve(intent.schedule(self.environment, change, Evidence { machines: machines.collect(), connections: BTreeMap::new(), ..current })).await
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
        let sold = offer.and_then(|offer| offer.locations.iter().filter(|place| place.availability == offers::Availability::Offered).exactly_one().ok()).map(|place| &place.location);
        let running = server.map(|server| &server.location).filter(|location| **location != Location::default());
        let cost = self.observed.as_ref().and_then(|offering| offering.rate().ok());
        Limits { failure_domain: failure_domain(declared, running.or(sold)), cost, ..capacity }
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

impl Draft<'_> {
    pub(crate) async fn assign(&self) -> (Result<Placement, DeploymentError>, Findings) {
        let state = self.known();
        let hosts = self.inventory.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?, None)));
        let (observed, shared) = evidence(&self.project, hosts, state);
        let serving = self.intent.processes.iter().filter(|run| !run.trigger.is_task()).map(|run| &run.process);
        let repaired = state.filter(|_| self.review.is_repair());
        let released = repaired.map_or_default(|state| recorded(state, self.intent.processes.iter().map(|run| &run.process)).assignments());
        let waiting = repaired.into_iter().flat_map(|state| state.waiting.values()).filter(|release| self.resumes(release)).flat_map(|release| &release.placed);
        let waiting = waiting.filter(|(_, on)| !on.is_empty()).map(|(process, on)| (process.clone(), Assignment(on.clone())));
        let reviewed = self.review.saved().into_iter().flat_map(|saved| &saved.placed);
        let reviewed = reviewed.map(|(workload, on)| (workload.clone(), on.iter().map(|(machine, &copies)| (machine.clone(), copies)).collect()));
        let recorded = state.map_or_default(|state| recorded(state, serving));
        let desired = state.into_iter().flat_map(|state| &state.replicas).map(|(process, replicas)| (process.clone(), replicas.desired.copies)).collect();
        let is_unread = |on: &ComputeTarget, docker: bool| {
            let machine = on.try_as_machine_ref().and_then(|on| self.inventory.machines.get(on.name()));
            machine.is_none_or(|machine| machine.provision != Some(Provision::Allocate) && !(docker && machine.host.as_ref().is_some_and(Facts::lists_containers)))
        };
        let beside = recorded.running.into_iter().map(|(workload, on)| {
            let docker = matches!(workload.kind(), Kind::Container | Kind::Process) || observed.running.contains_key(&workload);
            let on = on.0.into_iter().filter(|(target, _)| is_unread(target, docker)).collect::<Assignment>();
            (workload, on)
        });
        let beside = beside.filter(|(_, on)| !on.0.is_empty()).collect_vec();
        let images = self.images().filter_map(|(user, image)| Some((user, self.inventory.platforms.get(&image.whole())?))).collect_vec();
        let machines = self.environment.machines.iter().filter_map(|declared| {
            let name = declared.id.name();
            let machine = self.inventory.machines.get(name)?;
            let limits = machine.limits(declared, self.is_whole());
            let incompatible = images.iter().filter(|(_, supported)| !machine.runs(supported)).map(|(user, _)| user.clone()).collect();
            let is_reviewed = self.review.machine().is_some_and(|cut| *cut.machine == declared.id);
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
        let (quotas, notes) = self.inventory.charged();
        let evidence = Evidence {
            machines: machines.collect(),
            running: beside.into_iter().fold(observed.running, |mut running, (workload, on)| {
                let seen = running.remove(&workload).unwrap_or_default();
                running.insert(workload, seen.or(on));
                running
            }),
            compute: observed.compute,
            retained: match state {
                Some(state) => members::retained(self.environment, state, observed.retained),
                None => observed.retained,
            },
            servers: observed.servers,
            hosts: self.with_filesystems(&self.reported_hosts((&self.inventory).into(), state), state),
            desired,
            quotas,
            assigned: released.into_iter().chain(waiting).chain(reviewed).collect(),
            ..recorded
        };
        let mut findings = shared.into_iter().map(|(name, reason)| unread(Segment::Machine(name), reason)).collect::<Findings>();
        findings.extend(notes);

        let mut away = members::away(self.environment, &evidence);
        let solved = self.run.solve(self.intent.schedule(self.environment, self.selecting(), evidence)).await;
        let is_away = |conflict: &PlacementConflict| {
            let PlacementConflict::Unsuitable { machine, .. } = conflict else { return false };
            let at = Address::from(StepKind::Machine(machine));
            let is_silent = || self.inventory.failures.iter().flat_map(Unresolved::of).any(|cause| cause.address() == Some(&at) && cause.class.is_transient());
            state.is_some_and(|state| state.is_down(machine)) || is_silent()
        };
        let solved = solved.map_err(|error| match error.into_source::<PlanError>() {
            Ok(PlanError::Conflicts(conflicts)) if conflicts.iter().any(is_away) => DeploymentError::foreign(FailureClass::Unavailable, PlanError::Conflicts(conflicts)),
            Ok(refused) => refused.into(),
            Err(error) => error,
        });
        let placement = solved.map(|mut placement| {
            for instance in &mut placement.intent.resources.instances {
                let staying = away.remove(&instance.address()).unwrap_or_default();
                if let Hosting::Machines { on, .. } = &mut instance.hosting {
                    on.extend(staying);
                }
            }
            placement.selection = self.within(placement.selection);
            if self.review.machine().is_some() {
                placement.intent.routes.clone_from(&self.intent.routes);
            }
            placement
        });
        (placement, findings)
    }

    // --- [REVIEW]

    pub(crate) async fn review_placement(&mut self, placement: &Placement) {
        let mut findings = self.placement_findings(placement).await;
        let returnable = OptionFuture::from(self.known().map(|state| self.returnable_entrances(state))).await.unwrap_or_else(|| Ok(BTreeSet::new()));
        let returnable = returnable.unwrap_or_else(|error| {
            findings.extend([error]);
            BTreeSet::new()
        });
        let (exposures, entered) = self.entrances(placement, &returnable).await;
        findings.extend([entered]);
        if let Some(connectivity) = self.connectivity_of(placement) {
            findings.extend([self.mount_targets(&connectivity).await, self.names(&connectivity, &exposures, &returnable).await]);
        }
        let included = placement.allocations().filter(|allocation| placement.selection.includes(allocation.workload));
        let demands = included.map(|allocation| (allocation.machine.name(), demand(&allocation))).into_grouping_map().sum();
        let Self { desired, inventory, .. } = self;
        inventory.record(findings);
        inventory.exposures = exposures;
        inventory.machines.iter_mut().for_each(|(name, machine)| machine.requested = Some(demands.get(name).copied().unwrap_or_default()));
        if !desired.is_whole() {
            inventory.narrow(|subject| desired.reaches(placement, subject));
        }
    }

    async fn placement_findings(&self, placement: &Placement) -> Findings {
        let (environment, state, mut findings) = (self.environment, self.known(), Findings::default());
        let domains = environment.machines.iter().filter_map(|declared| {
            let machine = self.inventory.machines.get(declared.id.name())?;
            Some((declared.id.name().clone(), machine.limits(declared, self.is_whole()).failure_domain?))
        });
        let domains = domains.collect::<BTreeMap<_, _>>();
        let hosts = self.reported_hosts((&self.inventory).into(), state);
        let published = placement.routes.iter().filter(|route| route.route.target.declared().is_some_and(|target| self.includes(placement, &claimed(target))));
        findings.extend(self.inventory.unsupported_ttls.iter().filter_map(|(zone, reason)| {
            environment.public_ingress(published.clone().filter(|route| route.zone.id() == zone))?;
            Some(refused(&zone.into(), reason.as_str()).at(&environment.id))
        }));
        findings.extend(placement.interruption.map(|_| Note::UnfinishedPlacement));
        findings.extend(placement.unmet.iter().map(|(process, unmet)| Note::UnplacedCopies {
            process: process.clone(),
            placed: unmet.placed,
            desired: unmet.desired,
            limits: unmet.limits.iter().map(ToString::to_string).collect(),
        }));
        findings.extend(placement.refused.iter().map(|(address, conflicts)| DeploymentError::from(PlanError::Conflicts(conflicts.clone())).at(address.clone())));
        findings.extend(shared_losses(environment, placement, &domains));
        findings.extend(shared_archives(environment, placement, &domains, &hosts).await);
        let (members, exposed) = members::review(environment, placement, state, &domains);
        findings.extend(members);
        findings.extend(exposed);
        findings.extend(self.unclustered(placement));
        findings.extend(placement.resources.volumes.iter().filter_map(volumes::unsupported));
        findings.extend(versions::waiting(placement, state).into_iter().map(|(volume, programs)| Note::AwaitedVersion { volume, programs }));
        findings.extend(unrouted_buckets(placement));
        let uncertified = self.uncertified_tunnels(&self.inventory.zones, published).await;
        let unreachable = self.unreachable_routes(placement, |machine| state.is_some_and(|state| state.is_down(machine)));
        findings.extend(unreachable.into_iter().chain(uncertified).map(|(subject, error)| error.at(subject)));
        let Some(state) = state else { return findings };
        findings.extend(transfer::due(placement, state));
        findings.extend(state.placement_conflicts(placement, &self.topology(state, None)));
        findings.extend(self.departing_storage(placement, state));
        findings.extend(self.replaced_sources(state).map(|(address, reason)| refused(&address, reason)));
        let engines = self.machines.iter().filter_map(|(name, reached)| Some((name, reached.containers()?))).collect::<BTreeMap<_, _>>();
        let placed = state.placed_replicas(placement);
        let is_declared = |volume: &VolumeEntry<'_>| match volume {
            VolumeEntry::Anonymous(point, _) => placed.contains(&point.replica),
            VolumeEntry::Named(id, _) => placement.resources.volumes.iter().any(|declared| declared.id == **id),
        };
        let (declared, left) = state.volumes.iter().partition::<Vec<_>, _>(is_declared);
        let lost = declared.iter().filter_map(|volume| Some((volume.owner(), volume.lost(engines.get(volume.machine()?)?)?)));
        findings.extend(lost.map(|(owner, reason)| DeploymentError::from(RecordError::Retained(NEVec::new(reason))).at(owner)));
        let left = left.iter().filter(|volume| {
            let seen = volume.machine().and_then(|on| engines.get(on));
            placement.refused.is_empty() && (!volume.is_local() || seen.is_none_or(|seen| !seen.lacks_volume(volume.name())))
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
            let mounted = state.records.iter().filter(|(address, _)| is_kept(address)).find(|(_, record)| record.live().any(|request| request.dependencies.contains(&owner)));
            let remaining = mounted.map(|(address, _)| address).or_else(|| (!included(&owner) && placement.dependencies.declares(&owner)).then_some(&owner))?;
            let reason = format!("{remaining} holds {owner} on {disk}. Include the workload in this apply before moving the disk");
            Some(refused(&StepKind::AttachmentRelease(disk.root()).into(), reason))
        });
        departing.collect()
    }

    async fn entrances(&self, placement: &Placement, returnable: &BTreeSet<Id<{ Kind::Machine }>>) -> (BTreeMap<Id<{ Kind::Machine }>, Exposure>, Findings) {
        let (environment, state) = (self.environment, self.known());
        let (routes, hosts) = (placement.routes.as_slice(), self.reported_hosts((&self.inventory).into(), state));
        let files = self.certificate_files(routes, state);
        let ip = |address: Address| self.inventory.assets.get(&address)?.as_ref()?.observed.ip();
        let has_private = routes.iter().any(|routed| routed.route.visibility == Visibility::Private);
        let is_joining =
            |entrance: &Id<{ Kind::Machine }>| has_private && hosts.get(&entrance.clone().into()).is_some_and(|host| host.interfaces.iter().any(|interface| interface.attachment.address.is_none()));
        let joining = placement.entrances.iter().filter(|entrance| is_joining(entrance)).collect::<BTreeSet<_>>();
        let (entered, unread): (Vec<_>, Vec<_>) = placement.entrances.iter().filter(|_| !routes.is_empty()).partition_map(|entrance| {
            let seen = self.inventory.machines.get(entrance.name()).zip(self.machines.get(entrance.name())).and_then(|(machine, reached)| {
                let reserved = reserved(environment, entrance).map(ip).collect();
                let public = Reported { facts: Some(machine.host.as_ref()?), server: machine.server.as_ref() }.public(self.find(entrance)?).unwrap_or_default();
                Some((self.exposure(routes, hosts.get(&entrance.clone().into())?, entrance, public, reserved)?, &reached.engine))
            });
            seen.map_or_else(|| Either::Right(Note::UnreadEntrance { entrance: entrance.into() }), |(exposure, engine)| Either::Left((entrance, exposure, engine)))
        });
        let planned = each(&entered, self.run.parallel, async |(entrance, exposure, engine)| {
            let Some(Engine { docker, observed, .. }) = engine else { return None };
            let desired = launching(observed, BTreeSet::new());
            let planning = async {
                let settings = self.proxy_settings(routes, exposure.clone()).await?;
                Gateway::observe(docker, entrance, observed, &desired).await?.planned(&settings, &files).await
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
            Some((Address::from(StepKind::Proxy(entrance.name())), planned))
        });
        let mut findings = planned.await.into_iter().flatten().collect::<Findings>();
        let exposed = entered.iter().map(|(_, exposure, _)| exposure).collect::<Exposure>();
        let has_gateway = environment.ingress.as_ref().is_some_and(|ingress| ingress.gateways().next().is_some());
        let settled = routes.iter().filter(|routed| match routed.route.visibility {
            Visibility::Private => joining.is_empty(),
            Visibility::Public => !has_gateway,
        });
        findings.extend(exposed.refusals(settled).filter(|_| unread.is_empty()).map(|(subject, error)| error.at(subject)));
        let unresolved = private_only(routes).filter(|routed| !routed.is_published() && !exposed.private.is_empty()).map(|routed| &routed.hostname).collect::<BTreeSet<_>>();
        findings.extend(unresolved.into_iter().map(|hostname| Note::UnmanagedName { hostname: hostname.clone(), addresses: exposed.private.clone() }));
        findings.extend(unread);
        (entered.into_iter().map(|(entrance, exposure, _)| (entrance.clone(), exposure)).collect(), findings)
    }

    async fn names(&self, Connectivity { placement, state, .. }: &Connectivity<'_>, exposures: &BTreeMap<Id<{ Kind::Machine }>, Exposure>, returnable: &BTreeSet<Id<{ Kind::Machine }>>) -> Findings {
        let is_included = |routed: &&Addressed| self.is_whole() || routed.route.target.declared().is_some_and(|target| self.includes(placement, &claimed(target)));
        let published = Addressed::published(&placement.routes);
        let announced = placement.routes.iter().filter(|routed| published.get(&routed.hostname) == Some(&routed.route.visibility));
        let announced = announced.filter(is_included).map(|routed| (&routed.hostname, Some(routed)));
        let hosts = state.names().filter(|_| self.is_whole()).map(|(host, _)| (host, None)).chain(announced).collect::<BTreeMap<_, _>>();
        let leading = placement.entrances.iter().filter(|machine| state.entrance(machine).is_none_or(|entrance| entrance.withdrawal.is_none() || returnable.contains(*machine)));
        let exposure = leading.map(|machine| exposures.get(machine)).collect::<Option<Vec<_>>>().map(|exposures| exposures.into_iter().collect::<Exposure>());
        Box::pin(self.observe_names(state, hosts, exposure.as_ref(), &self.inventory.tunnels, !self.review.restores())).await.into_iter().collect()
    }
}

impl Inventory {
    fn charged(&self) -> (Vec<Quota>, Vec<Note>) {
        let machines = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate));
        let machines = machines.filter_map(|(name, machine)| Some((Address::from(Segment::Machine(name.clone())), machine.observed.as_ref()?)));
        let machines = machines.map(|(address, offering)| (address, offering.quotas.as_slice(), offering.reservations.as_slice()));
        let others = self.offers.iter().filter_map(|(address, offer)| Some((address.clone(), offer.quotas.as_deref()?, <&[_]>::default())));
        let orders = machines.chain(others).collect_vec();
        let unlisted = orders.iter().filter(|(_, quotas, _)| quotas.is_empty()).map(|(order, ..)| Note::UnlistedQuota { order: order.clone() });
        let unlisted = unlisted.collect_vec();
        let (quotas, varying): (Vec<_>, Vec<_>) = demands(orders)
            .into_iter()
            .map(|QuotaDemand { scope, name, remaining, is_steady, required, slots }| {
                let varying = (!is_steady).then(|| Note::VaryingQuota { scope: scope.to_string(), name: name.to_owned(), remaining });
                let reservations = slots.into_iter().map(|Slots { orders, available, units }| Reservation { orders, available, units }).collect();
                (Quota { scope: scope.to_string(), name: name.to_owned(), remaining, orders: required, reservations }, varying)
            })
            .unzip();
        (quotas, varying.into_iter().flatten().chain(unlisted).collect())
    }
}

fn unrouted_buckets(placement: &Placement) -> impl Iterator<Item = Note> {
    let stored = placement.resources.instances.iter().flat_map(|instance| instance.hosting.machines().map(move |on| (on, &instance.shares)));
    let public = stored.flat_map(|(on, shares)| {
        shares
            .iter()
            .filter(|share| placement.selection.includes(&share.owner) && !share.is_read() && matches!(share.kind, ShareKind::Bucket(BucketPolicy { public: true, .. })))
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
