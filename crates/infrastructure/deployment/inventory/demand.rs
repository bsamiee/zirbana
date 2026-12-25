use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use microlp::SolveOptions;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use serde::Deserialize;
use tokio::time::Instant;
use zirbana::app::process::Cpus;
use zirbana::container::Lifetime;
use zirbana::errors::grouped;
use zirbana::machine::Reach;
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::Visibility;
use zirbana_accounts::Observation;
use zirbana_compute::offers::{self, Availability, LocationKind, Storage};
use zirbana_docker::Project;
use zirbana_docker::containers::{is_running, labels, name_of};
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::PlanError;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::scheduling::{Allocation, Compute, Evidence, FailureDomain, Limits, Price, Quota};
use zirbana_placement::selection::Role;
use zirbana_placement::services::{BucketPolicy, ShareKind};
use zirbana_provisioning::record::Request;

use super::{Demand, Inventory, Machine, Provision, Reached, ssh, unread};
use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::application::launching;
use crate::ingress::{Exposure, Gateway, dns, edge};
use crate::ownership::{WorkloadLabel, labelled};
use crate::plan::{Planner, works};
use crate::state::Snapshot;
use crate::storage::reserved;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EVIDENCE]

pub(crate) fn evidence<'observed>(
    hosts: impl IntoIterator<Item = (&'observed Name, &'observed ssh::Observation)>,
    peers: impl IntoIterator<Item = &'observed Observation<Peer>>,
) -> (Evidence, BTreeMap<Name, String>) {
    let hosts = hosts.into_iter().collect::<BTreeMap<_, _>>();
    let booted = grouped::<_, _, BTreeSet<_>>(hosts.iter().filter_map(|(&name, host)| Some((host.machine.boot_id.0.as_ref().ok()?, [name]))));
    let shared = booted.into_values().filter(|names| names.len() > 1).flat_map(|names| {
        let reasons = names.iter().map(|&name| (name.clone(), format!("its host is also declared as {}", names.iter().filter(|other| **other != name).format(", "))));
        reasons.collect_vec()
    });
    let shared = shared.collect::<BTreeMap<_, _>>();
    let machines = hosts.iter().map(|(&name, host)| {
        let limits = host.limits();
        (name.clone(), Limits { available: limits.available && !shared.contains_key(name), ..limits })
    });
    let running = hosts.iter().flat_map(|(&name, host)| {
        let processes = host.containers().into_iter().flatten().filter(|(_, held)| held.running).filter_map(|(_, held)| held.process.as_ref());
        processes.counts().into_iter().map(move |(process, copies)| (Address::from(process), [(name.clone(), copies)]))
    });
    let addresses = hosts.iter().filter_map(|(&name, host)| Some((name.clone(), host.addresses()?))).collect::<BTreeMap<_, _>>();
    let peers = peers.into_iter().filter(|peer| peer.ready).filter_map(|peer| Some((peer.name.as_deref()?, &peer.observed))).into_group_map();
    let overlay_addresses = addresses.iter().filter_map(|(name, addresses)| {
        let peer = peers.get(name.as_ref())?.iter().exactly_one().ok()?;
        Some((name.clone(), addresses & &peer.addresses)).filter(|(_, common)| !common.is_empty())
    });
    let evidence = Evidence { machines: machines.collect(), running: grouped(running), overlay_addresses: overlay_addresses.collect(), addresses, ..Evidence::default() };
    (evidence, shared)
}

fn recorded<'run>(state: &Snapshot, serving: impl IntoIterator<Item = &'run ProcessReference>, is_unseen: impl Fn(&Name) -> bool) -> Evidence {
    let serving = serving.into_iter().filter_map(|process| {
        let address = Address::from(process);
        let on = BTreeMap::<Id<{ Kind::Machine }>, usize>::deserialize(state.record(&address)?.standing.as_ref()?.work.get("on")?).ok()?;
        Some((address, on.into_iter().map(|(machine, copies)| (machine.name().clone(), copies)).filter(|(machine, _)| is_unseen(machine)).collect()))
    });
    let others = state.records.iter().filter(|(address, _)| address.kind() != Kind::Process).filter_map(|(address, record)| Some((address, &record.standing.as_ref()?.work)));
    let (placed, present): (Vec<_>, _) = others.partition_map(|(address, work)| {
        let workload = if let [Segment::Instance(_), Segment::Runtime] = address.segments() { address.parent() } else { None }.unwrap_or_else(|| address.clone());
        let on = work.get("on").filter(|_| matches!(workload.kind(), Kind::Instance | Kind::Container | Kind::Daemon));
        match on.and_then(|on| Id::<{ Kind::Machine }>::deserialize(on).ok()) {
            Some(on) => Either::Left((workload, BTreeMap::from([(on.name().clone(), 1)]))),
            None => Either::Right(workload),
        }
    });
    Evidence {
        running: placed.into_iter().chain(serving).collect(),
        present,
        retained: state.volumes.iter().map(|(name, on)| (state.services.address(name), on.clone())).collect(),
        messages: grouped(state.records.iter().flat_map(|(address, record)| record.live().filter_map(messages).map(|held| (address.clone(), held)))),
        servers: state.services.instances.iter().filter_map(|(name, held)| held.ownership.as_deref().map(|owned| (held.address(name), (owned.category, owned.engine)))).collect(),
        installed: state.services.instances.iter().filter_map(|(name, held)| Some((name.clone(), held.postgres.as_deref()?.clone()))).collect(),
        ..Evidence::default()
    }
}

fn messages(Request { work, .. }: &Request<Address>) -> Option<BTreeSet<String>> {
    let held = work.get("queues").into_iter().chain(work.get("streams")).flat_map(|held| held.as_array().into_iter().flatten());
    work.get("queues").map(|_| held.filter_map(|message| message.get("native")?.as_str().map(str::to_owned)).collect())
}

fn compute(reached: &BTreeMap<Name, Reached>) -> BTreeMap<Address, Compute> {
    let containers = reached.values().filter_map(|reached| reached.engine.as_ref()).flat_map(|(_, _, observed)| &observed.containers).filter(|held| is_running(held));
    let held = containers.filter_map(|held| {
        let process = ProcessReference::from_hostname(labelled(labels(held), WorkloadLabel::Application)?).ok()?;
        let limits = held.host_config.as_ref()?;
        let devices = limits.device_requests.iter().flatten().flat_map(|request| request.device_ids.iter().flatten()).count();
        let positive = |value: Option<i64>| value.and_then(|value| NonZero::new(u64::try_from(value).ok()?));
        let compute = Compute {
            cpus: positive(limits.nano_cpus).and_then(|nanos| Cpus::from_thousandths(u32::try_from(nanos.get().div_ceil(1_000_000)).ok()?)),
            memory: positive(limits.memory).map(Size),
            gpus: u16::try_from(devices).ok().and_then(NonZero::new),
            ..
        };
        Some((Address::from(&process), compute))
    });
    let largest = held.into_grouping_map().reduce(|most, _, next| Compute { cpus: most.cpus.max(next.cpus), memory: most.memory.max(next.memory), gpus: most.gpus.max(next.gpus), .. });
    largest.into_iter().collect()
}

impl Machine {
    fn limits(&self, declared: &zirbana::machine::Machine, is_whole: bool) -> Limits {
        let (offer, server) = (self.observed.as_ref().map(|offering| &offering.offer), self.server.as_ref());
        let is_resized = self.provision == Some(Provision::Resize);
        let capacity = match self.host.as_ref().map(ssh::Observation::limits) {
            Some(reached) if !(is_resized && is_whole) => reached,
            reached => {
                let hardware = [server.filter(|_| !is_resized).map(|server| &server.observed.hardware), offer.map(|offer| &offer.hardware)];
                let known = || hardware.into_iter().flatten();
                let is_sold = offer.is_none_or(|offer| !offer.is_unavailable());
                Limits {
                    available: match (self.provision, server) {
                        (Some(Provision::Allocate | Provision::Resize), _) => is_sold,
                        (None, None) => is_sold && offer.is_some() && declared.reach() == Reach::Priced,
                        _ => true,
                    },
                    cpus: known().find_map(|held| held.vcpus),
                    memory_bytes: known().find_map(|held| held.memory_bytes),
                    gpus: known().find_map(|held| held.gpus),
                    disk_bytes: match (self.provision, offer.and_then(|offer| offer.storage)) {
                        (Some(Provision::Allocate | Provision::Initialize), Some(Storage::Included(bytes))) => Some(bytes),
                        _ => reached.and_then(|reached| reached.disk_bytes),
                    },
                    ..Limits::default()
                }
            }
        };
        let sold = || offer?.locations.iter().filter(|location| location.availability == Availability::Offered).exactly_one().ok();
        let place = |region: Option<&str>, zone: Option<&str>| Some([region, zone].into_iter().flatten().join("/")).filter(|place| !place.is_empty());
        let domain = provider(&declared.capacity).and_then(|provider| {
            let running = server.and_then(|server| place(server.location.region(provider), server.location.zone.as_deref()));
            let location = running.or_else(|| match sold()? {
                offers::Location { kind: LocationKind::Zone { region }, id, .. } => place(region.as_deref(), Some(id)),
                offers::Location { id, .. } => Some(id.clone()),
            });
            Some(FailureDomain { provider: provider.to_string(), location: location? })
        });
        let prices = offer.into_iter().flat_map(|offer| &offer.prices);
        Limits { failure_domain: domain, cost: prices.filter_map(|price| Some(Price { currency: price.currency.clone(), per_second: price.unit_rate()? })).exactly_one().ok(), ..capacity }
    }

    pub(crate) fn architectures(&self) -> &[Arch] {
        let host = self.host.as_ref().map(|host| core::slice::from_ref(&host.machine.architecture));
        let server = self.server.as_ref().map(|server| server.observed.hardware.architectures.as_slice());
        let offer = self.observed.as_ref().map(|offering| offering.offer.hardware.architectures.as_slice());
        [host, server, offer].into_iter().flatten().find(|known| !known.is_empty()).unwrap_or_default()
    }

    fn starts(&self) -> bool { self.host.is_none() && self.provision.is_some_and(Provision::is_reconnecting) }
}

// --- [ASSIGNMENT]

impl Inventory {
    pub(crate) async fn assign(&mut self, planner: &Planner<'_>, requested: &Intent, state: Option<&Snapshot>, reached: &BTreeMap<Name, Reached>, deadline: Option<Instant>) -> Option<Placement> {
        let Planner { operator, named, .. } = planner;
        let (observed, shared) = evidence(self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?))), &self.peers);
        let serving = requested.processes.iter().filter(|run| !run.trigger.is_task()).map(|run| &run.process);
        let is_unseen = |name: &Name| self.machines.get(name).is_some_and(|machine| machine.host.as_ref().and_then(ssh::Observation::containers).is_none());
        let recorded = state.map_or_default(|state| recorded(state, serving, is_unseen));
        let is_ordered = |name: &Name| self.machines.get(name).is_some_and(|machine| machine.provision == Some(Provision::Allocate));
        let standing = recorded.running.into_iter().map(|(workload, on)| (workload, on.into_iter().filter(|(machine, _)| !is_ordered(machine)).collect()));
        let images = planner.images(requested).into_iter().filter_map(|(user, image)| Some((user, self.platforms.get(&image.whole())?))).collect_vec();
        let machines = named.machines.iter().filter_map(|declared| {
            let name = declared.id.name();
            let machine = self.machines.get(name)?;
            let (limits, known) = (machine.limits(declared, planner.is_whole()), machine.architectures());
            let incompatible = images.iter().filter(|(_, supported)| !known.is_empty() && !known.iter().any(|architecture| supported.contains(architecture)));
            let incompatible = incompatible.map(|(user, _)| user.clone()).collect();
            Some((name.clone(), Limits { available: limits.available && !shared.contains_key(name), incompatible, ..limits }))
        });
        let private = self.machines.iter().filter_map(|(name, machine)| Some((name.clone(), machine.server.as_ref()?.observed.private.iter().copied().collect::<BTreeSet<_>>())));
        let starting = self.machines.iter().filter(|(_, machine)| machine.starts()).map(|(name, _)| name.clone()).collect::<BTreeSet<_>>();
        let (quotas, notes) = self.quotas();
        let evidence = Evidence {
            machines: machines.collect(),
            running: grouped(observed.running.into_iter().chain(standing)),
            compute: compute(reached),
            addresses: private.filter(|(_, held)| !held.is_empty()).chain(observed.addresses).collect(),
            overlay_addresses: observed.overlay_addresses,
            allocating: starting,
            quotas,
            ..recorded
        };
        self.notes.extend(notes);
        self.failures.extend(shared.into_iter().map(|(name, reason)| unread(Segment::Machine(name), reason)));

        let schedule = requested.schedule(operator.document, named, planner.selecting(), evidence);
        let mut options = SolveOptions::default();
        options.time_limit = deadline.map(|end| end.saturating_duration_since(Instant::now()) / 2);
        let solved = tokio::task::spawn_blocking(move || schedule.solve(options)).await;
        let solved = solved.map_err(|error| DeploymentError::from(std::io::Error::from(error))).and_then(|solved| Ok(solved?));
        let placement = solved.map_err(|error| self.unscheduled = Some(error)).ok()?;

        let included = placement.allocations().filter(|allocation| placement.selection.role(allocation.workload) == Some(Role::Included));
        let demands = included.map(|allocation| (allocation.machine.name(), demand(&allocation))).into_grouping_map().sum();
        self.machines.iter_mut().for_each(|(name, machine)| machine.requested = demands.get(name).copied().unwrap_or_default());
        self.notes.extend(placement.termination.map(|_| "the time for placement ran out, so another assignment may keep more workloads where they run, spread them wider or cost less".to_owned()));
        self.failures.extend(placement.refused.iter().map(|(address, conflicts)| DeploymentError::from(PlanError::Conflicts(conflicts.clone())).at(address.clone())));
        let uncertified = edge::uncertified(&operator.accounts, &self.zones, &placement).await;
        self.failures.extend(crate::ingress::unreachable(named, &placement).into_iter().chain(uncertified).map(|(subject, error)| error.at(subject)));
        self.failures.extend(state.into_iter().flat_map(|state| works::unusable(&placement, state, &operator.topology(named))));
        self.notes.extend(unrouted_buckets(&placement));
        self.notes.extend(returning(&operator.project, &placement, reached));
        self.enter(planner, &placement, state, reached);
        (!planner.is_whole()).then(|| self.narrow(|subject| works::concerns(&placement.selection, true, named, subject)));
        Some(placement)
    }

    fn enter(&mut self, Planner { operator, named, .. }: &Planner<'_>, placement: &Placement, state: Option<&Snapshot>, reached: &BTreeMap<Name, Reached>) {
        let Some(entrance) = placement.ingress.as_ref().filter(|_| !placement.routes.is_empty()) else { return };
        let ip = |address: Address| self.assets.iter().find(|(held, _)| *held == address)?.1.as_ref()?.observed.ip();
        let seen = self.machines.get(entrance.name()).zip(reached.get(entrance.name())).and_then(|(machine, reached)| {
            let reserved = reserved(named, entrance).map(ip).collect();
            Exposure::of((named, placement), entrance, (machine.host.as_ref()?, &self.peers), (machine.server.as_ref(), reached.connection.host()), reserved)
                .map(|exposure| (exposure, &reached.engine))
        });
        let Some((exposure, engine)) = seen else { return self.notes.push(format!("who reaches the routes shows once {entrance} runs and has its addresses")) };
        self.failures.extend(exposure.refusals(placement).map(|(subject, error)| error.at(subject)));
        let entered = Address::from(entrance).child(Segment::Ingress);
        if let Some((docker, _, observed)) = engine {
            let planned = Gateway::new(docker, &operator.project, entrance).planned(&launching(observed.clone(), BTreeSet::new()), &exposure, named.public_ingress(&placement.routes));
            let planned = self.settle(entered.clone(), planned);
            self.live.extend(planned.map(|planned| (entered, planned)));
        }
        let ttl = named.ingress.as_ref().and_then(|ingress| ingress.ttl);
        let public = placement.routes.iter().filter(|route| route.route.visibility == Visibility::Public).map(|route| (&route.address.fqdn, route.route.edge.is_none())).unique();
        for ((host, is_direct), recorded) in public.filter_map(|public| Some((public, state?))) {
            let (address, origins) = (Address::from(Segment::Route(host.clone())), is_direct.then_some(&exposure.public));
            let drifted = self.settle(address.clone(), dns::drifted(recorded, host, origins, ttl));
            self.live.extend(drifted.flatten().map(|drifted| (address, drifted)));
        }
        self.exposure = Some(exposure);
    }

    fn quotas(&self) -> (Vec<Quota>, Vec<String>) {
        let ordered = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate));
        let offerings = ordered.filter_map(|(name, machine)| Some((name, machine.observed.as_ref()?))).collect_vec();
        let readings = offerings.iter().flat_map(|&(machine, offering)| {
            let provider = offering.offer.provider;
            offering.quotas.iter().map(move |reading| ((provider, &reading.scope, &reading.name), [(machine, reading)]))
        });
        let (quotas, varying): (Vec<_>, Vec<_>) = grouped::<_, _, Vec<_>>(readings)
            .into_iter()
            .map(|((provider, scope, name), readings)| {
                let scope = format!("{provider} {scope}");
                let remaining = readings.iter().map(|(_, reading)| reading.limit.saturating_sub(reading.used)).min().unwrap_or_default();
                let is_steady = readings.iter().map(|(_, reading)| (reading.limit, reading.used)).all_equal();
                let varying = (!is_steady).then(|| format!("quota {name} in {scope} changed while it was read, and its lowest reading ({remaining} remaining) counts"));
                let by_machine = readings.into_iter().map(|(machine, reading)| (machine.clone(), reading.required)).collect();
                (Quota { scope, name: name.clone(), remaining, by_machine }, varying)
            })
            .unzip();
        let unlisted = offerings.iter().filter(|(_, offering)| offering.quotas.is_empty()).map(|(name, _)| format!("no quota was read for machine {name}, so its supplier can still refuse the order"));
        (quotas, varying.into_iter().flatten().chain(unlisted).collect())
    }
}

fn returning(project: &Project, placement: &Placement, reached: &BTreeMap<Name, Reached>) -> Vec<String> {
    let lasting = placement.resources.containers.iter().filter(|container| matches!(container.lifetime, Lifetime::Stable));
    let found = lasting.filter_map(|container| {
        let (_, _, observed) = reached.get(container.on.name())?.engine.as_ref()?;
        let former = container.options.aliases.iter().filter_map(|former| if let [Segment::Container(former)] = former.segments() { Some(former) } else { None });
        let names = iter::once(container.id.name()).chain(former).map(|name| project.container_name(name)).collect::<BTreeSet<_>>();
        let is_new = observed.containers.iter().filter_map(name_of).all(|name| !names.contains(name));
        let left = is_new.then(|| observed.returning(project, &container.id.to_string()))?.into_iter();
        Some(left.map(move |(path, volume)| format!("{} finds volume {} at {}, with what a container of that name left on {}", container.id, volume.name, path.display(), container.on)))
    });
    found.flatten().collect()
}

fn unrouted_buckets(placement: &Placement) -> impl Iterator<Item = String> {
    let stored = placement.resources.instances.iter().filter_map(|instance| Some((instance.placed.machine()?, &instance.shares)));
    let public = stored.flat_map(|(on, shares)| {
        shares
            .iter()
            .filter(|share| placement.selection.role(&share.owner) == Some(Role::Included) && !share.is_read() && matches!(share.kind, ShareKind::Bucket(BucketPolicy { public: true, .. })))
            .map(move |share| (on, share))
    });
    public.map(|(on, share)| format!("{} is public, and {on} serves it on its private addresses alone, as no route leads to a bucket. Nobody on the internet reads it", share.owner))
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
        cpus: cpus.map_or(Decimal::ZERO, |count| zirbana_placement::errors::cpus(u128::from(count.thousandths().get()) * copies)),
        memory_bytes: memory.map_or(0, |Size(bytes)| u128::from(bytes.get()) * copies),
        gpus: gpus.map_or(0, |count| u128::from(count.get()) * copies),
        unspecified_cpu: counted(cpus.is_none()),
        unspecified_memory: counted(memory.is_none()),
    }
}
