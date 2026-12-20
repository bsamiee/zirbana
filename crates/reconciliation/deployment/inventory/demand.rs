use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use itertools::Itertools;
use oci_spec::image::Arch;
use zirbana_document::definition::Document;
use zirbana_document::environment::Environment;
use zirbana_document::machine::Capacity;
use zirbana_document::measure::Size;
use zirbana_document::names::Name;
use zirbana_plan::placement::{Candidates, Placement};
use zirbana_plan::scheduling::{Compute, Evidence, FailureDomain, Limits, Price, Workload};
use zirbana_vendors::account::Provider;
use zirbana_vendors::capacity::{Availability, Storage};

use super::{Demand, Inventory, Machine, Provision, ssh};

impl Demand {
    fn requested(count: usize, Compute { cpus, memory, gpus }: Compute) -> Self {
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

pub(crate) fn overlaps<'machine>(hosts: impl IntoIterator<Item = (&'machine Name, &'machine ssh::Observation)>) -> impl Iterator<Item = (Vec<&'machine Name>, String)> {
    let observations = hosts.into_iter().collect::<Vec<_>>();
    let boot = observations.iter().filter_map(|&(name, host)| Some((host.machine.boot_id.as_ref().ok().copied()?, [name])));
    let docker = observations.iter().filter_map(|&(name, host)| Some((host.docker.identity()?, [name])));
    let groups = |names: &[_]| names.len() > 1;
    let boots = zirbana_document::error::grouped::<_, _, Vec<_>>(boot).into_values().filter(|names| groups(names)).map(|names| (names, [SharedIdentity::Boot]));
    let engines = zirbana_document::error::grouped::<_, _, Vec<_>>(docker).into_values().filter(|names| groups(names)).map(|names| (names, [SharedIdentity::Docker]));
    zirbana_document::error::grouped::<_, _, BTreeSet<_>>(boots.chain(engines)).into_iter().map(|(names, kinds)| {
        let reason = format!("Machines {} share the same {}", names.iter().format(", "), kinds.iter().format(" and "));
        (names, reason)
    })
}

impl Machine {
    fn quoted(&self, declaration: &zirbana_document::machine::Machine) -> bool {
        self.provision == Some(Provision::Allocate) || (declaration.server.is_none() && !matches!(declaration.capacity, Capacity::Ssh(_)))
    }

    fn limits(&self, declaration: &zirbana_document::machine::Machine) -> Limits {
        let catalog = self.observed.as_ref();
        let actual = self.server.as_ref();
        let domain = actual
            .and_then(|instance| {
                let provider = Provider::for_capacity(&declaration.capacity)?;
                Some(FailureDomain { provider: provider.to_string(), location: instance.zone.as_ref().unwrap_or(&instance.region).clone() })
            })
            .or_else(|| {
                let offering = catalog?;
                let solely = offering.places.iter().filter(|place| place.availability == Availability::Offered).exactly_one().ok()?;
                Some(FailureDomain { provider: offering.provider.to_string(), location: solely.id.clone() })
            });
        let cost = catalog.and_then(|offering| {
            let price = offering.prices.iter().filter_map(|price| Some(Price { currency: price.currency.clone(), per_second: price.unit_rate()? })).exactly_one().ok()?;
            Some(price)
        });
        let resized = self.provision == Some(Provision::Resize);
        let capacity = self.host.as_ref().filter(|_| !resized).map_or_else(
            || {
                let hardware = actual.filter(|_| !resized).map(|server| &server.hardware);
                Limits {
                    available: !matches!(declaration.capacity, Capacity::Ssh(_))
                        && (self.provision.is_some() || actual.is_some() || (declaration.server.is_none() && catalog.is_some()))
                        && catalog.is_none_or(|offering| !offering.unavailable()),
                    cpus: hardware.and_then(|bits| bits.vcpus).or_else(|| catalog?.hardware.vcpus),
                    memory_bytes: hardware.and_then(|bits| bits.memory_bytes).or_else(|| catalog?.hardware.memory_bytes),
                    gpus: self.provision.and_then(|_| hardware.and_then(|bits| bits.gpus).or_else(|| catalog?.hardware.gpus)),
                    disk_bytes: self.provision.and_then(|provision| match (provision, catalog?.storage) {
                        (Provision::Allocate, Some(Storage::Included(bytes))) => Some(bytes),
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
        self.host
            .as_ref()
            .map(|host| core::slice::from_ref(&host.machine.architecture))
            .or_else(|| self.server.as_ref().map(|instance| instance.hardware.architectures.as_slice()).filter(|arches| !arches.is_empty()))
            .or_else(|| self.observed.as_ref().map(|offering| offering.hardware.architectures.as_slice()))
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
        self.quotas(environment);
        let mut conflicting = BTreeSet::new();
        for (names, reason) in overlaps(self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?)))) {
            conflicting.extend(names);
            self.failures.push(reason);
        }
        let images = requested
            .resources
            .containers
            .iter()
            .map(|container| (Workload::Container(container.id.clone()), container.image.whole()))
            .chain(requested.processes.iter().filter_map(|process| Some((Workload::Process(process.process.clone()), apps.get(process.process.app.name())?.clone()))))
            .collect::<BTreeMap<_, _>>();
        let machines = environment
            .machines
            .iter()
            .filter_map(|declaration| {
                let name = declaration.id.name();
                let machine = self.machines.get(name)?;
                let mut limits = machine.limits(declaration);
                limits.available &= !conflicting.contains(name) && machine.constraints.is_empty();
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
                let addresses = machine.host.as_ref().and_then(ssh::Observation::addresses).or_else(|| Some(machine.server.as_ref()?.private.iter().copied().collect()))?;
                Some((name.clone(), addresses))
            })
            .collect();
        let running = requested
            .processes
            .iter()
            .filter(|run| !run.once.is_task())
            .map(|run| {
                let running = run
                    .on
                    .machines
                    .iter()
                    .filter_map(|machine| {
                        let name = machine.name();
                        self.machines.get(name)?.host.as_ref()?.running.get(&run.process).map(|&count| (name.clone(), count))
                    })
                    .collect();
                (Workload::Process(run.process.clone()), running)
            })
            .collect();
        let pending_disk = self.machines.iter().filter_map(|(name, machine)| machine.host.as_ref()?.bootstrap.then(|| name.clone())).collect();
        let evidence = Evidence { machines, addresses, running, pending_disk, retained: retained.cloned().unwrap_or_default(), ..Evidence::default() };
        let plan = async {
            let schedule = requested.schedule(document, environment, evidence).map_err(|error| error.to_string())?;
            tokio::task::spawn_blocking(move || schedule.solve(deadline.map(|end| end.saturating_duration_since(Instant::now()))))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| error.to_string())
        }
        .await;
        let accepted = match plan {
            Ok(placement) => Some(placement),
            Err(error) => {
                self.unscheduled = Some(error.to_string());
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

    fn quotas(&mut self, environment: &Environment) {
        let prospective = environment
            .machines
            .iter()
            .filter_map(|declared| {
                let machine = self.machines.get(declared.id.name())?;
                machine.observed.as_ref().filter(|offering| machine.quoted(declared) && !offering.unavailable()).map(|offering| (declared.id.name(), offering))
            })
            .collect::<Vec<_>>();
        let readings = prospective.iter().flat_map(|(_, offering)| offering.quotas.iter().map(|quota| ((offering.provider, &quota.scope, &quota.name), [quota])));
        let totals = zirbana_document::error::grouped::<_, _, Vec<_>>(readings)
            .into_iter()
            .map(|(scope, quotas)| {
                let required = quotas.iter().map(|quota| u128::from(quota.required)).sum::<u128>();
                let remaining = quotas.into_iter().map(|quota| quota.limit.saturating_sub(quota.used)).min().unwrap_or_default();
                (scope, (required, remaining))
            })
            .collect::<BTreeMap<_, _>>();
        let shortages = prospective
            .iter()
            .map(|(name, offering)| {
                let constraints = offering
                    .quotas
                    .iter()
                    .filter_map(|quota| {
                        let &(required, remaining) = totals.get(&(offering.provider, &quota.scope, &quota.name))?;
                        (required > u128::from(remaining)).then(|| format!("{} in {} needs {required} across the environment, {remaining} remaining", quota.name, quota.scope))
                    })
                    .unique()
                    .collect::<Vec<_>>();
                ((*name).clone(), constraints)
            })
            .collect::<Vec<_>>();
        shortages.into_iter().for_each(|(name, constraints)| {
            if let Some(machine) = self.machines.get_mut(&name) {
                machine.constraints.extend(constraints);
            }
        });
    }
}

pub(crate) fn demands(placement: &Placement) -> BTreeMap<&Name, Demand> {
    placement.allocations().map(|allocation| {
        let mut demand = Demand::requested(allocation.copies, allocation.compute);
        match allocation.workload {
            Workload::Process(_) => demand.replicas = allocation.copies as u128,
            Workload::Container(_) => demand.containers = 1,
            Workload::Daemon(_) => demand.daemons = 1,
            Workload::Instance(_) => demand.services = 1,
        }
        (allocation.machine.name(), demand)
    }).into_grouping_map().sum().into_iter().collect()
}
