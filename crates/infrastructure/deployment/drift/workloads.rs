use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, HostConfig};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana::container::{Lifetime, Run};
use zirbana::errors::Site;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Id, Segment};
use zirbana::volume::MountPath;
use zirbana::{names::Name, reference::Kind};
use zirbana_docker::Project;
use zirbana_docker::containers::name_of;
use zirbana_placement::placement::{Intent, Placement};
use zirbana_placement::{catalog::ServiceEngine, services::ServicePlacement};
use zirbana_postgres::installation::POOLER;

use super::{Difference, Field, Reading, resources::known};
use crate::DeploymentError;
use crate::application::container::process_name;
use crate::inventory::Reached;
use crate::plan::Planner;
use crate::record;
use crate::state::{CONTAINERS, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default)]
struct Profile {
    memory: Option<Size>,
    cpus: Option<Cpus>,
}

#[derive(Default)]
struct Unit<'plan> {
    declared: Option<Profile>,
    command: Option<Value>,
    mounts: Option<&'plan BTreeMap<MountPath, Id<{ Kind::Volume }>>>,
    running: Option<bool>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn read(planner: &Planner<'_>, intent: &Intent, placement: Option<&Placement>, machines: &BTreeMap<Name, Reached>, state: &Snapshot) -> Vec<Result<Option<Difference>, DeploymentError>> {
    let project = &planner.operator.project;
    let sources = planner.operator.document.apps.iter().map(|app| (&app.id, &app.source)).collect::<BTreeMap<_, _>>();
    let source = |id: &Id<{ Kind::App }>| sources.get(id).copied();
    let declared = placement.into_iter().flat_map(move |placement| {
        let containers = placement.resources.containers.iter().filter(|container| container.run == Run::Continuous && matches!(container.lifetime, Lifetime::Stable));
        let containers = containers.map(move |container| {
            let key = ((&container.id).into(), container.on.name().clone(), project.container_name(container.id.name()));
            (key, Unit {
                declared: Some(Profile { memory: container.memory, cpus: container.cpus }),
                command: container.command.as_ref().map(|command| json!(command)),
                mounts: Some(&container.mounts),
                running: Some(true),
            })
        });
        let processes = placement.processes.iter().filter(|run| !run.trigger.is_task()).flat_map(move |run| {
            let command = source(&run.process.app).and_then(|source| run.command(source).ok().flatten()).map(|command| json!(command));
            run.on.iter().flat_map(move |(on, &copies)| {
                let command = command.clone();
                (1..=copies.get()).map(move |number| {
                    let key = ((&run.process).into(), on.name().clone(), process_name(project, run.process.app.name(), &run.process.process, NonZero::new(number)));
                    (key, Unit { declared: Some(Profile { memory: run.memory, cpus: run.cpus }), command: command.clone(), mounts: Some(&run.mounts), running: Some(true) })
                })
            })
        });
        let instances = placement.resources.instances.iter().flat_map(move |instance| {
            let pooler = (instance.placed.engine() == Some(ServiceEngine::Postgres)).then_some(Some(POOLER));
            core::iter::once(None).chain(pooler).filter_map(move |role| {
                let name = crate::ownership::unit(project, instance.name(), role).ok()?;
                let key = (instance.address().child(Segment::Runtime), instance.placed.machine()?.name().clone(), name);
                Some((key, Unit { declared: role.is_none().then_some(Profile { memory: instance.memory, cpus: instance.cpus }), running: Some(true), ..Unit::default() }))
            })
        });
        containers.chain(processes).chain(instances)
    });
    let unresolved = |address: &Address| {
        placement.map_or_else(
            || {
                intent.processes.iter().any(|run| Address::from(&run.process) == *address && !run.trigger.is_task())
                    || intent.resources.containers.iter().any(|container| Address::from(&container.id) == *address)
                    || intent.resources.instances.iter().any(|instance| instance.address().contains(address))
            },
            |placement| placement.refused.keys().any(|blocked| blocked.contains(address)),
        )
    };
    let recorded = state.records.iter().filter_map(|(address, record)| Some((address, record.outputs()?.values.get(CONTAINERS)?.as_object()?)));
    let recorded = recorded.flat_map(|(address, hosts)| hosts.iter().filter_map(move |(on, names)| Some((address, on.parse::<Name>().ok()?, names.as_object()?))));
    let recorded = recorded.flat_map(|(address, machine, names)| {
        let running = (!unresolved(address)).then_some(false);
        names.keys().map(move |name| ((address.clone(), machine.clone(), name.clone()), Unit { running, ..Unit::default() }))
    });
    let mut units = recorded.collect::<BTreeMap<_, _>>();
    units.extend(declared);
    units
        .into_iter()
        .map(|((address, machine, name), unit)| {
            let observed = machines.get(&machine).and_then(|machine| machine.engine.as_ref()).map(|(_, _, observed)| observed);
            match observed {
                Some(observed) => {
                    let held = observed.containers.iter().find(|found| name_of(found) == Some(name.as_str()));
                    unit.compare(project, state, &address, &machine, &name, held).map_err(|error| error.at(address))
                }
                None if state.record(&address).is_some_and(|record| record.standing.is_some()) => Err(crate::storage::refused(&address, format!("could not read {name} on {machine}"))),
                None => Ok(None),
            }
        })
        .chain(volumes(state, machines))
        .collect()
}

impl Unit<'_> {
    fn compare(self, project: &Project, state: &Snapshot, owner: &Address, machine: &Name, name: &str, held: Option<&ContainerInspectResponse>) -> Result<Option<Difference>, DeploymentError> {
        let Self { declared, command, mounts, running } = self;
        let request = state.record(owner).and_then(|record| record.standing.as_ref());
        let expected = state.container_id(owner, machine, name);
        let remembered = expected.and(request).map(|request| &request.work);
        let id = Field::compared("Id", [Reading::Unknown, known(expected), held.map_or(Reading::Absent, |held| known(held.id.as_deref()))]);
        let observed = held.map_or(Reading::Absent, |held| known(held.state.as_ref().and_then(|status| status.running)));
        let running = Field::compared("State.Running", [known(running), known(expected.map(|_| true)), observed]);
        let subject = Some(format!("machine:{machine}/{name}"));
        let Some(inspected) = held else {
            return Ok(Difference::of(owner.clone(), subject, id.into_iter().chain(running)));
        };
        let incomplete = || crate::storage::refused(owner, format!("Docker returned incomplete details for {name} on {machine}"));
        let actual = inspected.host_config.as_ref().ok_or_else(incomplete)?;
        let pooler = match owner.segments() {
            [Segment::Instance(instance), Segment::Runtime] => crate::ownership::unit(project, instance, Some(POOLER)).is_ok_and(|pooler| pooler == name),
            _ => false,
        };
        let recorded = remembered.filter(|_| !pooler).map(serde_path_to_error::deserialize::<_, Profile>).transpose()?;
        let docker_limits = |Profile { memory, cpus }| crate::containers::limits(HostConfig::default(), memory, cpus, &Site::from(owner.clone()));
        let (declared, recorded) = (declared.map(docker_limits).transpose()?, recorded.map(docker_limits).transpose()?);
        let limit = |field: fn(&HostConfig) -> Option<i64>| {
            let read = |host: Option<&HostConfig>, infer: bool| {
                host.filter(|host| !infer || field(host).is_some()).map_or(Reading::Unknown, |host| field(host).filter(|&amount| amount > 0).map(Value::from).into())
            };
            let infer = owner.kind() == Kind::Runtime;
            [read(declared.as_ref(), infer), read(recorded.as_ref(), infer), read(Some(actual), false)]
        };
        let limits = [Field::compared("HostConfig.Memory", limit(|host| host.memory)), Field::compared("HostConfig.NanoCpus", limit(|host| host.nano_cpus))];
        let command = match owner.kind() {
            Kind::Container | Kind::Process => {
                let (field, key, live) = match owner.kind() {
                    Kind::Process => ("Config.Entrypoint", "entry", inspected.config.as_ref().map(|config| config.entrypoint.as_ref())),
                    _ => ("Config.Cmd", "command", inspected.config.as_ref().map(|config| config.cmd.as_ref())),
                };
                let reading = live.map_or(Reading::Unknown, |setting| setting.map(|words| json!(words)).into());
                Field::compared(field, [known(command), known(remembered.and_then(|work| work.get(key))), reading])
            }
            _ => None,
        };
        let mounted = match owner.kind() {
            Kind::Container | Kind::Process => mount_changes(project, state, owner, (machine, name), remembered, inspected, mounts)?,
            _ => Vec::new(),
        };
        Ok(Difference::of(owner.clone(), subject, id.into_iter().chain(running).chain(limits.into_iter().flatten()).chain(command).chain(mounted)))
    }
}

fn mount_changes(
    project: &Project,
    state: &Snapshot,
    owner: &Address,
    (machine, name): (&Name, &str),
    remembered: Option<&Value>,
    observed: &ContainerInspectResponse,
    declared: Option<&BTreeMap<MountPath, Id<{ Kind::Volume }>>>,
) -> Result<Vec<Field>, DeploymentError> {
    let number = (owner.kind() == Kind::Process).then(|| name.rsplit_once('.')?.1.parse::<NonZero<usize>>().ok()).flatten();
    let image_paths = observed.config.as_ref().and_then(|config| config.volumes.as_ref());
    let retained = state
        .volumes
        .of(owner)
        .filter(|(point, _)| point.replica.machine.as_ref() == Some(machine) && point.replica.number == number)
        .filter(|(point, _)| image_paths.is_some_and(|paths| paths.contains(&point.path)))
        .map(|(point, volume)| (point.path.as_str(), volume.volume.clone()))
        .collect::<BTreeMap<_, _>>();
    let named =
        |paths: &BTreeMap<MountPath, Id<{ Kind::Volume }>>| paths.iter().map(|(path, id)| (path.as_ref().to_owned(), crate::volumes::name(project, &state.volumes, id))).collect::<BTreeMap<_, _>>();
    let recorded = remembered.and_then(|work| work.get("mounts")).map(serde_path_to_error::deserialize::<_, BTreeMap<MountPath, Id<{ Kind::Volume }>>>).transpose()?;
    let declared = declared.map(named);
    let recorded = recorded.as_ref().map(named);
    let actual = observed.mounts.as_ref().map(|mounts| {
        mounts
            .iter()
            .filter_map(|mount| {
                let source = mount.name.as_deref().or(mount.source.as_deref()).filter(|source| !source.is_empty()).or(mount.typ.as_deref());
                Some((mount.destination.as_deref()?, source?))
            })
            .collect::<BTreeMap<_, _>>()
    });
    let temporary = observed.host_config.as_ref().and_then(|host| host.tmpfs.as_ref());
    let paths = declared
        .iter()
        .chain(&recorded)
        .flat_map(BTreeMap::keys)
        .map(String::as_str)
        .chain(retained.keys().copied())
        .chain(actual.iter().flat_map(BTreeMap::keys).copied())
        .chain(temporary.into_iter().flat_map(|mounts| mounts.keys().map(String::as_str)))
        .unique();
    let stated = |mounts: Option<&BTreeMap<String, String>>, path: &str| mounts.and_then(|mounts| mounts.get(path)).or_else(|| retained.get(path)).cloned().map(Value::from).into();
    Ok(paths
        .filter_map(|path| {
            let mounted = actual.as_ref().and_then(|mounts| mounts.get(path).copied()).or_else(|| temporary.filter(|mounts| mounts.contains_key(path)).map(|_| "tmpfs"));
            let reading = mounted.map_or_else(|| actual.as_ref().map_or(Reading::Unknown, |_| Reading::Absent), |source| Value::from(source).into());
            Field::compared(format!("Mounts.{path}"), [
                declared.as_ref().map_or(Reading::Unknown, |mounts| stated(Some(mounts), path)),
                remembered.map_or(Reading::Unknown, |_| stated(recorded.as_ref(), path)),
                reading,
            ])
        })
        .collect())
}

fn volumes<'plan>(state: &'plan Snapshot, machines: &'plan BTreeMap<Name, Reached>) -> impl Iterator<Item = Result<Option<Difference>, DeploymentError>> {
    state.volumes.0.iter().filter_map(|(point, held)| {
        let machine = point.replica.machine.as_ref()?;
        let Some((_, _, seen)) = machines.get(machine).and_then(|machine| machine.engine.as_ref()) else {
            return Some(Err(crate::storage::refused(&point.replica.owner, format!("could not read volume {} on {machine}", held.volume))));
        };
        let actual = seen.volumes.iter().find(|volume| volume.name == held.volume);
        let observed = match (actual, seen.volumes_complete) {
            (Some(found), _) => json!(found.name).into(),
            (None, true) => Reading::Absent,
            (None, false) => return Some(Err(crate::storage::refused(&point.replica.owner, format!("could not read volume {} on {machine}", held.volume)))),
        };
        let presence = Field::compared("volume", [Reading::Unknown, json!(held.volume).into(), observed]);
        let created = Field::compared("createdAt", [Reading::Unknown, known(held.created), known(actual.and_then(record::created))]);
        Some(Ok(Difference::of(point.replica.owner.clone(), Some(point.to_string()), presence.into_iter().chain(created))))
    })
}
