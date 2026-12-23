use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, HostConfig, ImageInspect, Mount, MountType, Network,
    NetworkCreateRequest, Volume, VolumeCreateRequest, VolumeListResponse,
};
use bollard::query_parameters::{CreateContainerOptions, InspectImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, WaitContainerOptions};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use validated::Validated;
use zirbana::catalog::Upload;

use crate::archive::Entry;
use crate::container::{Drift, Gate, Wanted};
use crate::endpoint::Docker;
use crate::errors::{DockerError, Held, Holder};
pub use crate::group::ReplacementGroup;
use crate::group::receipts;
use crate::network;
use crate::project::{Label, Project, SessionHome, belongs, labelled, labels, network, owns_scope};
use crate::readiness::{ready_at, wait_ready};
use crate::replacement::{Replacement, renamed, same_owner};
use crate::resources::updated;

mod execution;

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectObservation {
    pub containers: Vec<ContainerInspectResponse>,
    pub images: BTreeMap<String, ImageInspect>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub pending_restart: BTreeSet<String>,
    pub local_session: Option<SessionHome>,
    pub retaining: bool,
    pub retained_containers: BTreeSet<String>,
}

#[derive(Debug, PartialEq)]
pub enum Change {
    CreateNetwork(Box<NetworkCreateRequest>),
    RemoveNetwork { name: String, id: String },
    CreateVolume { name: String, body: Box<VolumeCreateRequest> },
    Create(Box<Wanted>),
    Group(ReplacementGroup),
    Recreate { id: String, wanted: Box<Wanted>, reasons: NEVec<Drift> },
    Start { id: String, wanted: Box<Wanted>, update: Option<Box<ContainerUpdateBody>> },
    Probe { name: String, id: String, gate: Option<Gate> },
    Update { name: String, id: String, body: Box<ContainerUpdateBody> },
    Unchanged { name: String },
    Remove { name: String, id: String },
}

#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    pub prepared: Vec<Change>,
    pub waves: Vec<Vec<Change>>,
    pub cleared: Vec<Change>,
    pub dependencies: Dependencies,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Dependencies {
    pub previous: BTreeMap<String, String>,
    pub ports: BTreeMap<String, BTreeSet<String>>,
    pub cleanup: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Resource {
    Container(String),
    Network(String),
    Volume(String),
}

impl Change {
    #[must_use]
    pub fn resource(&self) -> Resource {
        match self {
            Self::CreateNetwork(request) => Resource::Network(request.name.clone()),
            Self::RemoveNetwork { name, .. } => Resource::Network(name.clone()),
            Self::CreateVolume { name, .. } => Resource::Volume(name.clone()),
            Self::Group(group) => Resource::Container(group.name().to_owned()),
            Self::Create(wanted) | Self::Recreate { wanted, .. } | Self::Start { wanted, .. } => Resource::Container(wanted.name.clone()),
            Self::Update { name, .. } | Self::Probe { name, .. } | Self::Unchanged { name } | Self::Remove { name, .. } => Resource::Container(name.clone()),
        }
    }

    #[must_use]
    pub fn units(&self) -> &[Self] {
        match self {
            Self::Group(group) => group.units(),
            other => slice::from_ref(other),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn planned(project: &Project, wanted: &[Wanted], parts: &[NEVec<Wanted>], observed: &ProjectObservation) -> Result<Steps, DockerError> {
    let ProjectObservation { containers: observed, images, networks, network_members, listed, volumes, pending_restart, local_session, retaining, retained_containers } = observed;
    let staged = iter::chain(wanted.iter().map(|row| (0, row)), parts.iter().flat_map(|part| part.iter().enumerate())).collect::<Vec<_>>();
    let names = staged.iter().map(|(_, row)| row.name.as_str()).collect::<BTreeSet<_>>();
    let requests = network::desired(project, staged.iter().map(|(_, row)| *row));
    let home = staged.iter().find_map(|(_, row)| labelled(row.body.labels.as_ref(), Label::Home));
    let foreign_at = |labels: Option<&HashMap<String, String>>, scope: Option<&str>| {
        !belongs(labels, project) || (!staged.is_empty() || local_session.is_some()) && labelled(labels, Label::Home).is_some_and(|owner| Some(owner) != scope)
    };
    let foreign = |labels| foreign_at(labels, home);
    let network_home = local_session.as_ref().map(SessionHome::as_str).or(home);
    let foreign_network = |labels| foreign_at(labels, network_home);
    let ours = observed.iter().filter(|held| !foreign(container_labels(held))).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let replacements = staged.iter().map(|(_, row)| (row.name.as_str(), Replacement::new(&row.name))).collect::<BTreeMap<_, _>>();
    let replacing = replacements.values().flat_map(Replacement::names).collect::<BTreeSet<_>>();
    let members = observed.iter().filter(|held| !foreign_network(container_labels(held)));
    let owned_ids = members.clone().filter_map(|held| held.id.as_deref()).collect::<BTreeSet<_>>();
    let owned = networks.iter().filter(|held| !foreign_network(held.labels.as_ref())).filter_map(|held| Some((held.name.as_deref()?, held))).collect::<BTreeMap<_, _>>();
    let foreign_members = |network: &Network| network.id.as_ref().and_then(|id| network_members.get(id)).into_iter().flatten().filter(|id| !owned_ids.contains(id.as_str()));
    let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
    let all_mounts =
        staged.iter().flat_map(|(_, row)| volume_names(&row.body).map(move |mount| (mount, row.body.labels.as_ref()))).filter(|(_, owner)| labelled(*owner, Label::Name).is_some()).collect::<Vec<_>>();
    let mounted = all_mounts.iter().copied().collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let inspected = observed.iter().filter_map(|held| Some((named(held)?, held))).collect::<HashMap<_, _>>();
    let existing = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let reserved = |labels: Option<&HashMap<String, String>>| [Label::Application, Label::Ingress].into_iter().any(|label| labelled(labels, label).is_some());
    let occupied = names.iter().filter_map(|name| {
        let taken = holders.get(name).filter(|held| foreign(held.labels.as_ref()) || reserved(held.labels.as_ref())).map(|held| short(held.id.as_ref()));
        let seen = || inspected.get(name).filter(|held| foreign(container_labels(held)) || reserved(container_labels(held))).map(|held| short(held.id.as_ref()));
        taken.or_else(seen).map(|id| ((*name).to_owned(), Holder::Container(id)))
    });
    let taken = networks.iter().filter(|held| foreign_network(held.labels.as_ref())).filter_map(|held| Some((held.name.clone().filter(|name| requests.contains_key(name))?, held)));
    let taken = taken.map(|(name, held)| (name, Holder::Network(short(held.id.as_ref()))));
    let crossed = owned.iter().filter(|(name, _)| requests.contains_key(**name)).flat_map(|(&name, network)| foreign_members(network).map(move |id| (name.to_owned(), Holder::Endpoint(id.clone()))));
    let incompatible = requests.iter().filter_map(|(address, request)| {
        let bridge = owned.get(address.as_str())?;
        let different = network::incompatible(request, bridge);
        NEVec::try_from_vec(different).map(|different| (address.clone(), Holder::Bridge(different)))
    });
    let foreign_bridges = networks.iter().filter(|network| foreign_network(network.labels.as_ref())).filter_map(|network| network.name.as_deref()).collect::<BTreeSet<_>>();
    let foreign_connections = names.iter().filter_map(|&address| Some((address, ours.get(address)?.network_settings.as_ref()?.networks.as_ref()?))).flat_map(|(address, attached)| {
        attached
            .keys()
            .filter(|network| foreign_bridges.contains(network.as_str()) && !requests.contains_key(network.as_str()))
            .map(move |network| (network.clone(), Holder::ForeignAttachment(address.to_owned())))
    });
    let claimed = all_mounts
        .iter()
        .filter(|(volume, owner)| existing.get(*volume).is_some_and(|labels| foreign(Some(labels)) || !owns_volume(*owner, labels)))
        .map(|&(volume, _)| volume)
        .unique()
        .map(|volume| (volume.to_owned(), Holder::Volume));
    let refused = occupied.chain(taken).chain(crossed).chain(incompatible).chain(foreign_connections).chain(claimed).map(|(name, holder)| Held { name, holder }).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(DockerError::Held(refused)))?;
    let compare = |row: &Wanted, held: Option<&ContainerInspectResponse>, restoring: bool| {
        let Some(held) = held else { return Ok(Change::Create(Box::new(row.clone()))) };
        let image = held.image.as_ref().and_then(|id| images.get(id));
        let connected = network::connected(row, held, |name| owned.get(name)?.id.as_deref());
        let restart = held.id.as_ref().is_some_and(|id| pending_restart.contains(id));
        difference(row, held, image, [(!connected).then_some(Drift::NetworkAttachment), restart.then_some(Drift::PendingRestart)].into_iter().flatten(), restoring)
    };
    let changed = |row: &Wanted| {
        let previous = replacements.get(row.name.as_str()).into_iter().flat_map(Replacement::previous).find_map(|name| ours.get(name));
        match previous {
            Some(prior) => Ok(Change::Recreate { id: physical(prior, &row.name)?.to_owned(), wanted: Box::new(row.clone()), reasons: nev![Drift::Cutover] }),
            None => compare(row, ours.get(row.name.as_str()).copied(), false),
        }
    };
    let mut ordered = wanted.iter().map(|row| changed(row).map(|change| ((0, row.name.as_str()), change))).collect::<Result<BTreeMap<_, _>, DockerError>>()?;
    let mut grouped = BTreeSet::new();
    let mut previous = BTreeMap::new();
    let mut recovered = BTreeMap::new();
    for part in parts {
        let primary = part.first().name.as_str();
        let interrupted = receipts(project, primary, ours.iter().map(|(&address, held)| (address, container_labels(held))))?;
        let rollback = !interrupted.is_empty() && !interrupted.iter().any(crate::group::Receipt::committed);
        let prior = interrupted.iter().filter(|held| held.previous()).map(|held| (held.unit, held)).collect::<BTreeMap<_, _>>();
        let candidates = interrupted.iter().filter(|held| held.active()).map(|held| held.address).collect::<BTreeSet<_>>();
        let grounded = |row: &Wanted| {
            let name = row.name.as_str();
            match (rollback, prior.get(name), candidates.contains(name)) {
                (true, Some(held), _) => ours.get(held.address).copied(),
                (true, None, true) => None,
                _ => ours.get(name).copied(),
            }
        };
        let actions = part
            .iter()
            .map(|row| if interrupted.is_empty() { changed(row) } else { compare(row, grounded(row), rollback && prior.get(row.name.as_str()).is_some_and(|held| held.running())) })
            .collect::<Result<Vec<_>, _>>()?;
        let replacing_unit = actions.iter().any(|change| matches!(change, Change::Recreate { .. }));
        let initial = actions.iter().all(|change| matches!(change, Change::Create(_)));
        let first = actions.iter().position(|change| matches!(change, Change::Create(_) | Change::Recreate { .. }));
        let durable = part.iter().all(|row| labelled(row.body.labels.as_ref(), Label::Session).is_none() && row.body.host_config.as_ref().is_none_or(|host| host.auto_remove != Some(true)));
        if !interrupted.is_empty() || durable && (initial || part.len().get() > 1 && replacing_unit) {
            grouped.extend(interrupted.iter().filter(|receipt| !receipt.active() || rollback).map(|receipt| receipt.address));
            recovered.extend(interrupted.iter().filter(|receipt| !receipt.active() || rollback).filter_map(|receipt| Some((ours.get(receipt.address)?.id.as_deref()?, primary.to_owned()))));
            let units = part
                .iter()
                .zip(actions)
                .enumerate()
                .map(|(position, (row, change))| match change {
                    Change::Update { id, .. } if first.is_some_and(|first| position > first) => Ok(Change::Recreate { id, wanted: Box::new(row.clone()), reasons: nev![Drift::GroupDependency] }),
                    Change::Start { id, wanted: resuming, .. } if first.is_some_and(|first| position > first) => Ok(Change::Recreate { id, wanted: resuming, reasons: nev![Drift::GroupDependency] }),
                    Change::Unchanged { .. } | Change::Probe { .. }
                        if first.is_some_and(|first| position > first)
                            && let Some(held) = grounded(row) =>
                        Ok(Change::Recreate { id: physical(held, &row.name)?.to_owned(), wanted: Box::new(row.clone()), reasons: nev![Drift::GroupDependency] }),
                    other => Ok(other),
                })
                .collect::<Result<Vec<_>, DockerError>>()?;
            let units = NEVec::try_from_vec(units).ok_or_else(|| DockerError::Unanswered { subject: primary.to_owned() })?;
            ordered.insert((0, primary), Change::Group(ReplacementGroup::new(project, primary, units, &owned, volumes)));
        } else {
            previous.extend(part.iter().tuple_windows().map(|(earlier, later)| (later.name.clone(), earlier.name.clone())));
            ordered.extend(part.iter().zip(actions).enumerate().map(|(wave, (row, change))| ((wave, row.name.as_str()), change)));
        }
    }
    let waves = ordered.into_iter().chunk_by(|((wave, _), _)| *wave).into_iter().map(|(_, wave)| wave.map(|(_, change)| change).collect::<Vec<_>>()).collect::<Vec<_>>();
    let mounts = mounted.iter().filter(|(volume, _)| !existing.contains_key(*volume));
    let mounts = mounts.map(|(&volume, owner)| {
        let scope = [Label::Name, Label::Session, Label::Home, Label::Engine].into_iter().filter_map(|label| Some((label.to_string(), labelled(*owner, label)?.to_owned())));
        let labels = Some(labels(project).into_iter().chain(scope).collect());
        Change::CreateVolume { name: volume.to_owned(), body: Box::new(VolumeCreateRequest { labels, ..VolumeCreateRequest::default() }) }
    });
    let separately_owned = |held: &ContainerInspectResponse| {
        *retaining
            || held.id.as_ref().is_some_and(|id| retained_containers.contains(id))
            || [Label::Session, Label::Application, Label::Ingress].into_iter().any(|key| labelled(container_labels(held), key).is_some())
    };
    let sessioned = members.filter(|held| separately_owned(held)).collect::<Vec<_>>();
    let sessioned_ids = sessioned.iter().filter_map(|held| held.id.as_deref()).collect::<BTreeSet<_>>();
    let attached =
        sessioned.into_iter().flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).map(String::as_str).collect::<BTreeSet<_>>();
    let unjoined = owned.iter().filter(|&(name, network)| {
        !*retaining
            && !requests.contains_key(*name)
            && !attached.contains(*name)
            && foreign_members(network).next().is_none()
            && network.id.as_ref().and_then(|id| network_members.get(id)).is_none_or(|ids| ids.iter().all(|id| !sessioned_ids.contains(id.as_str())))
    });
    let cleared = unjoined
        .map(|(&name, held)| held.id.clone().map(|id| Change::RemoveNetwork { name: name.to_owned(), id }).ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() }))
        .collect::<Result<Vec<_>, _>>()?;
    let bridged = requests.into_iter().filter(|(name, _)| !owned.contains_key(name.as_str())).map(|(_, asked)| Change::CreateNetwork(Box::new(asked)));
    let staging = replacements
        .values()
        .filter_map(|replacement| {
            let address = replacement.incoming();
            let incoming = ours.get(address)?;
            replacement.previous().all(|slot| !ours.contains_key(slot)).then_some((address, incoming))
        })
        .map(|(address, incoming)| Ok(Change::Remove { name: address.to_owned(), id: physical(incoming, address)?.to_owned() }));
    let orphans = ours
        .iter()
        .filter(|&(name, held)| !names.contains(name) && !replacing.contains(name) && !grouped.contains(name) && !separately_owned(held))
        .map(|(&name, held)| Ok(Change::Remove { name: name.to_owned(), id: physical(held, name)?.to_owned() }))
        .chain(staging)
        .collect::<Result<Vec<_>, DockerError>>()?;
    let retired = orphans.iter().filter_map(|change| match change {
        Change::Remove { name, id } => Some((id.as_str(), name.clone())),
        _ => None,
    });
    let switched = waves.iter().flatten().flat_map(|change| {
        change.units().iter().filter_map(move |unit| {
            let Change::Recreate { id, .. } = unit else { return None };
            let Resource::Container(name) = change.resource() else { return None };
            Some((id.as_str(), name))
        })
    });
    let retiring = retired.chain(switched).chain(recovered).collect::<BTreeMap<_, _>>();
    let cleanup = cleared
        .iter()
        .filter_map(|change| match change {
            Change::RemoveNetwork { name, id } => {
                let departing = network_members.get(id)?.iter().map(|member| retiring.get(member.as_str()).cloned()).collect::<Option<_>>()?;
                Some((name.clone(), departing))
            }
            _ => None,
        })
        .collect();
    let sockets = ours.values().filter_map(|held| Some((*held, retiring.get(held.id.as_deref()?)?)));
    let sockets = sockets
        .filter(|(held, _)| held.state.as_ref().is_none_or(|state| state.running != Some(false) || state.restarting == Some(true)))
        .map(|(held, name)| {
            let live = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
            let requested = held.host_config.as_ref().and_then(|config| config.port_bindings.as_ref());
            (live, requested, name)
        })
        .collect::<Vec<_>>();
    let port_predecessors = waves
        .iter()
        .flatten()
        .filter_map(|change| {
            let Resource::Container(name) = change.resource() else { return None };
            let bindings = change.units().iter().filter_map(|unit| match unit {
                Change::Create(row) | Change::Recreate { wanted: row, .. } | Change::Start { wanted: row, .. } if row.started => row.body.host_config.as_ref()?.port_bindings.as_ref(),
                _ => None,
            });
            let occupying = sockets
                .iter()
                .filter(|(live, requested, owner)| {
                    *owner != &name && bindings.clone().any(|claim| network::conflicting_ports(Some(claim), *live) || network::conflicting_ports(Some(claim), *requested))
                })
                .map(|(_, _, name)| (*name).clone())
                .collect::<BTreeSet<_>>();
            (!occupying.is_empty()).then_some((name, occupying))
        })
        .collect();
    let prepared = bridged.chain(mounts).chain(orphans).collect();
    let dependencies = Dependencies { previous, ports: port_predecessors, cleanup };
    let waves = ordered_waves(waves, &dependencies)?;
    Ok(Steps { prepared, waves, cleared, dependencies })
}

fn ordered_waves(waves: Vec<Vec<Change>>, dependencies: &Dependencies) -> Result<Vec<Vec<Change>>, DockerError> {
    let mut pending = waves.into_iter().flatten().map(|change| (change.resource(), change)).collect::<BTreeMap<_, _>>();
    let mut ready = Vec::new();
    while !pending.is_empty() {
        let wave = pending
            .keys()
            .filter(|resource| match resource {
                Resource::Container(name) => {
                    let before = dependencies.previous.get(name).into_iter().chain(dependencies.ports.get(name).into_iter().flatten());
                    before.into_iter().all(|prior| !pending.contains_key(&Resource::Container(prior.clone())))
                }
                Resource::Network(_) | Resource::Volume(_) => true,
            })
            .cloned()
            .collect::<Vec<_>>();
        match NEVec::try_from_vec(wave) {
            Some(wave) => ready.push(wave.into_iter().filter_map(|resource| pending.remove(&resource)).collect()),
            None => return Err(DockerError::DependencyCycle { resources: pending.into_keys().collect() }),
        }
    }
    Ok(ready)
}

pub(crate) fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

pub(crate) fn physical<'held>(held: &'held ContainerInspectResponse, name: &str) -> Result<&'held str, DockerError> {
    held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() })
}

pub(crate) fn container_labels(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

pub fn same_revision(wanted: &Wanted, held: &ContainerInspectResponse) -> bool { wanted.drift(held, None).next().is_none() }

fn difference(wanted: &Wanted, held: &ContainerInspectResponse, image: Option<&ImageInspect>, additional: impl IntoIterator<Item = Drift>, restoring: bool) -> Result<Change, DockerError> {
    let state = held.state.as_ref().and_then(|state| state.status);
    let unset = HostConfig::default();
    let update = updated(wanted.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset));
    let update = update.map(|body| (body != ContainerUpdateBody::default()).then_some(body));
    let id = || physical(held, &wanted.name).map(str::to_owned);
    let name = || wanted.name.clone();
    let reasons = wanted
        .drift(held, image)
        .chain(additional)
        .chain(update.is_none().then_some(Drift::Resources))
        .chain((state == Some(ContainerStateStatusEnum::DEAD)).then_some(Drift::Dead))
        .unique()
        .collect();
    let healthcheck = wanted
        .body
        .healthcheck
        .as_ref()
        .and_then(|health| health.test.as_deref())
        .filter(|test| !test.is_empty())
        .or_else(|| image.and_then(|image| image.config.as_ref()?.healthcheck.as_ref()?.test.as_deref()))
        .or_else(|| held.config.as_ref()?.healthcheck.as_ref()?.test.as_deref());
    Ok(match (NEVec::try_from_vec(reasons), update.flatten()) {
        (Some(reasons), _) => Change::Recreate { id: id()?, wanted: Box::new(wanted.clone()), reasons },
        (None, update) if !restoring && wanted.started && matches!(state, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED)) =>
            Change::Start { id: id()?, wanted: Box::new(wanted.clone()), update: update.map(Box::new) },
        (None, Some(body)) => Change::Update { name: name(), id: id()?, body: Box::new(body) },
        (None, None)
            if wanted.started
                && (restoring || matches!(state, Some(ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED)))
                && (wanted.gate.is_some() || healthcheck.is_some_and(|test| test.first().is_some_and(|word| word != "NONE"))) =>
            Change::Probe { name: name(), id: id()?, gate: wanted.gate.clone() },
        (None, None) => Change::Unchanged { name: name() },
    })
}

pub async fn plan_container(docker: &Docker, wanted: &Wanted, observed: &ContainerInspectResponse) -> Result<Change, DockerError> {
    let actual = container_labels(observed);
    let expected = wanted.body.labels.as_ref();
    same_owner(expected, actual).then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: wanted.name.clone(), holder: Holder::Container(observed.id.clone()) }]))?;
    let inspected = async {
        match &observed.image {
            Some(id) => gone(docker.inspect_image(id, Some(InspectImageOptions { manifests: true, ..InspectImageOptions::default() })).await),
            None => Err(DockerError::Unanswered { subject: wanted.name.clone() }),
        }
    };
    let desired_networks = wanted.body.networking_config.iter().filter_map(|network| network.endpoints_config.as_ref()).flat_map(HashMap::keys);
    let networks = future::join_all(desired_networks.map(async |name| {
        let inspect_reply = gone(docker.inspect_network(name, None).await)?;
        match inspect_reply {
            Some(held) if owns_scope(expected, held.labels.as_ref()) => {
                let id = held.id.ok_or_else(|| DockerError::Unanswered { subject: name.clone() })?;
                Ok(Some((name.as_str(), id)))
            }
            Some(held) => Err(DockerError::Held(nev![Held { name: name.clone(), holder: Holder::Network(held.id) }])),
            None => Ok(None),
        }
    }));
    let (image, networks) = future::join(inspected, networks).await;
    let networks = networks.into_iter().flatten_ok().collect::<Result<BTreeMap<_, _>, _>>()?;
    let connected = network::connected(wanted, observed, |name| networks.get(name).map(String::as_str));
    difference(wanted, observed, image?.as_ref(), (!connected).then_some(Drift::NetworkAttachment), false)
}

pub fn gone<T>(call: Result<T, Error>) -> Result<Option<T>, DockerError> {
    match call {
        Err(Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(None),
        call => Ok(call.map(Some)?),
    }
}

pub(crate) fn filters(key: &str, values: Vec<String>) -> HashMap<String, Vec<String>> { HashMap::from([(key.to_owned(), values)]) }

pub(crate) fn identified(container: &ContainerSummary) -> Result<&str, DockerError> {
    container.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: container.names.as_deref().unwrap_or_default().join(", ") })
}

pub fn warned(subject: &str, warnings: impl IntoIterator<Item = String>) {
    warnings.into_iter().filter(|warning| !warning.is_empty()).for_each(|warning| tracing::warn!(subject, warning, "Docker answered with a warning"));
}

pub(crate) async fn listed_volumes(docker: &Docker, filters: HashMap<String, Vec<String>>) -> Result<Vec<Volume>, DockerError> {
    let VolumeListResponse { volumes, warnings } = docker.list_volumes(Some(ListVolumesOptions { filters: Some(filters) })).await?;
    warned("volumes", warnings.into_iter().flatten());
    Ok(volumes.unwrap_or_default())
}

pub async fn inspect_container(docker: &Docker, container: &str) -> Result<Option<ContainerInspectResponse>, DockerError> { gone(docker.inspect_container(container, None).await) }

async fn remove_container(docker: &Docker, container: &str, options: RemoveContainerOptions) -> Result<(), DockerError> {
    match docker.remove_container(container, Some(options.clone())).await {
        Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => {
            let ended = docker.wait_container(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).try_for_each(async |_| Ok(())).await;
            gone(ended.or_else(|refusal| match refusal {
                Error::DockerContainerWaitError { error: _, code: _ } => Ok(()),
                other => Err(other),
            }))?;
            gone(docker.remove_container(container, Some(options)).await).map(drop)
        }
        removal => gone(removal).map(drop),
    }
}

pub async fn discarded(docker: &Docker, container: &str) -> Result<(), DockerError> {
    remove_container(docker, container, RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() }).await
}

impl Docker {
    pub async fn project_containers(&self, project: &Project) -> Result<Vec<ContainerSummary>, Error> {
        let project = project.to_string();
        let options = ListContainersOptions { all: true, filters: Some(filters("label", vec![format!("{}={project}", Label::Project)])), ..ListContainersOptions::default() };
        let mut containers = self.list_containers(Some(options)).await?;
        containers.retain(|held| labelled(held.labels.as_ref(), Label::Project) == Some(&project));
        Ok(containers)
    }
}

pub async fn observe_project(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<ProjectObservation, NEVec<DockerError>> {
    let request = network(project);
    let prefix = regex_syntax::escape(&format!("{}.", request.name));
    let inspections = async {
        let labelled = docker.project_containers(project).await.map_err(DockerError::from);
        let ids = iter::once(labelled).flatten_ok().map(|held| identified(&held?).map(str::to_owned));
        let outcomes = stream::iter(ids).map(async |id| inspect_container(docker, &id?).await).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.transpose());
        let inspections = outcomes.collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>();
        let containers = match inspections.ok() {
            Ok(containers) => containers,
            Err(failures) => return Validated::Fail(failures),
        };
        let images = containers.iter().filter_map(|held| held.image.clone()).collect::<BTreeSet<_>>();
        let images = stream::iter(images)
            .map(async |id| Ok(gone(docker.inspect_image(&id, Some(InspectImageOptions { manifests: true, ..InspectImageOptions::default() })).await)?.map(|image| (id, image))))
            .buffer_unordered(bound.get())
            .filter_map(async |answer| answer.transpose())
            .collect::<Vec<_>>()
            .await;
        images.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().map(|images| (containers, images))
    };
    let options = ListContainersOptions { all: true, filters: Some(filters("name", vec![format!("^/{prefix}")])), ..ListContainersOptions::default() };
    let named = async { docker.list_containers(Some(options)).await.map_err(DockerError::from) };
    let volumes = async {
        let matching = listed_volumes(docker, filters("name", vec![format!("^{prefix}")]));
        let owned = listed_volumes(docker, filters("label", vec![format!("{}={project}", Label::Project)]));
        let (by_name, owned) = future::join(matching, owned).await;
        Validated::from(by_name).map2(Validated::from(owned), |by_name, owned| by_name.into_iter().chain(owned).unique_by(|volume| volume.name.clone()).collect())
    };
    let network = async {
        match docker.list_networks(None::<ListNetworksOptions>).await {
            Ok(networks) => network::members(docker, &networks, project, bound).await.map(|members| {
                let visible = networks.into_iter().filter(|network| !belongs(network.labels.as_ref(), project) || network.id.as_ref().is_some_and(|id| members.contains_key(id)));
                (visible.collect(), members)
            }),
            Err(error) => Validated::fail(DockerError::from(error)),
        }
    };
    let (inspections, named, network, volumes) = future::join4(inspections, named, network, volumes).await;
    let observed = inspections.map4(Validated::from(named), network, volumes, |(containers, images), listed, (networks, network_members), volumes| ProjectObservation {
        containers,
        images,
        networks,
        network_members,
        listed,
        volumes,
        ..Default::default()
    });
    observed.ok()
}

pub async fn create(docker: &Docker, name: &str, body: ContainerCreateBody) -> Result<String, NEVec<DockerError>> { create_with_volumes(docker, name, body, |_| false).await }

pub(crate) fn volume_names(body: &ContainerCreateBody) -> impl Iterator<Item = &str> { volume_mounts(body).filter_map(|mount| mount.source.as_deref()) }

fn volume_mounts(body: &ContainerCreateBody) -> impl Iterator<Item = &Mount> {
    body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME))
}

fn owns_volume(expected: Option<&HashMap<String, String>>, observed: &HashMap<String, String>) -> bool {
    owns_scope(expected, Some(observed)) && labelled(expected, Label::Name).is_some_and(|name| labelled(Some(observed), Label::Name) == Some(name))
}

pub(crate) async fn create_with_volumes(docker: &Docker, name: &str, body: ContainerCreateBody, inherited: impl Fn(&Mount) -> bool) -> Result<String, NEVec<DockerError>> {
    let labels = body.labels.as_ref();
    for (volume, anonymous) in volume_mounts(&body).filter_map(|mount| Some((mount.source.as_deref()?, inherited(mount)))).unique() {
        let held = docker.inspect_volume(volume).await.map_err(DockerError::from)?;
        let owns = anonymous || owns_volume(labels, &held.labels);
        owns.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: volume.to_owned(), holder: Holder::Volume }]))?;
    }
    let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
    let ContainerCreateResponse { id, warnings } = docker.create_container(Some(options), body).await.map_err(DockerError::from)?;
    warned(name, warnings);
    Ok(id)
}

pub async fn upload(docker: &Docker, id: &str, files: &[Upload]) -> Result<(), DockerError> {
    match files {
        [] => Ok(()),
        files => docker.put_files(id, "/", files.iter().map(|Upload { path, uid, gid, bytes }| Entry { path, uid: *uid, gid: *gid, content: bytes.expose_secret(), .. })).await,
    }
}

pub(crate) async fn installed(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> {
    let replacement = Replacement::new(&wanted.name);
    let staged = !wanted.uploads.is_empty();
    let address = if staged { replacement.incoming() } else { &wanted.name };
    let id = create(docker, address, wanted.body.clone()).await?;
    let prepared = async {
        if staged {
            upload(docker, &id, &wanted.uploads).await?;
            renamed(docker, &id, &wanted.name).await?;
        }
        Ok::<_, DockerError>(())
    }
    .await;
    if let Err(failure) = prepared {
        let mut failures = nev![failure];
        failures.extend(discarded(docker, &id).await.err());
        return Err(failures);
    }
    begun(docker, wanted, &id).await
}

pub async fn retired(docker: &Docker, container: &str) -> Result<(), DockerError> {
    gone(docker.stop_container(container, None).await)?;
    discarded(docker, container).await
}

pub async fn retire_container(docker: &Docker, project: &Project, id: &str) -> Result<(), DockerError> {
    match inspect_container(docker, id).await? {
        None => Ok(()),
        Some(held) if held.id.as_deref() == Some(id) && belongs(container_labels(&held), project) && labelled(container_labels(&held), Label::Session).is_none() => {
            gone(docker.stop_container(id, None).await)?;
            remove_container(docker, id, RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() }).await?;
            inspect_container(docker, id).await?.is_none().then_some(()).ok_or_else(|| DockerError::Present { subject: id.to_owned() })
        }
        Some(held) => Err(DockerError::Held(nev![Held { name: id.to_owned(), holder: Holder::Container(held.id) }])),
    }
}

pub(crate) async fn begun(docker: &Docker, wanted: &Wanted, id: &str) -> Result<(), NEVec<DockerError>> {
    if !wanted.started {
        return Ok(());
    }
    let started = docker.start_container(id, None).await.map_err(DockerError::from)?;
    match ready_at(docker, wanted, id).await {
        Err(mut failures) if started == StartContainerResult::Started => {
            failures.extend(gone(docker.stop_container(id, None).await).err());
            Err(failures)
        }
        outcome => outcome,
    }
}

pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DockerError>> {
    match change {
        Change::CreateNetwork(request) => Ok(docker.ensure_network(*request).await.map(drop)?),
        Change::RemoveNetwork { name, id } => Ok(network::remove(docker, &name, &id).await?),
        Change::CreateVolume { name, mut body } => {
            body.name = Some(name);
            Ok(docker.ensure_volume(*body).await.map(drop)?)
        }
        Change::Create(wanted) => installed(docker, &wanted).await,
        Change::Group(group) => Box::pin(group.applied(docker)).await,
        Change::Recreate { id, wanted, .. } => Box::pin(Replacement::new(&wanted.name).replaced(docker, &wanted, &id, false)).await,
        Change::Start { id, wanted, update } => {
            if let Some(body) = update {
                docker.update_container(&id, *body).await.map_err(DockerError::from)?;
            }
            upload(docker, &id, &wanted.uploads).await?;
            begun(docker, &wanted, &id).await
        }
        Change::Update { name: _, id, body } => Ok(docker.update_container(&id, *body).await.map_err(DockerError::from)?),
        Change::Probe { name, id, gate } => wait_ready(docker, &name, &id, gate.as_ref()).await,
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name: _, id } => Ok(retired(docker, &id).await?),
    }
}

pub async fn stage_change(docker: &Docker, change: Change) -> Result<(), NEVec<DockerError>> {
    match change {
        Change::Recreate { id, wanted, .. } => Box::pin(Replacement::new(&wanted.name).replaced(docker, &wanted, &id, true)).await,
        other => changed(docker, other).await,
    }
}
