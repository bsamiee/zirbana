use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use itertools::Itertools;
use microlp::SolveOptions;
use oci_spec::image::Arch;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Capacity;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Address, Kind};
use zirbana_accounts::Observation;
use zirbana_compute::offers::{Availability, Storage};
use zirbana_mesh_networks::peers::Peer;
use zirbana_placement::placement::{Candidates, Placement};
use zirbana_placement::scheduling::{Compute, Evidence, FailureDomain, Limits, Price, Quota};
use zirbana_placement::selection::{Change, Role};

use super::{Demand, Inventory, Machine, Provision, overlay_addresses, ssh};
use crate::accounts::compute::provider;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
enum SharedIdentity {
    #[display("Linux boot")]
    Boot,
    #[display("Docker engine")]
    Docker,
}

pub(crate) fn evidence<'observed>(
    hosts: impl IntoIterator<Item = (&'observed Name, &'observed ssh::Observation)>,
    peers: impl IntoIterator<Item = &'observed Observation<Peer>>,
) -> (Evidence, BTreeMap<Name, Vec<String>>) {
    let hosts = hosts.into_iter().collect::<BTreeMap<_, _>>();
    let shared = overlaps(hosts.iter().map(|(&name, &host)| (name, host))).flat_map(|(names, reason)| names.into_iter().map(move |name| (name.clone(), [reason.clone()])));
    let shared = grouped::<_, _, Vec<_>>(shared);
    let machines = hosts.iter().map(|(&name, host)| {
        let limits = host.limits();
        (name.clone(), Limits { available: limits.available && !shared.contains_key(name), ..limits })
    });
    let addresses = hosts.iter().filter_map(|(&name, host)| Some((name.clone(), host.addresses()?))).collect();
    let running = hosts.iter().flat_map(|(&name, host)| host.running.iter().map(move |(process, &copies)| (Address::from(process), [(name.clone(), copies)])));
    let pending_disk = hosts.iter().filter(|(_, host)| host.bootstrap).map(|(&name, _)| name.clone()).collect();
    let overlay_addresses = overlay_addresses(&addresses, peers);
    (Evidence { machines: machines.collect(), running: grouped(running), pending_disk, addresses, overlay_addresses, ..Evidence::default() }, shared)
}

fn overlaps<'machine>(hosts: impl IntoIterator<Item = (&'machine Name, &'machine ssh::Observation)>) -> impl Iterator<Item = (Vec<&'machine Name>, String)> {
    let observations = hosts.into_iter().collect::<Vec<_>>();
    let boot = observations.iter().filter_map(|&(name, host)| Some((host.machine.boot_id.0.as_ref().ok().copied()?, [name])));
    let docker = observations.iter().filter_map(|&(name, host)| Some((host.docker.identity()?, [name])));
    let unique = |names: BTreeSet<_>| (names.len() > 1).then(|| names.into_iter().collect::<Vec<_>>());
    let boots = grouped::<_, _, BTreeSet<_>>(boot).into_values().filter_map(unique).map(|names| (names, [SharedIdentity::Boot]));
    let engines = grouped::<_, _, BTreeSet<_>>(docker).into_values().filter_map(unique).map(|names| (names, [SharedIdentity::Docker]));
    grouped::<_, _, BTreeSet<_>>(boots.chain(engines)).into_iter().map(|(names, kinds)| {
        let reason = format!("Machines {} share the same {}", names.iter().format(", "), kinds.iter().format(" and "));
        (names, reason)
    })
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

    fn architectures(&self) -> &[Arch] {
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
        document: &Document,
        environment: &Environment,
        apps: &BTreeMap<&Name, String>,
        retained: Option<&BTreeMap<Name, Name>>,
        deadline: Option<Instant>,
    ) -> Option<Placement> {
        let allocating = self.machines.iter().filter(|(_, machine)| machine.provision == Some(Provision::Allocate)).map(|(name, _)| name.clone()).collect();
        let (quotas, diagnostics) = self.quotas(&allocating);
        self.quota_diagnostics = diagnostics;
        let (observed, shared) = evidence(self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?))), &self.peers);
        self.failures.extend(shared.values().flatten().unique().cloned());
        let images = requested
            .resources
            .containers
            .iter()
            .map(|container| (Address::from(&container.id), container.image.whole()))
            .chain(requested.processes.iter().filter_map(|process| Some((Address::from(&process.process), apps.get(process.process.app.name())?.clone()))))
            .collect::<BTreeMap<_, _>>();
        let machines = environment
            .machines
            .iter()
            .filter_map(|declaration| {
                let name = declaration.id.name();
                let machine = self.machines.get(name)?;
                let mut limits = machine.limits(declaration);
                limits.available &= !shared.contains_key(name) && machine.constraints.is_empty();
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
        let evidence = Evidence { machines, addresses, pending_network, quotas, allocating, retained: retained.cloned().unwrap_or_default(), ..observed };
        let plan = async {
            let schedule = requested.schedule(document, environment, Change::default(), evidence);
            tokio::task::spawn_blocking(move || {
                let mut options = SolveOptions::default();
                options.time_limit = deadline.map(|end| end.saturating_duration_since(tokio::time::Instant::now().into_std()));
                schedule.solve(options)
            })
            .await
            .map_err(|error| error.to_string())?
            .map_err(|error| error.to_string())
        }
        .await;
        let accepted = match plan {
            Ok(placement) => {
                self.failures.extend(placement.refused.iter().map(|(address, conflicts)| format!("{address} is withheld: {}", conflicts.iter().format(", "))));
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
