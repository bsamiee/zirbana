use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use microlp::SolveOptions;
use oci_spec::distribution::Reference;
use oci_spec::image::Arch;
use tokio::time::Instant;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_accounts::Observation;
use zirbana_compute::offers::{Availability, Storage};
use zirbana_docker::containers::{is_running, labels};
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::placement::{Candidates, Placement};
use zirbana_placement::scheduling::{Compute, Evidence, FailureDomain, Limits, Price, Quota};
use zirbana_placement::selection::{Change, Role};
use zirbana_postgres::installation::Installation;

use super::{Demand, Inventory, Machine, Provision, Reached, ssh, unread};
use crate::DeploymentError;
use crate::accounts::compute::provider;
use crate::ownership::{WorkloadLabel, labelled};
use crate::state::Snapshot;

impl Demand {
    fn requested(count: usize, Compute { cpus, memory, gpus, .. }: Compute) -> Self {
        let count = count as u128;
        Self {
            cpus: cpus.map_or(0, |limit| u128::from(limit.get()) * count),
            memory_bytes: memory.map_or(0, |Size(bytes)| u128::from(bytes.get()) * count),
            gpus: gpus.map_or(0, |limit| u128::from(limit.get()) * count),
            unspecified_cpu: u128::from(cpus.is_none()) * count,
            unspecified_memory: u128::from(memory.is_none()) * count,
            ..Self::default()
        }
    }
}

pub(crate) fn evidence<'observed>(
    hosts: impl IntoIterator<Item = (&'observed Name, &'observed ssh::Observation)>,
    peers: impl IntoIterator<Item = &'observed Observation<Peer>>,
) -> (Evidence, BTreeMap<Name, Vec<String>>) {
    let hosts = hosts.into_iter().collect::<BTreeMap<_, _>>();
    let shared = shared(&hosts);
    let machines = hosts.iter().map(|(&name, host)| {
        let limits = host.limits();
        (name.clone(), Limits { available: limits.available && !shared.contains_key(name), ..limits })
    });
    let addresses = hosts.iter().filter_map(|(&name, host)| Some((name.clone(), host.addresses()?))).collect::<BTreeMap<_, _>>();
    let running = hosts.iter().flat_map(|(&name, host)| {
        let processes = host.containers().into_iter().flatten().filter(|(_, held)| held.running).filter_map(|(_, held)| held.process.as_ref());
        processes.counts().into_iter().map(move |(process, copies)| (Address::from(process), [(name.clone(), copies)]))
    });
    let peers = peers.into_iter().filter_map(|peer| Some((peer.name.as_deref()?, &peer.observed))).into_group_map();
    let overlay_addresses = addresses.iter().filter_map(|(name, addresses)| {
        let peer = peers.get(name.as_ref())?.iter().exactly_one().ok().filter(|peer| peer.connected != Some(false))?;
        let common = addresses.intersection(&peer.addresses).copied().collect::<BTreeSet<_>>();
        (!common.is_empty()).then(|| (name.clone(), common))
    });
    let overlay_addresses = overlay_addresses.collect();
    let pending_disk = hosts.iter().filter(|(_, host)| host.bootstrap).map(|(&name, _)| name.clone()).collect();
    (Evidence { machines: machines.collect(), running: grouped(running), pending_disk, addresses, overlay_addresses, ..Evidence::default() }, shared)
}

fn recorded(evidence: &mut Evidence, state: &Snapshot) {
    let instances = &state.contents.record.instances;
    evidence.retained = state.contents.volumes.iter().map(|(name, on)| (state.contents.record.address(name), on.clone())).collect();
    evidence.installed.extend(instances.iter().filter_map(|(name, held)| Some((name.clone(), Installation::clone(held.postgres.as_deref()?)))));
    for (address, request) in state.records.iter().filter_map(|(address, record)| Some((address, record.standing.as_ref()?))) {
        let workload = if let [Segment::Instance(_), Segment::Runtime] = address.segments() { address.parent() } else { None }.unwrap_or_else(|| address.clone());
        let on = request.work.get("on").and_then(serde_json::Value::as_str).and_then(|on| on.parse::<Id<{ Kind::Machine }>>().ok());
        match on.filter(|_| matches!(workload.kind(), Kind::Instance | Kind::Container | Kind::Daemon)) {
            Some(on) => _ = evidence.running.entry(workload).or_default().insert(on.name().clone(), 1),
            None if workload.kind() != Kind::Process => _ = evidence.present.insert(workload),
            None => (),
        }
    }
}

fn compute(reached: &BTreeMap<Name, Reached>) -> BTreeMap<Address, Compute> {
    let containers = reached.values().filter_map(|reached| reached.engine.as_ref()).flat_map(|(_, _, observed)| &observed.containers).filter(|held| is_running(held));
    let limited = containers.filter_map(|held| {
        let process = ProcessReference::from_hostname(labelled(labels(held), WorkloadLabel::Application)?).ok()?;
        let limits = held.host_config.as_ref()?;
        let memory = limits.memory.and_then(|bytes| NonZero::new(u64::try_from(bytes).ok()?)).map(Size);
        let cpus = limits.nano_cpus.and_then(|nanos| NonZero::new(u16::try_from(nanos.div_euclid(1_000_000_000)).ok()?));
        Some((Address::from(&process), Compute { cpus, memory, .. }))
    });
    limited.collect()
}

fn shared(hosts: &BTreeMap<&Name, &ssh::Observation>) -> BTreeMap<Name, Vec<String>> {
    let identities = hosts.iter().flat_map(|(&name, host)| {
        let boot = host.machine.boot_id.0.as_ref().ok().map(ToString::to_string);
        let docker = host.engine().map(ToOwned::to_owned);
        [boot.map(|id| ((0, "Linux boot", id), [name])), docker.map(|id| ((1, "Docker engine", id), [name]))].into_iter().flatten()
    });
    let sharing = grouped::<_, _, BTreeSet<_>>(identities).into_iter().filter(|(_, names)| names.len() > 1).map(|((rank, kind, _), names)| (names, [(rank, kind)]));
    let reasons = grouped::<_, _, BTreeSet<_>>(sharing).into_iter().flat_map(|(names, kinds)| {
        let reason = format!("Machines {} share the same {}", names.iter().format(", "), kinds.iter().map(|(_, kind)| kind).format(" and "));
        names.into_iter().map(move |name| (name.clone(), [reason.clone()]))
    });
    grouped(reasons)
}

impl Machine {
    fn limits(&self, declaration: &zirbana::machine::Machine) -> Limits {
        let catalog = self.observed.as_ref().map(|offering| &offering.offer);
        let actual = self.server.as_ref();
        let domain = actual
            .and_then(|instance| {
                Some(FailureDomain { provider: provider(&declaration.capacity)?.to_string(), location: instance.location.zone.as_ref().or(instance.location.region.as_ref())?.clone() })
            })
            .or_else(|| {
                let offering = catalog?;
                let solely = offering.locations.iter().filter(|location| location.availability == Availability::Offered).exactly_one().ok()?;
                Some(FailureDomain { provider: offering.provider.to_string(), location: solely.id.clone() })
            });
        let cost = catalog.and_then(|offering| {
            let price = offering.prices.iter().filter_map(|price| Some(Price { currency: price.currency.clone(), per_second: price.unit_rate()? })).exactly_one().ok()?;
            Some(price)
        });
        let resized = self.provision == Some(Provision::Resize);
        let capacity = self.host.as_ref().filter(|_| !resized).map_or_else(
            || {
                let hardware = actual.filter(|_| !resized).map(|server| &server.observed.hardware);
                let needs_offering = matches!(self.provision, Some(Provision::Allocate | Provision::Resize)) || (self.provision.is_none() && actual.is_none());
                Limits {
                    available: !matches!(declaration.capacity, Capacity::Ssh(_))
                        && (self.provision.is_some() || actual.is_some() || (!declaration.uses_ssh() && catalog.is_some()))
                        && (!needs_offering || catalog.is_none_or(|offering| !offering.is_unavailable())),
                    cpus: hardware.and_then(|bits| bits.vcpus).or_else(|| catalog?.hardware.vcpus),
                    memory_bytes: hardware.and_then(|bits| bits.memory_bytes).or_else(|| catalog?.hardware.memory_bytes),
                    gpus: self.provision.and_then(|_| hardware.and_then(|bits| bits.gpus).or_else(|| catalog?.hardware.gpus)),
                    disk_bytes: self.provision.and_then(|provision| match (provision, catalog?.storage) {
                        (Provision::Allocate | Provision::Initialize, Some(Storage::Included(bytes))) => Some(bytes),
                        _ => None,
                    }),
                    ..Limits::default()
                }
            },
            ssh::Observation::limits,
        );
        Limits { failure_domain: domain, cost, ..capacity }
    }

    pub(crate) fn architectures(&self) -> &[Arch] {
        let resized = self.provision == Some(Provision::Resize);
        self.host
            .as_ref()
            .filter(|_| !resized)
            .map(|host| core::slice::from_ref(&host.machine.architecture))
            .or_else(|| self.server.as_ref().filter(|_| !resized).map(|instance| instance.observed.hardware.architectures.as_slice()).filter(|arches| !arches.is_empty()))
            .or_else(|| self.observed.as_ref().map(|offering| offering.offer.hardware.architectures.as_slice()))
            .unwrap_or_default()
    }
}

impl Inventory {
    pub(crate) async fn assign(
        &mut self,
        requested: &Placement<Candidates, Candidates>,
        (document, environment, change): (&Document, &Environment, Change),
        users: &[(Address, &Reference)],
        (state, reached): (Option<&Snapshot>, &BTreeMap<Name, Reached>),
        deadline: Option<Instant>,
    ) -> Option<Placement> {
        let allocating = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate)).map(|(name, _)| name.clone()).collect();
        let (quotas, diagnostics) = self.quotas(&allocating);
        self.quota_diagnostics = diagnostics;
        let (observed, shared) = evidence(self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?))), &self.peers);
        self.failures.extend(shared.iter().flat_map(|(name, reasons)| reasons.iter().map(move |reason| unread(Segment::Machine(name.clone()), reason.as_str()))));
        let process = |app: &Address| requested.processes.iter().map(|run| Address::from(&run.process)).filter(|process| app.contains(process)).collect::<Vec<_>>();
        let images = users.iter().flat_map(|(user, image)| if user.kind() == Kind::App { process(user) } else { vec![user.clone()] }.into_iter().map(|user| (user, image.whole())));
        let images = images.collect::<BTreeMap<_, _>>();
        let machines = environment
            .machines
            .iter()
            .filter_map(|declaration| {
                let name = declaration.id.name();
                let machine = self.machines.get(name)?;
                let mut limits = machine.limits(declaration);
                limits.available &= !shared.contains_key(name);
                let arches = machine.architectures();
                limits.incompatible.extend(images.iter().filter_map(|(unit, image)| {
                    let supported = self.platforms.get(image);
                    (!supported.is_some_and(|supported| arches.iter().any(|arch| supported.contains(arch)))).then(|| unit.clone())
                }));
                Some((name.clone(), limits))
            })
            .collect::<BTreeMap<_, _>>();
        let addresses = self
            .machines
            .iter()
            .filter_map(|(name, machine)| {
                let native = &machine.server.as_ref()?.observed.private;
                (!native.is_empty()).then(|| (name.clone(), native.iter().copied().collect()))
            })
            .chain(observed.addresses)
            .collect();
        let pending_network = self
            .machines
            .iter()
            .filter(|(_, machine)| machine.host.is_none() && matches!(machine.provision, Some(Provision::Allocate | Provision::Initialize)))
            .map(|(name, _)| name.clone())
            .collect();
        let mut evidence = Evidence { machines, addresses, pending_network, quotas, allocating, compute: compute(reached), ..observed };
        state.iter().for_each(|state| recorded(&mut evidence, state));
        let plan = async {
            let schedule = requested.schedule(document, environment, change, evidence);
            tokio::task::spawn_blocking(move || {
                let mut options = SolveOptions::default();
                options.time_limit = deadline.map(|end| end.saturating_duration_since(Instant::now()));
                schedule.solve(options)
            })
            .await
            .map_err(std::io::Error::from)?
            .map_err(DeploymentError::from)
        }
        .await;
        let accepted = match plan {
            Ok(placement) => {
                self.failures.extend(placement.refused.iter().map(|(address, conflicts)| unread(address.clone(), format!("withheld by {}", conflicts.iter().format(", ")))));
                Some(placement)
            }
            Err(error) => {
                self.unscheduled = Some(error);
                None
            }
        };
        for (name, demand) in accepted.iter().flat_map(demands) {
            if let Some(machine) = self.machines.get_mut(name) {
                machine.requested = demand;
            }
        }
        accepted
    }

    fn quotas(&self, allocating: &BTreeSet<Name>) -> (Vec<Quota>, Vec<String>) {
        let offerings = allocating.iter().map(|name| (name, self.machines.get(name).and_then(|machine| machine.observed.as_ref())));
        let reported = offerings
            .clone()
            .filter_map(|(name, offering)| Some((name, offering?)))
            .flat_map(|(machine, offering)| offering.quotas.iter().map(move |reading| ((offering.offer.provider, &reading.scope, &reading.name), [(machine, reading)])));
        let observed = grouped::<_, _, Vec<_>>(reported);
        let limits = observed.iter().map(|((provider, scope, name), readings)| {
            let remaining = readings.iter().map(|(_, reading)| reading.limit.saturating_sub(reading.used)).min().unwrap_or_default();
            let by_machine = grouped::<_, _, BTreeSet<_>>(readings.iter().map(|(machine, reading)| ((*machine).clone(), [reading.required])));
            let amounts = by_machine.iter().map(|(machine, required)| (machine.clone(), required.last().copied().unwrap_or_default())).collect();
            let scope = format!("{provider} {scope}");
            let disagreeing = readings.iter().map(|(_, reading)| (reading.limit, reading.used)).unique().nth(1).is_some() || by_machine.values().any(|required| required.len() > 1);
            (
                Quota { scope: scope.clone(), name: (*name).clone(), remaining, by_machine: amounts },
                disagreeing.then(|| format!("{name} in {scope} had varying readings, using {remaining} remaining and the largest observed requirement per machine")),
            )
        });
        let (quotas, diagnostics): (Vec<_>, Vec<_>) = limits.unzip();
        let unknown = offerings.filter(|(_, offering)| offering.is_none_or(|offering| offering.quotas.is_empty())).map(|(name, _)| format!("{name} has no observed allocation quotas"));
        (quotas, diagnostics.into_iter().flatten().chain(unknown).collect())
    }
}

pub(crate) fn demands(placement: &Placement) -> BTreeMap<&Name, Demand> {
    placement
        .allocations()
        .filter(|allocation| placement.selection.role(allocation.workload) == Some(Role::Included))
        .map(|allocation| {
            let mut demand = Demand::requested(allocation.copies, allocation.compute);
            match allocation.workload.kind() {
                Kind::Process => demand.replicas = allocation.copies as u128,
                Kind::Container => demand.containers = 1,
                Kind::Daemon => demand.daemons = 1,
                _ => demand.services = 1,
            }
            (allocation.machine.name(), demand)
        })
        .into_grouping_map()
        .sum()
        .into_iter()
        .collect()
}
