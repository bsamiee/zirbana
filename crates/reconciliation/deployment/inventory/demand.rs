use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use itertools::Itertools;
use oci_spec::image::Arch;
use zirbana_document::{Capacity, Document, Environment, Name, Server, Size};
use zirbana_plan::{Hosting, Limits, Placement, Schedule, bindings};
use zirbana_vendors::capacity::{Availability, Offering};

use super::{Demand, Inventory, Machine};

// --- [MODELS] --------------------------------------------------------------------------

struct QuotaDemand {
    required: u128,
    remaining: u64,
}

impl Demand {
    fn requested(count: u128, cpus: Option<NonZero<u16>>, memory: Option<Size>, gpus: Option<NonZero<u16>>) -> Self {
        Self {
            cpus: cpus.map_or(0, |limit| u128::from(limit.get()) * count),
            memory_bytes: memory.map_or(0, |Size(bytes)| u128::from(bytes.get()) * count),
            gpus: gpus.map_or(0, |limit| u128::from(limit.get()) * count),
            unspecified_cpu: u128::from(cpus.is_none()) * count,
            unspecified_memory: u128::from(memory.is_none()) * count,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn constraints(&self, offering: &Offering) -> Vec<String> {
        offering
            .unavailable()
            .then(|| format!("{} is unavailable in the selected locations", offering.sku))
            .into_iter()
            .chain(self.hardware(offering.vcpus.map(u64::from), offering.memory_bytes, offering.gpus))
            .collect()
    }

    fn hardware(&self, cpus: Option<u64>, memory: Option<u64>, gpus: Option<u32>) -> impl Iterator<Item = String> {
        [
            cpus.filter(|&count| self.cpus > u128::from(count)).map(|count| format!("{} requested CPUs exceed {count} CPUs", self.cpus)),
            gpus.filter(|&count| self.gpus > u128::from(count)).map(|count| format!("{} requested GPUs exceed {count} GPUs", self.gpus)),
            memory.filter(|&bytes| self.memory_bytes > u128::from(bytes)).map(|bytes| format!("{} requested bytes exceed {bytes} bytes", self.memory_bytes)),
        ]
        .into_iter()
        .flatten()
    }
}

impl Machine {
    const fn quote(&self, declared: Option<&Server>) -> bool { self.server.is_none() && !matches!(declared, Some(Server::Existing { .. })) }

    fn hardware(&self) -> (Option<u64>, Option<u64>, Option<u32>) {
        let server = self.server.as_ref().map(|server| &server.hardware);
        let offering = self.observed.as_ref();
        let gpus = server.and_then(|hardware| hardware.gpus).or_else(|| offering?.gpus);
        let (cpus, memory) = self.host.as_ref().map_or_else(
            || (server.and_then(|hardware| hardware.vcpus).or_else(|| offering?.vcpus).map(u64::from), server.and_then(|hardware| hardware.memory_bytes).or_else(|| offering?.memory_bytes)),
            |host| {
                let (cpus, memory) = host.capacity();
                (Some(cpus), Some(memory))
            },
        );
        (cpus, memory, gpus)
    }

    fn limits(&self, reserved: Demand, declared: &zirbana_document::Machine) -> Limits {
        let eligible = self.observed.as_ref().is_none_or(|observed| !observed.unavailable());
        let available = self.host.is_some()
            || self.server.is_some()
            || match (&declared.capacity, &declared.server) {
                (Capacity::Ssh(_), _) | (_, Some(Server::Existing { .. })) => false,
                (_, Some(Server::Droplet { .. })) => self.provision.is_some() && eligible,
                (_, None) => eligible,
            };
        let (cpus, memory, gpus) = self.hardware();
        let cpus = cpus.map(|count| u32::try_from(u128::from(count).saturating_sub(reserved.cpus)).unwrap_or(u32::MAX));
        let memory_bytes = memory.and_then(|bytes| u64::try_from(u128::from(bytes).saturating_sub(reserved.memory_bytes)).ok());
        Limits { available, cpus, memory_bytes, gpus, incompatible: BTreeSet::new() }
    }

    fn architectures(&self) -> &[Arch] {
        self.host
            .as_ref()
            .map(|host| core::slice::from_ref(&host.architecture))
            .or_else(|| self.server.as_ref().map(|server| server.hardware.architectures.as_slice()).filter(|arches| !arches.is_empty()))
            .or_else(|| self.observed.as_ref().map(|offering| offering.architectures.as_slice()))
            .unwrap_or_default()
    }

    fn account(&mut self, demand: Demand, declared: Option<&Server>, totals: &BTreeMap<String, BTreeMap<String, QuotaDemand>>) {
        self.requested = demand;
        let quote = self.quote(declared);
        let (cpus, memory, gpus) = self.hardware();
        let live = self.host.is_some();
        self.constraints.extend(match (quote, live, &self.observed) {
            (true, false, Some(offering)) => demand.constraints(offering),
            _ => demand.hardware(cpus, memory, gpus).collect(),
        });
        let unknown = [(demand.cpus, cpus.is_none(), "CPUs"), (demand.memory_bytes, memory.is_none(), "bytes"), (demand.gpus, gpus.is_none(), "GPUs")];
        let unknown = unknown.into_iter().filter(|(requested, missing, _)| *requested > 0 && *missing).map(|(requested, _, unit)| format!("{requested} {unit} requested, capacity unknown"));
        match (quote, self.observed.as_mut()) {
            (true, Some(offering)) => offering.unresolved.extend(unknown),
            _ => self.constraints.extend(unknown),
        }
        let Some(observed) = self.observed.as_mut() else { return };
        if quote && !observed.unavailable() {
            self.constraints.extend(
                observed
                    .quotas
                    .iter()
                    .filter_map(|quota| {
                        let QuotaDemand { required, remaining } = totals.get(&quota.scope)?.get(&quota.name)?;
                        (*required > u128::from(*remaining)).then(|| format!("{} in {} needs {required} across the environment, {remaining} remaining", quota.name, quota.scope))
                    })
                    .unique(),
            );
            if !observed.places.iter().any(|place| matches!(place.availability, Availability::Offered | Availability::Listed)) {
                observed.unresolved.push(format!("{} has no confirmed location", observed.sku));
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Inventory {
    pub(crate) async fn assign(&mut self, placement: &mut Placement, document: &Document, environment: &Environment, apps: &BTreeMap<&Name, String>, deadline: Option<Instant>) {
        let declarations = environment.machines.iter().map(|machine| (machine.id.name(), machine)).collect::<BTreeMap<_, _>>();
        let server = |name: &Name| declarations.get(name)?.server.as_ref();
        let endpoints = self.machines.iter().filter_map(|(name, machine)| Some((name, machine.host.as_ref()?))).flat_map(|(name, host)| {
            let daemon = match &host.docker {
                super::ssh::Docker::Available { id: Some(id), .. } => Some(id),
                _ => None,
            };
            [("Linux boot", host.boot_id.as_ref()), ("Docker engine", daemon)].into_iter().filter_map(move |(kind, value)| Some(((kind, value?), [name])))
        });
        let groups = zirbana_document::grouped::<_, _, Vec<_>>(endpoints);
        let overlaps = groups.into_iter().filter(|(_, names)| names.len() > 1).map(|((kind, _), names)| (names, [kind]));
        self.failures.extend(
            zirbana_document::grouped::<_, _, BTreeSet<_>>(overlaps)
                .into_iter()
                .map(|(names, kinds)| format!("Machines {} share the same {}", names.iter().format(", "), kinds.iter().format(" and "))),
        );
        let fixed = &placement.resources;
        let daemons = fixed.daemons.iter().map(|daemon| {
            let limits = daemon.limits;
            (daemon.on.name(), Demand { daemons: 1, ..Demand::requested(1, limits.cpus, limits.memory, None) })
        });
        let services = fixed.instances.iter().filter_map(|instance| {
            let Hosting::Machine { on, .. } = &instance.placed.form else { return None };
            Some((on.name(), Demand { services: 1, ..Demand::requested(1, None, None, None) }))
        });
        let containers = fixed.containers.iter().map(|unit| (unit.on.name(), Demand { containers: 1, ..Demand::requested(1, None, None, None) }));
        let reserved = daemons.chain(services).chain(containers).into_grouping_map().sum();
        let compatible = |arches: &[Arch], image: &str| self.platforms.get(image).filter(|_| !arches.is_empty()).map(|platforms| arches.iter().any(|arch| platforms.contains(arch)));
        let running = placement.processes.iter().map(|run| run.process.app.name()).collect::<BTreeSet<_>>();
        let mut local = BTreeMap::<_, BTreeSet<_>>::new();
        for app in document.apps.iter().filter(|app| running.contains(app.id.name())) {
            for (_, _, binding) in bindings(app, &fixed.instances) {
                match binding.map(|need| &need.instance.placed.form) {
                    Ok(Hosting::Machine { on, .. }) => {
                        local.entry(app.id.name()).or_default().insert(on.name());
                    }
                    Ok(Hosting::Vendor(_)) => {}
                    Err(error) => self.failures.push(error.to_string()),
                }
            }
        }
        let limits = declarations
            .iter()
            .filter_map(|(&name, declared)| {
                let machine = self.machines.get(name)?;
                let mut limits = machine.limits(reserved.get(name).copied().unwrap_or_default(), declared);
                limits.incompatible = apps.iter().filter(|(_, image)| compatible(machine.architectures(), image) == Some(false)).map(|(&app, _)| app.clone()).collect();
                limits.incompatible.extend(local.iter().filter(|(_, machines)| machines.iter().any(|&needed| needed != name)).map(|(&app, _)| app.clone()));
                Some((name.clone(), limits))
            })
            .collect::<BTreeMap<_, _>>();
        if !limits.is_empty() && !placement.processes.is_empty() {
            let result = async {
                let schedule = Schedule::new(&placement.processes, environment, &limits).map_err(|error| error.to_string())?;
                tokio::task::spawn_blocking(move || schedule.solve(deadline.map(|end| end.saturating_duration_since(tokio::time::Instant::now().into_std()))))
                    .await
                    .map_err(|error| error.to_string())?
                    .map_err(|error| error.to_string())
            }
            .await;
            match result {
                Ok(assigned) => placement.processes.iter_mut().zip(assigned).for_each(|(process, on)| process.on = on),
                Err(error) => self.unscheduled = Some(error),
            }
        }
        let scheduled = match self.unscheduled {
            Some(_) => &[][..],
            None => placement.processes.as_slice(),
        };
        for process in scheduled {
            let app = process.process.app.name();
            for (machine, _) in &process.on {
                self.failures.extend(
                    local.get(app).into_iter().flatten().filter(|&&needed| machine.name() != needed).map(|needed| format!("{} on {machine} needs the Docker network on {needed}", process.process)),
                );
            }
        }
        let processes = scheduled
            .iter()
            .flat_map(|process| {
                process.on.iter().map(move |(machine, copies)| {
                    let replicas = copies.get() as u128;
                    (machine.name(), Demand { replicas, ..Demand::requested(replicas, process.cpus, process.memory, process.gpus) })
                })
            })
            .into_grouping_map()
            .sum();
        let images = fixed.containers.iter().map(|container| (container.on.name(), container.image.whole()));
        let applications = scheduled.iter().flat_map(|process| {
            let image = apps.get(process.process.app.name());
            process.on.iter().filter_map(move |(machine, _)| Some((machine.name(), image?.clone())))
        });
        for (name, image) in images.chain(applications).unique() {
            let Some(machine) = self.machines.get_mut(name) else { continue };
            let arches = machine.architectures();
            match compatible(arches, &image) {
                Some(false) => machine.constraints.push(format!("image {image} has no Linux build for {}", arches.iter().format("/"))),
                None if arches.is_empty() && self.platforms.contains_key(&image) => machine.constraints.push(format!("machine architecture unknown for {image}")),
                _ => {}
            }
        }
        let prospective = self
            .machines
            .iter()
            .filter(|(name, machine)| machine.quote(server(name)))
            .flat_map(|(_, machine)| &machine.observed)
            .filter(|offering| !offering.unavailable())
            .flat_map(|offering| &offering.quotas);
        let mut totals = BTreeMap::<String, BTreeMap<String, QuotaDemand>>::new();
        for quota in prospective {
            let remaining = quota.limit.saturating_sub(quota.used);
            let aggregate = totals.entry(quota.scope.clone()).or_default().entry(quota.name.clone()).or_insert(QuotaDemand { required: 0, remaining });
            aggregate.required += u128::from(quota.required);
            aggregate.remaining = aggregate.remaining.min(remaining);
        }
        for (id, machine) in &mut self.machines {
            let aggregate = reserved.get(id).copied().unwrap_or_default() + processes.get(id).copied().unwrap_or_default();
            machine.account(aggregate, server(id), &totals);
        }
    }
}
