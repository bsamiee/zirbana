use core::net::{IpAddr, SocketAddr};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerInspectResponse, MountType};
use itertools::Itertools;
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, ProcessReference};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Label, Project};
use zirbana_placement::postgres::POOLER;

use super::Selection;
use super::discovery::Runtime;
use super::report::{Asset, Kept, Reason, Removal, Stage};
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::state::Snapshot;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct Desired {
    pub(super) applications: BTreeSet<ProcessReference>,
    pub(super) containers: BTreeSet<Id<{ Kind::Container }>>,
    pub(super) instances: BTreeSet<Name>,
    pub(super) declared: BTreeSet<Address>,
    pub(super) public_domains: BTreeSet<Domain>,
}

pub(super) struct Impact {
    pub(super) remove: Vec<Removal>,
    pub(super) kept: Vec<Kept>,
    pub(super) volumes: BTreeSet<String>,
}

// --- [OBSERVATION] ---------------------------------------------------------------------

pub(super) fn present(view: &Observation, id: &str) -> bool {
    view.containers.iter().any(|container| container.id.as_deref() == Some(id))
        || view.listed.iter().any(|container| container.id.as_deref() == Some(id))
        || view.networks.iter().any(|network| network.id.as_deref() == Some(id))
}

pub(super) fn observed(
    project: &Project,
    runtime: &Runtime,
    desired: &Desired,
    snapshot: &Snapshot,
    (upstreams, protected, retained): (&BTreeSet<SocketAddr>, &BTreeSet<&str>, Option<&BTreeSet<String>>),
    selection: &Selection,
) -> Impact {
    let Runtime { view, upstreams: local, .. } = runtime;
    let previous = snapshot.contents.record.instances.keys().chain(desired.instances.iter()).collect::<BTreeSet<_>>();
    let primary = previous.iter().map(|instance| (project.container_name(instance), *instance)).collect::<BTreeMap<_, _>>();
    let secondary = previous.iter().filter_map(|instance| Some((unit(project, instance, Some(POOLER)).ok()?, *instance))).collect::<BTreeMap<_, _>>();
    let protections = desired.instances.iter().map(|instance| project.container_name(instance)).chain([project.network().name]).collect::<BTreeSet<_>>();
    let replacing = view.replacing(project);
    let (staged, mut kept): (Vec<_>, Vec<_>) = view
        .containers
        .iter()
        .filter_map(|container| {
            let labels = container_labels(container);
            project.owns(labels).then_some(())?;
            let id = container.id.clone()?;
            let asset = Asset { name: container.name.as_deref().unwrap_or(&id).trim_start_matches('/').to_owned(), id };
            let original = labelled(labels, Label::Name);
            let process = labelled(labels, WorkloadLabel::Application);
            let activity = container.state.as_ref().and_then(|state| state.status);
            let obsolete = matches!(selection, Selection::Obsolete { .. });
            let current = |name| obsolete && desired.instances.contains(name);
            let routed = || {
                retained.is_some_and(|ids| ids.contains(&asset.id))
                    || container.network_settings.iter().any(|network| {
                        let direct = network
                            .networks
                            .iter()
                            .flat_map(HashMap::values)
                            .flat_map(|endpoint| endpoint.ip_address.iter().chain(&endpoint.global_ipv6_address))
                            .filter_map(|address| address.parse::<IpAddr>().ok())
                            .any(|ip| local.iter().any(|socket| socket.ip() == ip.to_canonical()));
                        direct
                            || zirbana_docker::containers::ports::bindings(network.ports.as_ref())
                                .any(|(key, address, published)| key.ends_with("/tcp") && address.zip(published).is_some_and(|(ip, port)| upstreams.contains(&SocketAddr::new(ip, port.get()))))
                    })
            };
            let classify = |held, replacement, owner: Option<Address>, stage| match (held, replacement) {
                (true, false) => Err(Reason::Declared),
                _ if owner.as_ref().is_some_and(|owner| snapshot.protection(owner).is_some()) => Err(Reason::Protected),
                _ if obsolete && protected.contains(asset.id.as_str()) => Err(Reason::Recovery),
                _ if routed() => Err(Reason::Ingress),
                _ if activity.is_none() || replacement || obsolete && replacing.contains(asset.name.as_str()) => Err(Reason::Transition),
                _ if container.host_config.as_ref().is_none_or(|configuration| configuration.auto_remove == Some(true)) => Err(Reason::AutoRemove),
                _ => Ok((stage, owner)),
            };
            let outcome = match (process, original) {
                _ if labelled(labels, Label::Session).is_some() => Err(Reason::Session),
                _ if labelled(labels, WorkloadLabel::Ingress).is_some() => match selection {
                    Selection::Obsolete { .. } => Err(Reason::IngressOwner),
                    Selection::Workloads => classify(false, false, None, Stage::Workload).map(|(stage, owner)| (stage, None, owner)),
                },
                (Some(process), Some(original)) => match ProcessReference::from_hostname(process) {
                    Ok(process) => classify(obsolete && desired.applications.contains(&process), obsolete && original != asset.name, Some(Address::from(&process)), Stage::Workload)
                        .map(|(stage, owner)| (stage, None, owner.and_then(|owner| owner.parent()))),
                    Err(_) => Err(Reason::Transition),
                },
                (None, Some(original)) => match original.parse::<Id<{ Kind::Container }>>() {
                    Ok(slot) => {
                        let canonical = project.container_name(slot.name());
                        let (held, stage, instance) = match (primary.get(&canonical).copied(), secondary.get(&canonical).copied()) {
                            (Some(instance), _) if labelled(labels, WorkloadLabel::ServiceEngine).is_some() => (current(instance), Stage::Service, Some(instance)),
                            (_, Some(instance)) => (current(instance), Stage::ServiceFrontend, Some(instance)),
                            _ if labelled(labels, WorkloadLabel::ServiceEngine).is_some() => (false, Stage::Service, None),
                            _ => (obsolete && desired.containers.contains(&slot), Stage::Workload, None),
                        };
                        let owner = instance.map_or_else(|| Address::from(&slot), |name| snapshot.contents.record.address(name));
                        classify(held, obsolete && canonical != asset.name, Some(owner), stage).map(|(stage, owner)| (stage, instance, owner))
                    }
                    Err(_) => Err(Reason::Transition),
                },
                (_, None) => Err(Reason::Transition),
            };
            Some(match outcome {
                Ok((stage, instance, owner)) => Ok((Removal { asset, owner, stage, activity, dependencies: BTreeSet::new() }, instance)),
                Err(reason) => Err(Kept { asset, reason }),
            })
        })
        .partition_result();
    let frontends = staged.iter().filter(|(step, _)| step.stage == Stage::ServiceFrontend).filter_map(|(step, instance)| instance.map(|name| (name, step.asset.id.clone()))).into_group_map();
    let mut remove = staged
        .into_iter()
        .map(|(mut step, instance)| {
            if step.stage == Stage::Service
                && let Some(ids) = instance.and_then(|name| frontends.get(name))
            {
                step.dependencies.extend(ids.iter().cloned());
            }
            step
        })
        .collect::<Vec<_>>();
    let protected_ids = kept.iter().filter(|held| matches!(held.reason, Reason::Protected)).map(|held| held.asset.id.clone()).collect::<BTreeSet<_>>();
    let departing = remove.iter().map(|step| &step.asset.id).collect::<BTreeSet<_>>();
    let networks = view.networks.iter().filter(|network| project.owns(network.labels.as_ref())).filter_map(|network| {
        let id = network.id.clone()?;
        let asset = Asset { name: network.name.clone().unwrap_or_else(|| id.clone()), id };
        let attached = view.network_members.get(&asset.id);
        let reason = match (labelled(network.labels.as_ref(), Label::Session), selection, attached) {
            (Some(_), _, _) => Some(Reason::Session),
            (_, Selection::Obsolete { .. }, _) if protections.contains(&asset.name) => Some(Reason::Declared),
            (_, _, Some(members)) if members.iter().all(|member| departing.contains(member)) => None,
            (_, _, Some(members)) if members.iter().any(|member| protected_ids.contains(member)) => Some(Reason::Protected),
            (_, _, Some(_)) => Some(Reason::Attached),
            (_, _, None) => Some(Reason::Transition),
        };
        Some(match reason {
            Some(reason) => Err(Kept { asset, reason }),
            None => Ok(Removal { asset, owner: None, stage: Stage::Network, activity: None, dependencies: attached.cloned().unwrap_or_default() }),
        })
    });
    let (networks, held): (Vec<_>, Vec<_>) = networks.partition_result();
    remove.extend(networks);
    kept.extend(held);
    remove.sort_unstable_by(|left, right| (left.stage, &left.asset).cmp(&(right.stage, &right.asset)));
    kept.sort_unstable_by(|left, right| left.asset.cmp(&right.asset));
    let claimed = view.volumes.iter().filter(|volume| project.owns(Some(&volume.labels))).map(|volume| volume.name.clone());
    let mounted = view
        .containers
        .iter()
        .filter(|container| project.owns(container_labels(container)))
        .flat_map(|container| container.mounts.iter().flatten())
        .filter(|mount| mount.typ.as_deref().and_then(|kind| kind.parse::<MountType>().ok()) == Some(MountType::VOLUME))
        .filter_map(|mount| mount.name.clone());
    Impact { remove, kept, volumes: claimed.chain(mounted).collect() }
}

fn container_labels(container: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { container.config.as_ref()?.labels.as_ref() }
