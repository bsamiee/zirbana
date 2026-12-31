use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, HostConfig, MountPoint};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::container::{self, Lifetime};
use zirbana::declaration::{Listed, Lookup};
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::containers::{Container, succession::Order};
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::workloads;
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::clusters::namespaces::Contents;
use crate::containers::volumes;
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, process_name};
use crate::machines::hosts::{Engine, unit};
use crate::operator::{Context, Operator};
use crate::state::Snapshot;
use crate::state::volumes::VolumeSource;
use crate::state::work::{self, Work};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTAINERS]

pub(crate) struct Expected<'plan> {
    pub owner: Address,
    pub machine: &'plan Id<{ Kind::Machine }>,
    pub name: String,
    settings: Settings<'plan>,
}

#[derive(Clone, Default)]
struct Settings<'plan> {
    memory: Option<Size>,
    cpus: Option<Cpus>,
    command: Option<NEVec<String>>,
    mounts: Option<&'plan BTreeMap<MountPath, Id<{ Kind::Volume }>>>,
}

impl<'plan> From<&'plan Work> for Settings<'plan> {
    fn from(work: &'plan Work) -> Self {
        match work {
            Work::Process(work::workloads::Process { run: resources::Run { entry, memory, cpus, mounts, .. }, .. }) =>
                Self { memory: *memory, cpus: *cpus, command: entry.clone(), mounts: Some(mounts) },
            Work::Container(work::workloads::Container { declared: container::Container { command, memory, cpus, mounts, .. }, .. }) =>
                Self { memory: *memory, cpus: *cpus, command: command.clone(), mounts: Some(mounts) },
            Work::Server(work::servers::Server { memory, cpus, .. }) => Self { memory: *memory, cpus: *cpus, ..Self::default() },
            _ => Self::default(),
        }
    }
}

struct Member<'plan> {
    id: Option<&'plan str>,
    declared: Option<Settings<'plan>>,
}

struct Comparison {
    fields: Vec<Field>,
    is_present: bool,
    differs: BTreeSet<String>,
}

// --- [WORKLOADS]

pub(crate) struct Workloads<'plan> {
    pub operator: &'plan Operator<'plan>,
    pub intent: &'plan Intent,
    pub placement: Option<&'plan Placement>,
    pub engines: BTreeMap<&'plan Name, &'plan Engine>,
    pub clusters: &'plan BTreeMap<Address, Contents>,
    pub state: &'plan Snapshot,
}

impl<'plan> Workloads<'plan> {
    pub(crate) fn observations(&self, is_silent: impl Fn(&Name) -> bool) -> BTreeMap<Address, ResourceObservation> {
        let running = self.engines.iter().flat_map(|(&machine, &engine)| engine.observed.containers.iter().map(move |container| (machine, container)));
        let running = running.sorted_by_key(|(_, container)| container.is_running()).flat_map(|(machine, container)| {
            let names = unit(&self.operator.project, container).into_iter().chain([container.id.as_str()]);
            names.map(move |name| ((machine, name), container))
        });
        let running = running.collect::<BTreeMap<_, _>>();
        let mut members = self.members().into_iter().map(|((owner, on, name), member)| (owner, (on, name, member))).into_group_map();
        members.extend(self.state.replicas.iter().filter(|(_, replicas)| replicas.desired.copies > 0 && replicas.serving().next().is_none()).map(|(owner, _)| (owner.clone(), Vec::new())));
        let expires = |owner: &Address| self.intent.container(owner).is_some_and(|container| matches!(container.lifetime, Lifetime::Expiring { .. }));
        let observations = members.into_iter().filter(|(owner, _)| !expires(owner)).map(|(owner, members)| {
            let reading = members.iter().map(|(on, name, member)| {
                let unanswered = || format!("could not read {name} on {on}");
                let comparison = match on {
                    ComputeTarget::Cluster(cluster) => self.version(&owner, name, self.clusters.get(&Address::from(cluster)).ok_or_else(unanswered)?),
                    ComputeTarget::Machine(machine) if self.engines.contains_key(machine.name()) => {
                        let container = running.get(&(machine.name(), name.as_str())).copied();
                        self.compare(&owner, (machine.name(), name), member, container).map_err(|error| error.to_string())?
                    }
                    ComputeTarget::Machine(machine) if is_silent(machine.name()) => return Err(unanswered()),
                    ComputeTarget::Machine(_) => Comparison { fields: Vec::new(), is_present: false, differs: BTreeSet::from(["Id".to_owned()]) },
                };
                Ok((on, name, member.declared.is_some(), comparison))
            });
            let (compared, unread): (Vec<_>, Vec<_>) = reading.partition_result();
            let declared = compared.iter().filter(|(.., is_declared, _)| *is_declared).map(|(.., comparison)| comparison).collect_vec();
            let short = self.state.replicas.get(&owner).filter(|replicas| replicas.serving().map(|(_, member)| member.copies.serving()).sum::<usize>() < replicas.desired.copies);
            let differs = declared.iter().flat_map(|comparison| comparison.differs.iter().cloned()).chain(short.map(|_| "replicas".to_owned())).collect::<BTreeSet<_>>();
            let state = match ObservedState::from(differs) {
                _ if workloads::recorded(self.state, &owner) => ObservedState::Current,
                ObservedState::Differs(_) if unread.is_empty() && declared.iter().all(|comparison| !comparison.is_present) => ObservedState::Absent,
                ObservedState::Current if !unread.is_empty() => ObservedState::Unread(unread.join(", ")),
                state => state,
            };
            let fields = compared.into_iter().flat_map(|(on, name, _, comparison)| comparison.fields.into_iter().map(move |field| field.about(format_args!("{}/{name}", Address::from(on)))));
            let effects = self.stops(&owner, &running).then_some((Interruption::Service, DataEffect::Retained));
            (owner, ResourceObservation { state, effects, fields: fields.collect(), .. })
        });
        observations.collect()
    }

    // --- [MEMBERS]

    fn members(&self) -> BTreeMap<(Address, ComputeTarget, String), Member<'plan>> {
        let is_counted = |owner: &Address| self.state.replicas.contains_key(owner);
        let outputs = self.state.records.iter().filter(|(owner, _)| !is_counted(owner)).filter_map(|(owner, record)| Some((owner, record.outputs()?.values.containers()?)));
        let located = outputs.flat_map(|(owner, containers)| containers.iter().filter(|(on, _)| matches!(on, ComputeTarget::Machine(_))).map(move |(on, units)| (owner, on, units)));
        let recorded = located.flat_map(|(owner, on, units)| units.iter().map(move |(name, id)| ((owner.clone(), on.clone(), name.clone()), id.as_str())));
        let recorded = recorded.collect::<BTreeMap<_, _>>();
        let expected = self.placement.into_iter().flat_map(|placement| self.operator.expected(placement)).filter(|expected| !is_counted(&expected.owner));
        let declared = expected.map(|Expected { owner, machine, name, settings }| {
            let key = (owner, ComputeTarget::from(machine.clone()), name);
            let id = recorded.get(&key).copied();
            (key, Member { id, declared: Some(settings) })
        });
        let counted = self.state.replicas.iter().flat_map(|(owner, replicas)| {
            let settings = self.placement.and_then(|placement| placement.run(owner)).map(|run| self.operator.settings(run));
            replicas.serving().map(move |(name, member)| {
                let (id, version) = (member.id.as_deref(), member.on.try_as_cluster_ref().map(|_| Settings::default()));
                ((owner.clone(), member.on.clone(), id.unwrap_or(name).to_owned()), Member { id, declared: version.or_else(|| settings.clone()) })
            })
        });
        let pooled = self.placement.into_iter().flat_map(|placement| &placement.resources.instances).flat_map(|instance| {
            let (owner, name) = (instance.address().child(Segment::Runtime), ServiceRole::Pooler.container_name(&self.operator.project, instance.name()));
            self.state.services.instances.get(instance.name()).into_iter().flat_map(|held| &held.poolers).filter_map(move |(location, pooler)| {
                let member = Member { id: Some(pooler.container.as_deref()?), declared: Some(Settings::default()) };
                Some(((owner.clone(), location.machine()?.clone().into(), name.clone()), member))
            })
        });
        recorded.iter().map(|(key, id)| (key.clone(), Member { id: Some(*id), declared: None })).chain(declared).chain(pooled).chain(counted).collect()
    }

    fn is_unplaced(&self, owner: &Address) -> bool {
        self.placement.map_or_else(
            || {
                self.intent.run(owner).is_some_and(|run| !run.trigger.is_task())
                    || self.intent.container(owner).is_some()
                    || self.intent.resources.instances.iter().any(|instance| instance.address().contains(owner))
            },
            |placement| placement.refused.keys().any(|blocked| blocked.contains(owner)),
        )
    }

    // --- [INTERRUPTION]

    fn stops(&self, owner: &Address, running: &BTreeMap<(&Name, &str), &Container>) -> bool {
        let Some(placement) = self.placement else { return false };
        let on = |machine: &Name, name: &str| running.get(&(machine, name)).copied().filter(|former| former.is_running());
        let settings = |former: &Container| former.inspection.host_config.clone().unwrap_or_default();
        let stops = |former: &Container, next: HostConfig| Order::between(former, &ContainerCreateBody { host_config: Some(next), ..ContainerCreateBody::default() }) == Some(Order::StopFirst);
        if let Some(run) = placement.run(owner) {
            let ports = run.port.zip(run.published).map(|(port, published)| publish([PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), Some(published))]));
            let next = |host: HostConfig| HostConfig { port_bindings: ports.clone(), device_requests: host.device_requests.filter(|_| run.gpus.is_some()), ..host };
            let mut replaced = self.operator.expected(placement).filter(|container| container.owner == *owner);
            return replaced.any(|container| on(container.machine.name(), &container.name).is_some_and(|former| stops(former, next(settings(former)))));
        }
        let Some(declared) = placement.container(owner) else { return false };
        let retained = self.state.volumes.mounted_by(owner).filter(|(point, _)| point.replica.machine() == Some(declared.on.name()));
        let retained = retained
            .filter(|(point, _)| declared.mounts.keys().all(|target| target.as_ref() != point.path))
            .map(|(point, volume)| VolumeSource::whole(volume.volume.clone()).mount(point.path.clone()));
        let mounts = volumes::mounts(&self.operator.project, &self.state.volumes, &declared.mounts).into_iter().chain(retained).collect_vec();
        let former = declared.names().find_map(|name| on(declared.on.name(), &self.operator.project.container_name(name)));
        former.is_some_and(|former| stops(former, HostConfig { mounts: Some(mounts), ..settings(former) }))
    }

    // --- [COMPARISON]

    fn version(&self, owner: &Address, name: &str, contents: &Contents) -> Comparison {
        let found = contents.programs.iter().find(|rollout| rollout.version.name == name);
        let recorded = self.state.replicas.get(owner).and_then(|replicas| Some((replicas, &replicas.members.get(name)?.copies)));
        let (wanted, ready) = recorded.map(|(_, copies)| (copies.wanted, copies.serving())).unzip();
        let desired = recorded.filter(|(replicas, _)| replicas.serving().count() == 1).map(|(replicas, _)| replicas.desired.copies);
        let available = found.map(|rollout| rollout.available).filter(|&available| usize::try_from(available).ok() < ready);
        let fields = [Field::of("version", (), true, found.is_some()), Field::of("copies", desired, wanted, found.map(|rollout| rollout.copies)), Field::of("ready", (), ready, available)];
        let differs = found.is_none_or(|rollout| usize::try_from(rollout.copies).ok() != wanted).then(|| "replicas".to_owned());
        Comparison { fields: fields.into_iter().flatten().collect(), is_present: found.is_some(), differs: differs.into_iter().collect() }
    }

    fn compare(&self, owner: &Address, (machine, name): (&Name, &str), member: &Member<'_>, container: Option<&Container>) -> Result<Comparison, DeploymentError> {
        let Member { id, declared } = member;
        let runs = declared.as_ref().map(|_| true).or_else(|| (!self.is_unplaced(owner)).then_some(false));
        let identity = Field::compared("Id", [Reading::Unknown, Reading::known(*id), container.map_or(Reading::Absent, |container| Reading::known(Some(&container.id)))]);
        let activity = Field::of("State.Running", runs, id.map(|_| true), container.is_some_and(Container::is_active));
        let settings = container.map(|container| {
            let component = Component::read(container.labels());
            let is_pooler = matches!(component, Some(Component::Service { role: ServiceRole::Pooler, .. }));
            let number = if let Some(Component::Process { replica, .. }) = component { replica } else { None };
            let image_paths = container.inspection.config.as_ref().and_then(|configuration| configuration.volumes.as_ref());
            let retained = self.state.volumes.mounted_by(owner).filter(|(point, _)| point.replica.machine() == Some(machine) && point.replica.number == number);
            let retained = retained.filter(|(point, _)| image_paths.is_some_and(|paths| paths.contains(&point.path))).map(|(point, volume)| (point.path.clone(), volume.volume.clone())).collect_vec();
            let recorded = id.and_then(|_| self.state.work(owner)).map(|work| if is_pooler { Settings::default() } else { work.into() });
            let [declared, recorded] = [declared.as_ref(), recorded.as_ref()].map(|settings| settings.map(|settings| self.stated(owner, settings, &retained)));
            let observed = observed(owner, container).ok_or_else(|| refused(owner, format!("Docker returned incomplete details for {name} on {machine}")))?;
            Ok::<_, DeploymentError>(differences(&[declared, recorded, Some(observed)]))
        });
        let differs = [("Id", container.is_none_or(|container| id.is_some_and(|id| container.id != id))), ("State.Running", container.is_some_and(|container| !container.is_running()))];
        Ok(Comparison {
            fields: identity.into_iter().chain(activity).chain(settings.transpose()?.into_iter().flatten()).collect(),
            is_present: container.is_some(),
            differs: differs.into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field.to_owned()).collect(),
        })
    }

    fn stated(&self, owner: &Address, Settings { memory, cpus, command, mounts }: &Settings<'_>, retained: &[(String, String)]) -> BTreeMap<String, Reading> {
        let limits = [memory.map(|Size(bytes)| bytes.get()), cpus.map(|cpus| u64::from(cpus.thousandths().get()) * 1_000_000)];
        let mounted = mounts.iter().copied().flatten().map(|(path, volume)| (path.to_string(), volumes::source(&self.operator.project, &self.state.volumes, volume).to_string()));
        readings(owner, limits, Reading::known(command.as_ref()), retained.iter().cloned().chain(mounted))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXPECTATIONS]

impl Context<'_> {
    fn settings<'plan>(&self, run: &'plan resources::Run<Assignment>) -> Settings<'plan> {
        let command = self.document.apps.find(&run.process.app).and_then(|app| run.command(&app.source).ok().flatten());
        Settings { memory: run.memory, cpus: run.cpus, command, mounts: Some(&run.mounts) }
    }

    pub(crate) fn expected<'plan>(&'plan self, placement: &'plan Placement) -> impl Iterator<Item = Expected<'plan>> {
        let containers = placement.resources.containers.iter().filter(|container| !container.run.is_task()).map(move |container| {
            let settings = Settings { memory: container.memory, cpus: container.cpus, command: container.command.clone(), mounts: Some(&container.mounts) };
            Expected { owner: (&container.id).into(), machine: &container.on, name: self.project.container_name(container.id.name()), settings }
        });
        let processes = placement.processes.iter().filter(|run| !run.trigger.is_task()).flat_map(move |run| {
            let settings = self.settings(run);
            let machines = run.on.running().filter_map(|(on, copies)| Some((on.try_as_machine_ref()?, copies)));
            let copies = machines.flat_map(|(on, copies)| (1..=copies.get()).filter_map(NonZero::new).map(move |number| (on, number)));
            copies.map(move |(on, number)| Expected { owner: run.address(), machine: on, name: process_name(&self.project, &run.process, Some(number)), settings: settings.clone() })
        });
        let servers = placement.resources.instances.iter().flat_map(move |instance| {
            instance.hosting.machines().map(move |on| {
                let settings = Settings { memory: instance.memory, cpus: instance.cpus, ..Settings::default() };
                Expected { owner: instance.address().child(Segment::Runtime), machine: on, name: ServiceRole::Server.container_name(&self.project, instance.name()), settings }
            })
        });
        containers.chain(processes).chain(servers)
    }
}

// --- [READINGS]

fn readings(owner: &Address, limits: [Option<u64>; 2], command: Reading, mounts: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, Reading> {
    let limits = iter::zip(["HostConfig.Memory", "HostConfig.NanoCpus"], limits).map(|(name, amount)| (name.to_owned(), amount.map(Value::from).into()));
    let program = match owner.kind() {
        Kind::Process => Some("Config.Entrypoint"),
        Kind::Container => Some("Config.Cmd"),
        _ => None,
    };
    let mounts = mounts.into_iter().filter(|_| program.is_some()).map(|(path, source)| (format!("Mounts.{path}"), Value::from(source).into()));
    limits.chain(program.map(|name| (name.to_owned(), command))).chain(mounts).collect()
}

fn observed(owner: &Address, container: &Container) -> Option<BTreeMap<String, Reading>> {
    let ContainerInspectResponse { host_config: Some(host), config: Some(configuration), mounts: Some(mounts), .. } = &container.inspection else { return None };
    let folders = host.mounts.iter().flatten().filter_map(|mount| Some((mount.target.as_deref()?, mount.volume_options.as_ref()?.subpath.as_ref()?))).collect::<BTreeMap<_, _>>();
    let source = |mount: &MountPoint| {
        let target = mount.destination.clone()?;
        let volume = mount.name.clone().map(|volume| VolumeSource { subpath: folders.get(target.as_str()).copied().cloned(), ..VolumeSource::whole(volume) }.to_string());
        let source = volume.or_else(|| mount.source.clone()).filter(|source| !source.is_empty()).or_else(|| mount.typ.clone());
        Some((target, source?))
    };
    let temporary = host.tmpfs.iter().flat_map(HashMap::keys).map(|path| (path.clone(), "tmpfs".to_owned()));
    let command = if owner.kind() == Kind::Process { &configuration.entrypoint } else { &configuration.cmd };
    let limits = [host.memory, host.nano_cpus].map(|amount| u64::try_from(amount?).ok().filter(|&amount| amount > 0));
    Some(readings(owner, limits, Reading::present(command.as_ref()), temporary.chain(mounts.iter().filter_map(source))))
}

fn differences(sides: &[Option<BTreeMap<String, Reading>>; 3]) -> Vec<Field> {
    let reading = |side: &Option<BTreeMap<String, Reading>>, name: &str| side.as_ref().map_or(Reading::Unknown, |side| side.get(name).cloned().unwrap_or(Reading::Absent));
    let names = sides.iter().flatten().flat_map(BTreeMap::keys).unique();
    names.filter_map(|name| Field::compared(name, sides.each_ref().map(|side| reading(side, name)))).collect()
}
