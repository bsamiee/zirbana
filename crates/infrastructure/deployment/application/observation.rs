use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use bollard::models::{ContainerCreateBody, HostConfig, MountPoint};
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::container::{Lifetime, Run};
use zirbana::errors::Site;
use zirbana::file::MountPath;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana_docker::Project;
use zirbana_docker::containers::{Container, succession::Order};
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_kubernetes::versions::Rollout;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::resources;
use zirbana_placement::services::ServicePlacement;
use zirbana_provisioning::graph::{DataEffect, Interruption};

use super::container::process_name;
use super::workloads;
use crate::DeploymentError;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::clusters::namespaces::Contents;
use crate::containers::{limits, volumes};
use crate::errors::refused;
use crate::host::ownership::{Component, ServiceRole};
use crate::machines::hosts::{Reached, unit};
use crate::state::Snapshot;
use crate::state::replicas;
use crate::state::volumes::VolumeSource;
use crate::state::work::{self, Work};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTAINERS]

pub(crate) struct Expected<'plan> {
    pub owner: Address,
    pub machine: &'plan Name,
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
            Work::Process(work::workloads::Process { entry, memory, cpus, mounts, .. }) => Self { memory: *memory, cpus: *cpus, command: entry.clone(), mounts: Some(mounts) },
            Work::Container(work::workloads::Container { command, memory, cpus, mounts, .. }) => Self { memory: *memory, cpus: *cpus, command: command.clone(), mounts: Some(mounts) },
            Work::Server(work::servers::Server { memory, cpus, .. }) => Self { memory: *memory, cpus: *cpus, ..Self::default() },
            _ => Self::default(),
        }
    }
}

impl<'plan> Settings<'plan> {
    fn of(apps: &[App], run: &'plan resources::Run) -> Self {
        let source = apps.iter().find(|app| app.id == run.process.app).map(|app| &app.source);
        Self { memory: run.memory, cpus: run.cpus, command: source.and_then(|source| run.command(source).ok().flatten()), mounts: Some(&run.mounts) }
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
    pub project: &'plan Project,
    pub apps: &'plan [App],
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
            let names = unit(self.project, container).into_iter().chain([container.id.as_str()]);
            names.map(move |name| ((machine, name), container))
        });
        let running = running.collect::<BTreeMap<_, _>>();
        let mut members = self.members().into_iter().map(|((owner, machine, name), member)| (owner, (machine, name, member))).into_group_map();
        members.extend(self.state.replicas.iter().filter(|(_, replicas)| replicas.desired.copies > 0 && replicas.serving().next().is_none()).map(|(owner, _)| (owner.clone(), Vec::new())));
        let observations = members.into_iter().filter(|(owner, _)| !self.expires(owner)).map(|(owner, members)| {
            let read = |(machine, name, member): &(&Name, String, Member<'_>)| match self.machines.get(*machine).and_then(Reached::containers) {
                Some(_) => Some(self.compare(&owner, (machine, name), member, running.get(&(*machine, name.as_str())).copied())),
                None if is_silent(machine) => None,
                None => Some(Ok(Comparison { fields: Vec::new(), is_present: false, differs: BTreeSet::from(["Id".to_owned()]) })),
            };
            let answers = members.iter().map(|member| (member, read(member))).collect_vec();
            let unread = answers.iter().filter_map(|((machine, name, _), answer)| match answer {
                None => Some(format!("could not read {name} on {machine}")),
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
            let fields = fields.map(|((machine, name, _), comparison)| (Some(format!("machine:{machine}/{name}")), comparison.fields.clone())).collect();
            let effects = self.stops(&owner, &running).then_some((Interruption::Service, DataEffect::Retained));
            (owner, ResourceObservation { state, effects, fields, .. })
        });
        observations.chain(self.versions()).collect()
    }

    // --- [CLUSTERS]

    fn versions(&self) -> impl Iterator<Item = (Address, ResourceObservation)> {
        self.state.replicas.iter().filter_map(|(owner, replicas)| {
            let serving = replicas.serving().filter_map(|(name, member)| Some((name, member, Address::from(member.on.try_as_cluster_ref()?)))).collect_vec();
            let is_placed = !serving.is_empty() && serving.len() == replicas.serving().count();
            let compared = serving.iter().map(|(name, member, cluster)| {
                let found = self.clusters.get(cluster).ok_or_else(|| format!("could not read {name} in {cluster}"))?;
                Ok(((*name, *member, cluster), found.programs.iter().find(|rollout| rollout.version.name() == name.as_str())))
            });
            let compared = compared.collect::<Result<Vec<_>, String>>();
            let state = match &compared {
                _ if workloads::recorded(self.state, owner) => ObservedState::Current,
                Err(reason) => ObservedState::Unread(reason.clone()),
                Ok(compared) if compared.iter().all(|(_, found)| found.is_none()) => ObservedState::Absent,
                Ok(compared) => {
                    let differs = |((_, member, _), found): &((&String, &replicas::Member, &Address), Option<&Rollout>)| {
                        found.is_none_or(|rollout| usize::try_from(rollout.copies) != Ok(member.copies.wanted()))
                    };
                    let is_short = compared.iter().any(differs) || compared.iter().map(|((_, member, _), _)| member.copies.ready()).sum::<usize>() < replicas.desired.copies;
                    ObservedState::from(is_short.then(|| "replicas".to_owned()).into_iter().collect::<BTreeSet<_>>())
                }
            };
            let fields = compared.into_iter().flatten().map(|((name, member, cluster), found)| {
                let present = Field::compared("version", [Reading::Unknown, json!(true).into(), found.map(|_| json!(true)).into()]);
                let desired = if serving.len() == 1 { json!(replicas.desired.copies).into() } else { Reading::Unknown };
                let copies = Field::compared("copies", [desired, json!(member.copies.wanted()).into(), Reading::known(found.map(|rollout| rollout.copies))]);
                let ready = Field::compared("ready", [Reading::Unknown, json!(member.copies.ready()).into(), Reading::known(found.map(|rollout| rollout.available))]);
                let ready = ready.filter(|_| found.is_some_and(|rollout| usize::try_from(rollout.available).is_ok_and(|available| available < member.copies.ready())));
                (Some(format!("{cluster}/{name}")), present.into_iter().chain(copies).chain(ready).collect::<Vec<_>>())
            });
            let fields = fields.filter(|(_, fields)| !fields.is_empty()).collect();
            is_placed.then(|| (owner.clone(), ResourceObservation { fields, ..state.into() }))
        })
    }

    // --- [MEMBERS]

    fn container_id(&self, owner: &Address, machine: &Name, name: &str) -> Option<&'plan str> {
        let containers = self.state.record(owner)?.outputs()?.values.containers()?;
        containers.get(&ComputeTarget::Machine(machine.clone().try_into().ok()?))?.get(name).map(String::as_str)
    }

    fn members(&self) -> BTreeMap<(Address, &'plan Name, String), Member<'plan>> {
        let is_counted = |owner: &Address| self.state.replicas.contains_key(owner);
        let withdrawn = |owner: &Address| (!self.is_unplaced(owner)).then_some(false);
        let recorded = self.recorded().filter(|(owner, ..)| !is_counted(owner));
        let recorded = recorded.map(|(owner, machine, name, id)| ((owner.clone(), machine, name.to_owned()), Member { id: Some(id), declared: None, running: withdrawn(owner) }));
        let declared = self.placement.into_iter().flat_map(|placement| expected(self.project, self.apps, placement)).filter(|expected| !is_counted(&expected.owner));
        let declared = declared.map(|Expected { owner, machine, name, settings }| {
            let id = self.container_id(&owner, machine, &name);
            ((owner, machine, name), Member { id, declared: Some(settings), running: Some(true) })
        });
        let counted = self.state.replicas.iter().flat_map(|(owner, replicas)| {
            let run = self.placement.and_then(|placement| placement.processes.iter().find(|run| Address::from(&run.process) == *owner));
            let settings = run.map(|run| Settings::of(self.apps, run));
            let running = settings.as_ref().map(|_| true).or_else(|| withdrawn(owner));
            replicas.serving().filter_map(move |(name, member)| {
                let id = member.id.as_deref();
                Some(((owner.clone(), member.on.try_as_machine_ref()?.name(), id.unwrap_or(name).to_owned()), Member { id, declared: settings.clone(), running }))
            })
        });
        recorded.chain(declared).chain(counted).collect()
    }

    fn recorded(&self) -> impl Iterator<Item = (&'plan Address, &'plan Name, &'plan str, &'plan str)> {
        let outputs = self.state.records.iter().filter_map(|(owner, record)| Some((owner, record.outputs()?.values.containers()?)));
        let located = outputs.flat_map(|(owner, containers)| containers.iter().filter_map(move |(target, units)| Some((owner, target.try_as_machine_ref()?.name(), units))));
        located.flat_map(|(owner, machine, units)| units.iter().map(move |(name, id)| (owner, machine, name.as_str(), id.as_str())))
    }

    fn is_unplaced(&self, owner: &Address) -> bool {
        let Intent { processes, resources, .. } = self.intent;
        self.placement.map_or_else(
            || {
                processes.iter().any(|run| !run.trigger.is_task() && Address::from(&run.process) == *owner)
                    || resources.containers.iter().any(|container| Address::from(&container.id) == *owner)
                    || resources.instances.iter().any(|instance| instance.address().contains(owner))
            },
            |placement| placement.refused.keys().any(|blocked| blocked.contains(owner)),
        )
    }

    fn expires(&self, owner: &Address) -> bool {
        self.intent.resources.containers.iter().any(|container| matches!(container.lifetime, Lifetime::Expiring { .. }) && Address::from(&container.id) == *owner)
    }

    // --- [INTERRUPTION]

    fn stops(&self, owner: &Address, running: &BTreeMap<(&Name, &str), &Container>) -> bool {
        let Some(placement) = self.placement else { return false };
        let on = |machine: &Name, name: &str| running.get(&(machine, name)).copied().filter(|former| former.is_running());
        let settings = |former: &Container| former.inspection.host_config.clone().unwrap_or_default();
        let stops = |former: &Container, next: HostConfig| Order::between(former, &ContainerCreateBody { host_config: Some(next), ..ContainerCreateBody::default() }) == Some(Order::StopFirst);
        if let Some(run) = placement.processes.iter().find(|run| Address::from(&run.process) == *owner) {
            let ports = run.port.zip(run.published).map(|(port, published)| publish([PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), Some(published))]));
            let next = |host: HostConfig| HostConfig { port_bindings: ports.clone(), device_requests: host.device_requests.filter(|_| run.gpus.is_some()), ..host };
            let mut replaced = expected(self.project, self.apps, placement).filter(|container| container.owner == *owner);
            return replaced.any(|container| on(container.machine, &container.name).is_some_and(|former| stops(former, next(settings(former)))));
        }
        let Some(declared) = placement.resources.containers.iter().find(|container| Address::from(&container.id) == *owner) else { return false };
        let retained = self.state.volumes.mounted_by(owner).filter(|(point, _)| point.replica.machine() == Some(declared.on.name()));
        let retained = retained
            .filter(|(point, _)| declared.mounts.keys().all(|target| target.as_ref() != point.path))
            .map(|(point, volume)| VolumeSource::whole(volume.volume.clone()).mount(point.path.clone()));
        let mounts = volumes::mounts(self.project, &self.state.volumes, &declared.mounts).into_iter().chain(retained).collect_vec();
        let former = declared.names().find_map(|name| on(declared.on.name(), &self.project.container_name(name)));
        former.is_some_and(|former| stops(former, HostConfig { mounts: Some(mounts), ..settings(former) }))
    }

    // --- [COMPARISON]

    fn compare(&self, owner: &Address, (machine, name): (&Name, &str), member: &Member<'_>, container: Option<&Container>) -> Result<Comparison, DeploymentError> {
        let Member { id, declared, running } = member;
        let remembered = id.and_then(|_| self.state.work(owner));
        let identity = Field::compared("Id", [Reading::Unknown, Reading::known(*id), container.map_or(Reading::Absent, |container| Reading::known(Some(&container.id)))]);
        let active = container.map_or(Reading::Absent, |container| Reading::known(Some(container.is_active())));
        let activity = Field::compared("State.Running", [Reading::known(*running), Reading::known(id.map(|_| true)), active]);
        let differs =
            [container.is_none_or(|container| id.is_some_and(|id| container.id != id)).then_some("Id"), container.is_some_and(|container| !container.is_running()).then_some("State.Running")];
        let differs = differs.into_iter().flatten().map(str::to_owned).collect();
        let base = identity.into_iter().chain(activity);
        let Some(container) = container else { return Ok(Comparison { fields: base.collect(), is_present: false, differs }) };
        let incomplete = || refused(owner, format!("Docker returned incomplete details for {name} on {machine}"));
        let actual = container.inspection.host_config.as_ref().ok_or_else(incomplete)?;
        let is_pooler = matches!(Component::read(container.labels()), Some(Component::Service { role: ServiceRole::Pooler, .. }));
        let recorded = remembered.map(|work| if is_pooler { Settings::default() } else { work.into() });
        let limited = |settings: Option<&Settings<'_>>| settings.map(|settings| limits(HostConfig::default(), settings.memory, settings.cpus, &Site::from(owner.clone()))).transpose();
        let hosts = [limited(declared.as_ref())?, limited(recorded.as_ref())?, Some(actual.clone())];
        let limit =
            |field: fn(&HostConfig) -> Option<i64>| hosts.each_ref().map(|host| host.as_ref().map_or(Reading::Unknown, |host| field(host).filter(|&amount| amount > 0).map(Value::from).into()));
        let limits = [Field::compared("HostConfig.Memory", limit(|host| host.memory)), Field::compared("HostConfig.NanoCpus", limit(|host| host.nano_cpus))];
        let configuration = container.inspection.config.as_ref();
        let program = match owner.kind() {
            Kind::Process => Some(("Config.Entrypoint", configuration.map(|configuration| configuration.entrypoint.as_ref()))),
            Kind::Container => Some(("Config.Cmd", configuration.map(|configuration| configuration.cmd.as_ref()))),
            _ => None,
        };
        let program = program.and_then(|(field, live)| {
            let [declared, recorded] = [declared, &recorded].map(|settings| Reading::known(settings.as_ref().and_then(|settings| settings.command.as_ref())));
            Field::compared(field, [declared, recorded, live.map_or(Reading::Unknown, |setting| setting.map(|words| json!(words)).into())])
        });
        let mounts = matches!(owner.kind(), Kind::Process | Kind::Container).then(|| self.mounts(owner, machine, [declared.as_ref(), recorded.as_ref()], container));
        let fields = base.chain(limits.into_iter().flatten()).chain(program).chain(mounts.into_iter().flatten()).collect();
        Ok(Comparison { fields, is_present: true, differs })
    }

    fn mounts(&self, owner: &Address, machine: &Name, settings: [Option<&Settings<'_>>; 2], container: &Container) -> Vec<Field> {
        let number = match Component::read(container.labels()) {
            Some(Component::Process { replica, .. }) => replica,
            Some(Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_)) | None => None,
        };
        let image_paths = container.inspection.config.as_ref().and_then(|configuration| configuration.volumes.as_ref());
        let retained = self.state.volumes.mounted_by(owner).filter(|(point, _)| point.replica.machine() == Some(machine) && point.replica.number == number);
        let retained = retained.filter(|(point, _)| image_paths.is_some_and(|paths| paths.contains(&point.path))).map(|(point, volume)| (point.path.as_str(), volume.volume.clone()));
        let retained = retained.collect::<BTreeMap<_, _>>();
        let named =
            |paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>| paths.iter().map(|(path, id)| (path.as_ref().to_owned(), volumes::source(self.project, &self.state.volumes, id).to_string())).collect();
        let [declared, recorded]: [Option<BTreeMap<String, String>>; 2] = settings.map(|settings| settings.map(|settings| settings.mounts.map_or_default(named)));
        let stated = container.inspection.host_config.iter().flat_map(|host| host.mounts.iter().flatten());
        let folders = stated.filter_map(|mount| Some((mount.target.as_deref()?, mount.volume_options.as_ref()?.subpath.as_ref()?))).collect::<BTreeMap<_, _>>();
        let source = |mount: &MountPoint| {
            let target = mount.destination.clone()?;
            let volume = mount.name.clone().map(|volume| VolumeSource { subpath: folders.get(target.as_str()).copied().cloned(), ..VolumeSource::whole(volume) }.to_string());
            let source = volume.or_else(|| mount.source.clone()).filter(|source| !source.is_empty()).or_else(|| mount.typ.clone());
            Some((target, source?))
        };
        let mounted = container.inspection.mounts.as_ref().map(|mounts| mounts.iter().filter_map(source).collect::<BTreeMap<_, _>>());
        let temporary = container.inspection.host_config.as_ref().and_then(|host| host.tmpfs.as_ref());
        let paths = iter::chain(&declared, &recorded).flat_map(BTreeMap::keys).map(String::as_str).chain(retained.keys().copied());
        let observed = mounted.iter().flat_map(BTreeMap::keys).chain(temporary.into_iter().flat_map(std::collections::HashMap::keys)).map(String::as_str);
        let expected = |mounts: Option<&BTreeMap<String, String>>, path: &str| match mounts {
            Some(mounts) => mounts.get(path).or_else(|| retained.get(path)).cloned().map(Value::from).into(),
            None => Reading::Unknown,
        };
        let fields = paths.chain(observed).unique().filter_map(|path| {
            let live = mounted.as_ref().and_then(|mounts| mounts.get(path).cloned()).or_else(|| temporary.filter(|mounts| mounts.contains_key(path)).map(|_| "tmpfs".to_owned()));
            let live = live.map_or_else(|| mounted.as_ref().map_or(Reading::Unknown, |_| Reading::Absent), |source| Value::from(source).into());
            Field::compared(format!("Mounts.{path}"), [expected(declared.as_ref(), path), expected(recorded.as_ref(), path), live])
        });
        fields.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn expected<'plan>(project: &'plan Project, apps: &'plan [App], placement: &'plan Placement) -> impl Iterator<Item = Expected<'plan>> {
    let containers = placement.resources.containers.iter().filter(|container| container.run == Run::Continuous).map(|container| {
        let settings = Settings { memory: container.memory, cpus: container.cpus, command: container.command.clone(), mounts: Some(&container.mounts) };
        Expected { owner: (&container.id).into(), machine: container.on.name(), name: project.container_name(container.id.name()), settings }
    });
    let processes = placement.processes.iter().filter(|run| !run.trigger.is_task()).flat_map(move |run| {
        let settings = Settings::of(apps, run);
        let copies = run.on.machines().flat_map(|(on, copies)| (1..=copies.get()).filter_map(NonZero::new).map(move |number| (on, number)));
        copies.map(move |(on, number)| {
            let name = process_name(project, run.process.app.name(), &run.process.process, Some(number));
            Expected { owner: (&run.process).into(), machine: on.name(), name, settings: settings.clone() }
        })
    });
    let servers = placement.resources.instances.iter().flat_map(move |instance| {
        let roles = instance.hosting.machines().cartesian_product(instance.hosting.engine().map_or_default(ServiceRole::of));
        roles.map(move |(on, role)| {
            let settings = match role {
                ServiceRole::Server => Settings { memory: instance.memory, cpus: instance.cpus, ..Settings::default() },
                ServiceRole::Pooler | ServiceRole::Router => Settings::default(),
            };
            Expected { owner: instance.address().child(Segment::Runtime), machine: on.name(), name: role.container_name(project, instance.name()), settings }
        })
    });
    containers.chain(processes).chain(servers)
}
