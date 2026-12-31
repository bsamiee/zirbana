use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, HostConfig, MountPoint};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::Value;
use zirbana::container::{self, Lifetime, Run};
use zirbana::declaration::Lookup;
use zirbana::errors::Site;
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::containers::{Container, succession::Order};
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources;
use zirbana_placement::services::ServicePlacement;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::workloads;
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::ResourceObservation;
use crate::clusters::namespaces::Contents;
use crate::containers::{limits, volumes};
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole, process_name};
use crate::machines::hosts::{Reached, unit};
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
    running: Option<bool>,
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
    pub machines: &'plan BTreeMap<Name, Reached>,
    pub clusters: &'plan BTreeMap<Address, Contents>,
    pub state: &'plan Snapshot,
}

impl<'plan> Workloads<'plan> {
    pub(crate) fn observations(&self, is_silent: impl Fn(&Name) -> bool) -> BTreeMap<Address, ResourceObservation> {
        let observed = self.machines.iter().filter_map(|(machine, reached)| Some((machine, reached.containers()?)));
        let running = observed.flat_map(|(machine, observed)| observed.containers.iter().map(move |container| (machine, container)));
        let running = running.sorted_by_key(|(_, container)| container.is_running()).flat_map(|(machine, container)| {
            let names = unit(&self.operator.project, container).into_iter().chain([container.id.as_str()]);
            names.map(move |name| ((machine, name), container))
        });
        let running = running.collect::<BTreeMap<_, _>>();
        let mut members = self.members().into_iter().map(|((owner, on, name), member)| (owner, (on, name, member))).into_group_map();
        members.extend(self.state.replicas.iter().filter(|(_, replicas)| replicas.desired.copies > 0 && replicas.serving().next().is_none()).map(|(owner, _)| (owner.clone(), Vec::new())));
        let observations = members.into_iter().filter(|(owner, _)| !self.expires(owner)).map(|(owner, members)| {
            let read = |(on, name, member): &(ComputeTarget, String, Member<'_>)| match on {
                ComputeTarget::Cluster(cluster) => Some(Ok(self.version(&owner, name, self.clusters.get(&Address::from(cluster))?))),
                ComputeTarget::Machine(machine) => match self.machines.get(machine.name()).and_then(Reached::containers) {
                    Some(_) => Some(self.compare(&owner, (machine.name(), name), member, running.get(&(machine.name(), name.as_str())).copied())),
                    None if is_silent(machine.name()) => None,
                    None => Some(Ok(Comparison { fields: Vec::new(), is_present: false, differs: BTreeSet::from(["Id".to_owned()]) })),
                },
            };
            let answers = members.iter().map(|member| (member, read(member))).collect_vec();
            let unread = answers.iter().filter_map(|((on, name, _), answer)| match answer {
                None => Some(format!("could not read {name} on {on}")),
                Some(Err(error)) => Some(Report::new(error).to_string()),
                Some(Ok(_)) => None,
            });
            let unread = unread.collect_vec();
            let compared = answers.iter().filter_map(|(member, answer)| Some((*member, answer.as_ref()?.as_ref().ok()?))).collect_vec();
            let declared = compared.iter().filter(|((.., member), _)| member.declared.is_some()).map(|(_, comparison)| *comparison).collect_vec();
            let short = self.state.replicas.get(&owner).filter(|replicas| replicas.serving().map(|(_, member)| member.copies.ready()).sum::<usize>() < replicas.desired.copies);
            let differs = declared.iter().flat_map(|comparison| comparison.differs.iter().cloned()).chain(short.map(|_| "replicas".to_owned())).collect::<BTreeSet<_>>();
            let state = match ObservedState::from(differs) {
                _ if workloads::recorded(self.state, &owner) => ObservedState::Current,
                ObservedState::Differs(_) if unread.is_empty() && declared.iter().all(|comparison| !comparison.is_present) => ObservedState::Absent,
                ObservedState::Current if !unread.is_empty() => ObservedState::Unread(unread.join(", ")),
                state => state,
            };
            let fields = compared.iter().filter(|(_, comparison)| !comparison.fields.is_empty());
            let fields = fields.map(|((on, name, _), comparison)| (Some(format!("{}/{name}", Address::from(on))), comparison.fields.clone())).collect();
            let effects = self.stops(&owner, &running).then_some((Interruption::Service, DataEffect::Retained));
            (owner, ResourceObservation { state, effects, fields, .. })
        });
        observations.collect()
    }

    // --- [MEMBERS]

    fn container_id(&self, owner: &Address, on: &ComputeTarget, name: &str) -> Option<&'plan str> { self.state.record(owner)?.outputs()?.values.containers()?.get(on)?.get(name).map(String::as_str) }

    fn members(&self) -> BTreeMap<(Address, ComputeTarget, String), Member<'plan>> {
        let is_counted = |owner: &Address| self.state.replicas.contains_key(owner);
        let withdrawn = |owner: &Address| (!self.is_unplaced(owner)).then_some(false);
        let recorded = self.recorded().filter(|(owner, ..)| !is_counted(owner));
        let recorded = recorded.map(|(owner, on, name, id)| ((owner.clone(), on.clone(), name.to_owned()), Member { id: Some(id), declared: None, running: withdrawn(owner) }));
        let declared = self.placement.into_iter().flat_map(|placement| self.operator.expected(placement)).filter(|expected| !is_counted(&expected.owner));
        let declared = declared.map(|Expected { owner, machine, name, settings }| {
            let on = ComputeTarget::from(machine.clone());
            let id = self.container_id(&owner, &on, &name);
            ((owner, on, name), Member { id, declared: Some(settings), running: Some(true) })
        });
        let counted = self.state.replicas.iter().flat_map(|(owner, replicas)| {
            let settings = self.placement.and_then(|placement| placement.run(owner)).map(|run| self.operator.settings(run));
            let running = settings.as_ref().map(|_| true).or_else(|| withdrawn(owner));
            replicas.serving().map(move |(name, member)| {
                let (id, version) = (member.id.as_deref(), member.on.try_as_cluster_ref().map(|_| Settings::default()));
                ((owner.clone(), member.on.clone(), id.unwrap_or(name).to_owned()), Member { id, declared: version.or_else(|| settings.clone()), running })
            })
        });
        recorded.chain(declared).chain(counted).collect()
    }

    fn recorded(&self) -> impl Iterator<Item = (&'plan Address, &'plan ComputeTarget, &'plan str, &'plan str)> {
        let outputs = self.state.records.iter().filter_map(|(owner, record)| Some((owner, record.outputs()?.values.containers()?)));
        let located = outputs.flat_map(|(owner, containers)| containers.iter().filter(|(on, _)| matches!(on, ComputeTarget::Machine(_))).map(move |(on, units)| (owner, on, units)));
        located.flat_map(|(owner, on, units)| units.iter().map(move |(name, id)| (owner, on, name.as_str(), id.as_str())))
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

    fn expires(&self, owner: &Address) -> bool { self.intent.container(owner).is_some_and(|container| matches!(container.lifetime, Lifetime::Expiring { .. })) }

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
        let found = contents.programs.iter().find(|rollout| rollout.version.name() == name);
        let recorded = self.state.replicas.get(owner).and_then(|replicas| Some((replicas, &replicas.members.get(name)?.copies)));
        let (wanted, ready) = recorded.map(|(_, copies)| (copies.wanted(), copies.ready())).unzip();
        let desired = recorded.filter(|(replicas, _)| replicas.serving().count() == 1).map(|(replicas, _)| replicas.desired.copies);
        let available = found.map(|rollout| rollout.available).filter(|&available| usize::try_from(available).ok() < ready);
        let fields = [Field::of("version", (), true, found.is_some()), Field::of("copies", desired, wanted, found.map(|rollout| rollout.copies)), Field::of("ready", (), ready, available)];
        let differs = found.is_none_or(|rollout| usize::try_from(rollout.copies).ok() != wanted).then(|| "replicas".to_owned());
        Comparison { fields: fields.into_iter().flatten().collect(), is_present: found.is_some(), differs: differs.into_iter().collect() }
    }

    fn compare(&self, owner: &Address, (machine, name): (&Name, &str), member: &Member<'_>, container: Option<&Container>) -> Result<Comparison, DeploymentError> {
        let Member { id, declared, running } = member;
        let identity = Field::compared("Id", [Reading::Unknown, Reading::known(*id), container.map_or(Reading::Absent, |container| Reading::known(Some(&container.id)))]);
        let activity = Field::of("State.Running", running, id.map(|_| true), container.is_some_and(Container::is_active));
        let settings = container.map(|container| {
            let component = Component::read(container.labels());
            let is_pooler = matches!(component, Some(Component::Service { role: ServiceRole::Pooler, .. }));
            let number = if let Some(Component::Process { replica, .. }) = component { replica } else { None };
            let image_paths = container.inspection.config.as_ref().and_then(|configuration| configuration.volumes.as_ref());
            let retained = self.state.volumes.mounted_by(owner).filter(|(point, _)| point.replica.machine() == Some(machine) && point.replica.number == number);
            let retained = retained.filter(|(point, _)| image_paths.is_some_and(|paths| paths.contains(&point.path))).map(|(point, volume)| (point.path.clone(), volume.volume.clone())).collect_vec();
            let recorded = id.and_then(|_| self.state.work(owner)).map(|work| if is_pooler { Settings::default() } else { work.into() });
            let [declared, recorded] = [declared.as_ref(), recorded.as_ref()].map(|settings| settings.map(|settings| self.stated(owner, settings, &retained)).transpose());
            let observed = observed(owner, container).ok_or_else(|| refused(owner, format!("Docker returned incomplete details for {name} on {machine}")))?;
            Ok::<_, DeploymentError>(differences(&[declared?, recorded?, Some(observed)]))
        });
        let differs = [("Id", container.is_none_or(|container| id.is_some_and(|id| container.id != id))), ("State.Running", container.is_some_and(|container| !container.is_running()))];
        Ok(Comparison {
            fields: identity.into_iter().chain(activity).chain(settings.transpose()?.into_iter().flatten()).collect(),
            is_present: container.is_some(),
            differs: differs.into_iter().filter(|(_, differs)| *differs).map(|(field, _)| field.to_owned()).collect(),
        })
    }

    fn stated(&self, owner: &Address, Settings { memory, cpus, command, mounts }: &Settings<'_>, retained: &[(String, String)]) -> Result<BTreeMap<String, Reading>, DeploymentError> {
        let host = limits(HostConfig::default(), *memory, *cpus, &Site::from(owner.clone()))?;
        let mounted = mounts.iter().copied().flatten().map(|(path, volume)| (path.to_string(), volumes::source(&self.operator.project, &self.state.volumes, volume).to_string()));
        Ok(readings(owner, &host, Reading::known(command.as_ref()), retained.iter().cloned().chain(mounted)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EXPECTATIONS]

impl Context<'_> {
    fn settings<'plan>(&self, run: &'plan resources::Run<Assignment>) -> Settings<'plan> {
        let command = self.document.apps.find(run.process.app.name()).and_then(|app| run.command(&app.source).ok().flatten());
        Settings { memory: run.memory, cpus: run.cpus, command, mounts: Some(&run.mounts) }
    }

    pub(crate) fn expected<'plan>(&'plan self, placement: &'plan Placement) -> impl Iterator<Item = Expected<'plan>> {
        let containers = placement.resources.containers.iter().filter(|container| container.run == Run::Continuous).map(move |container| {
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
            let roles = instance.hosting.machines().cartesian_product(instance.hosting.engine().map_or_default(ServiceRole::of));
            roles.map(move |(on, role)| {
                let settings = match role {
                    ServiceRole::Server => Settings { memory: instance.memory, cpus: instance.cpus, ..Settings::default() },
                    ServiceRole::Pooler | ServiceRole::Router => Settings::default(),
                };
                Expected { owner: instance.address().child(Segment::Runtime), machine: on, name: role.container_name(&self.project, instance.name()), settings }
            })
        });
        containers.chain(processes).chain(servers)
    }
}

// --- [READINGS]

fn readings(owner: &Address, host: &HostConfig, command: Reading, mounts: impl IntoIterator<Item = (String, String)>) -> BTreeMap<String, Reading> {
    let limits = [("HostConfig.Memory", host.memory), ("HostConfig.NanoCpus", host.nano_cpus)];
    let limits = limits.map(|(name, amount)| (name.to_owned(), amount.filter(|&amount| amount > 0).map(Value::from).into()));
    let program = match owner.kind() {
        Kind::Process => Some("Config.Entrypoint"),
        Kind::Container => Some("Config.Cmd"),
        _ => None,
    };
    let mounts = mounts.into_iter().filter(|_| program.is_some()).map(|(path, source)| (format!("Mounts.{path}"), Value::from(source).into()));
    limits.into_iter().chain(program.map(|name| (name.to_owned(), command))).chain(mounts).collect()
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
    Some(readings(owner, host, command.as_ref().map_or(Reading::Absent, |command| Reading::known(Some(command))), temporary.chain(mounts.iter().filter_map(source))))
}

fn differences(sides: &[Option<BTreeMap<String, Reading>>; 3]) -> Vec<Field> {
    let reading = |side: &Option<BTreeMap<String, Reading>>, name: &str| side.as_ref().map_or(Reading::Unknown, |side| side.get(name).cloned().unwrap_or(Reading::Absent));
    let names = sides.iter().flatten().flat_map(BTreeMap::keys).unique();
    names.filter_map(|name| Field::compared(name, sides.each_ref().map(|side| reading(side, name)))).collect()
}
