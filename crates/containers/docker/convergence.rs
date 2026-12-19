use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::body_full;
use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, ImageConfig, NetworkCreateResponse, Volume, VolumeCreateRequest, VolumeListResponse};
use bollard::query_parameters::{
    CreateContainerOptions, InspectImageOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, UploadToContainerOptions, WaitContainerOptions,
};
use bollard_stubs::models::{ContainerCreateBody, ContainerStateStatusEnum, ContainerUpdateBody, HostConfig, MountType, Network, NetworkCreateRequest, PortBinding};
use futures::{StreamExt, TryStreamExt, future, stream};
use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use validated::Validated;
use zirbana_document::Upload;

use crate::container::{Gate, Wanted, matches_runtime};
use crate::endpoint::Docker;
use crate::file::archived;
use crate::group::{ReplacementGroup, receipts};
use crate::probe::{ready_at, ready_for};
use crate::project::{Label, Project, SessionHome, belongs, labelled, labels, network};
use crate::replacement::{Replacement, renamed};
use crate::resources::updated;
use crate::{DockerError, Held, Holder, networking};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectObservation {
    pub containers: Vec<ContainerInspectResponse>,
    pub image_configs: BTreeMap<String, ImageConfig>,
    pub networks: Vec<Network>,
    pub network_members: BTreeMap<String, BTreeSet<String>>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
    pub pending_restart: BTreeSet<String>,
    pub local_session: Option<SessionHome>,
    pub retaining: bool,
}

#[derive(Debug, PartialEq)]
pub enum Change {
    CreateNetwork(Box<NetworkCreateRequest>),
    RemoveNetwork { name: String, id: String },
    CreateVolume { name: String, body: Box<VolumeCreateRequest> },
    Create(Box<Wanted>),
    Group(ReplacementGroup),
    Recreate { id: String, wanted: Box<Wanted> },
    Start { id: String, wanted: Box<Wanted>, update: Option<Box<ContainerUpdateBody>> },
    Probe { name: String, id: String, gate: Box<Gate> },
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

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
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
    let ProjectObservation { containers: observed, image_configs, networks, network_members, listed, volumes, pending_restart, local_session, retaining } = observed;
    let staged = iter::chain(wanted.iter().map(|row| (0, row)), parts.iter().flat_map(|part| part.iter().enumerate())).collect::<Vec<_>>();
    let names = staged.iter().map(|(_, row)| row.name.as_str()).collect::<BTreeSet<_>>();
    let requests = networking::desired(project, staged.iter().map(|(_, row)| *row));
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
    let mounted = staged.iter().flat_map(|(_, row)| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, *row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, labelled(row.body.labels.as_ref(), Label::Name)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let existing = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied = names.iter().filter_map(|name| {
        let taken = holders.get(name).filter(|held| foreign(held.labels.as_ref()) || labelled(held.labels.as_ref(), Label::Application).is_some()).map(|held| short(held.id.as_ref()));
        let app = || ours.get(name).filter(|held| labelled(container_labels(held), Label::Application).is_some()).map(|held| short(held.id.as_ref()));
        taken.or_else(app).map(|id| ((*name).to_owned(), Holder::Container(id)))
    });
    let taken = networks.iter().filter(|held| foreign_network(held.labels.as_ref())).filter_map(|held| Some((held.name.clone().filter(|name| requests.contains_key(name))?, held)));
    let taken = taken.map(|(name, held)| (name, Holder::Network(short(held.id.as_ref()))));
    let crossed = owned.iter().filter(|(name, _)| requests.contains_key(**name)).flat_map(|(&name, network)| foreign_members(network).map(move |id| (name.to_owned(), Holder::Endpoint(id.clone()))));
    let incompatible = requests.iter().filter_map(|(address, request)| {
        let bridge = owned.get(address.as_str())?;
        let different = networking::incompatible(request, bridge);
        (!different.is_empty()).then_some((address.clone(), Holder::Bridge(different)))
    });
    let foreign_bridges = networks.iter().filter(|network| foreign_network(network.labels.as_ref())).filter_map(|network| network.name.as_deref()).collect::<BTreeSet<_>>();
    let foreign_connections = names.iter().filter_map(|&address| Some((address, ours.get(address)?.network_settings.as_ref()?.networks.as_ref()?))).flat_map(|(address, attached)| {
        attached
            .keys()
            .filter(|network| foreign_bridges.contains(network.as_str()) && !requests.contains_key(network.as_str()))
            .map(move |network| (network.clone(), Holder::ForeignAttachment(address.to_owned())))
    });
    let claimed = mounted
        .iter()
        .filter(|(volume, identity)| existing.get(*volume).is_some_and(|labels| foreign(Some(labels)) || labelled(Some(labels), Label::Name) != Some(*identity)))
        .map(|(&volume, _)| (volume.to_owned(), Holder::Volume));
    let refused = occupied.chain(taken).chain(crossed).chain(incompatible).chain(foreign_connections).chain(claimed).map(|(name, holder)| Held { name, holder }).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(DockerError::Held(refused)))?;
    let difference = |row: &Wanted, held: Option<&ContainerInspectResponse>, restoring: bool| match held {
        Some(held) => {
            let state = held.state.as_ref().and_then(|state| state.status);
            let unset = HostConfig::default();
            let connected = networking::connected(row, held, &owned);
            let update = updated(row.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset));
            let id = || physical(held, &row.name).map(str::to_owned);
            let image = held.image.as_ref().and_then(|image_id| image_configs.get(image_id));
            Ok(
                match update
                    .filter(|_| connected && revision(row, held, image) && state != Some(ContainerStateStatusEnum::DEAD) && held.id.as_ref().is_none_or(|attached| !pending_restart.contains(attached)))
                {
                    None => Change::Recreate { id: id()?, wanted: Box::new(row.clone()) },
                    Some(update) if !restoring && row.started && matches!(state, Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::STOPPED | ContainerStateStatusEnum::EXITED)) =>
                        Change::Start { id: id()?, wanted: Box::new(row.clone()), update: update.map(Box::new) },
                    Some(Some(body)) => Change::Update { name: row.name.clone(), id: id()?, body: Box::new(body) },
                    Some(None)
                        if row.started
                            && (restoring
                                || state.is_some_and(|status| matches!(status, ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::RESTARTING | ContainerStateStatusEnum::PAUSED)))
                            && let Some(gate) = row.gate.as_ref() =>
                        Change::Probe { name: row.name.clone(), id: id()?, gate: Box::new(gate.clone()) },
                    Some(None) => Change::Unchanged { name: row.name.clone() },
                },
            )
        }
        None => Ok(Change::Create(Box::new(row.clone()))),
    };
    let changed = |row: &Wanted| {
        let previous = replacements.get(row.name.as_str()).into_iter().flat_map(Replacement::previous).find_map(|name| ours.get(name));
        match previous {
            Some(prior) => Ok(Change::Recreate { id: physical(prior, &row.name)?.to_owned(), wanted: Box::new(row.clone()) }),
            None => difference(row, ours.get(row.name.as_str()).copied(), false),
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
            .map(|row| if interrupted.is_empty() { changed(row) } else { difference(row, grounded(row), rollback && prior.get(row.name.as_str()).is_some_and(|held| held.running())) })
            .collect::<Result<Vec<_>, _>>()?;
        let replacing_unit = actions.iter().any(|change| matches!(change, Change::Recreate { .. }));
        let first = actions.iter().position(|change| !matches!(change, Change::Unchanged { .. } | Change::Probe { .. }));
        let durable = part.iter().all(|row| labelled(row.body.labels.as_ref(), Label::Session).is_none() && row.body.host_config.as_ref().is_none_or(|host| host.auto_remove != Some(true)));
        if !interrupted.is_empty() || durable && part.len().get() > 1 && replacing_unit {
            grouped.extend(interrupted.iter().filter(|receipt| !receipt.active() || rollback).map(|receipt| receipt.address));
            recovered.extend(interrupted.iter().filter(|receipt| !receipt.active() || rollback).filter_map(|receipt| Some((ours.get(receipt.address)?.id.as_deref()?, primary.to_owned()))));
            let units = part
                .iter()
                .zip(actions)
                .enumerate()
                .map(|(position, (row, change))| match change {
                    Change::Update { id, .. } => Ok(Change::Recreate { id, wanted: Box::new(row.clone()) }),
                    Change::Start { id, wanted: resuming, update: _ } => Ok(Change::Recreate { id, wanted: resuming }),
                    Change::Unchanged { .. } | Change::Probe { .. }
                        if first.is_some_and(|first| position > first)
                            && let Some(held) = grounded(row) =>
                        Ok(Change::Recreate { id: physical(held, &row.name)?.to_owned(), wanted: Box::new(row.clone()) }),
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
    let identified = |identity: &str| Some(labels(project).into_iter().chain([(Label::Name.to_string(), identity.to_owned())]).collect());
    let mounts = mounted.iter().filter(|(volume, _)| !existing.contains_key(*volume));
    let mounts =
        mounts.map(|(&volume, identity)| Change::CreateVolume { name: volume.to_owned(), body: Box::new(VolumeCreateRequest { labels: identified(identity), ..VolumeCreateRequest::default() }) });
    let separately_owned = |held: &ContainerInspectResponse| *retaining || [Label::Session, Label::Application].into_iter().any(|key| labelled(container_labels(held), key).is_some());
    let sessioned = members.filter(|held| separately_owned(held));
    let attached = sessioned.flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).map(String::as_str).collect::<BTreeSet<_>>();
    let unjoined = owned.iter().filter(|&(name, network)| !*retaining && !requests.contains_key(*name) && !attached.contains(*name) && foreign_members(network).next().is_none());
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
    let retiring = retired.clone().chain(switched).chain(recovered).collect::<BTreeMap<_, _>>();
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
    let sockets = retired.filter_map(|(id, name)| Some((ours.get(name.as_str()).filter(|held| held.id.as_deref() == Some(id))?, name)));
    let sockets = sockets
        .flat_map(|(held, name)| {
            let live = held.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
            let requested = held.host_config.as_ref().and_then(|config| config.port_bindings.as_ref());
            live.or(requested).into_iter().flat_map(published_ports).map(move |port| (port, name.clone()))
        })
        .into_group_map();
    let port_predecessors = waves
        .iter()
        .flatten()
        .filter_map(|change| {
            let Resource::Container(name) = change.resource() else { return None };
            let bindings = change.units().iter().filter_map(|unit| match unit {
                Change::Create(row) | Change::Recreate { wanted: row, .. } | Change::Start { wanted: row, .. } if row.started => row.body.host_config.as_ref()?.port_bindings.as_ref(),
                _ => None,
            });
            let occupying = bindings.flat_map(published_ports).filter_map(|port| sockets.get(&port)).flatten().cloned().collect::<BTreeSet<_>>();
            (!occupying.is_empty()).then_some((name, occupying))
        })
        .collect();
    let prepared = bridged.chain(mounts).chain(orphans).collect();
    Ok(Steps { prepared, waves, cleared, dependencies: Dependencies { previous, ports: port_predecessors, cleanup } })
}

fn published_ports(ports: &HashMap<String, Option<Vec<PortBinding>>>) -> impl Iterator<Item = (&str, NonZero<u16>)> {
    ports.iter().flat_map(|(target, bindings)| {
        let protocol = target.rsplit_once('/').map_or("tcp", |(_, protocol)| protocol);
        bindings.iter().flatten().filter_map(move |binding| Some((protocol, binding.host_port.as_deref()?.parse().ok()?)))
    })
}

pub(crate) fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

pub(crate) fn physical<'held>(held: &'held ContainerInspectResponse, name: &str) -> Result<&'held str, DockerError> {
    held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() })
}

pub(crate) fn container_labels(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

pub fn same_revision(wanted: &Wanted, held: &ContainerInspectResponse) -> bool { revision(wanted, held, None) }

fn revision(wanted: &Wanted, held: &ContainerInspectResponse, image: Option<&ImageConfig>) -> bool {
    [Label::ConfigHash, Label::Image, Label::Readiness, Label::Lifetime, Label::Renew, Label::Time, Label::Session, Label::Engine, Label::Home, Label::Uploads]
        .into_iter()
        .all(|key| labelled(wanted.body.labels.as_ref(), key) == labelled(container_labels(held), key))
        && matches_runtime(&wanted.body, held, image)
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

pub async fn discarded(docker: &Docker, container: &str) -> Result<(), DockerError> {
    let forced = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
    match docker.remove_container(container, Some(forced.clone())).await {
        Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => {
            let ended = docker.wait_container(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).try_for_each(async |_| Ok(())).await;
            gone(ended.or_else(|refusal| match refusal {
                Error::DockerContainerWaitError { error: _, code: _ } => Ok(()),
                other => Err(other),
            }))?;
            gone(docker.remove_container(container, Some(forced)).await).map(drop)
        }
        removal => gone(removal).map(drop),
    }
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
        let image_configs = stream::iter(images)
            .map(async |id| {
                let found = gone(docker.inspect_image(&id, None::<InspectImageOptions>).await)?;
                Ok(found.and_then(|image| image.config).map(|config| (id, config)))
            })
            .buffer_unordered(bound.get())
            .filter_map(async |answer| answer.transpose())
            .collect::<Vec<_>>()
            .await;
        image_configs.into_iter().collect::<Validated<BTreeMap<_, _>, _>>().map(|configured| (containers, configured))
    };
    let options = ListContainersOptions { all: true, filters: Some(filters("name", vec![format!("^/{prefix}")])), ..ListContainersOptions::default() };
    let named = async { docker.list_containers(Some(options)).await.map_err(DockerError::from) };
    let volumes = listed_volumes(docker, filters("name", vec![format!("^{prefix}")]));
    let networking = async {
        match docker.list_networks(None::<ListNetworksOptions>).await {
            Ok(networks) => networking::members(docker, &networks, project, bound).await.map(|members| {
                let visible = networks.into_iter().filter(|network| !belongs(network.labels.as_ref(), project) || network.id.as_ref().is_some_and(|id| members.contains_key(id)));
                (visible.collect(), members)
            }),
            Err(error) => Validated::fail(DockerError::from(error)),
        }
    };
    let (inspections, named, networking, volumes) = future::join4(inspections, named, networking, volumes).await;
    let observed = inspections.map4(Validated::from(named), networking, Validated::from(volumes), |(containers, image_configs), listed, (networks, network_members), volumes| ProjectObservation {
        containers,
        image_configs,
        networks,
        network_members,
        listed,
        volumes,
        ..Default::default()
    });
    observed.ok()
}

pub async fn create(docker: &Docker, name: &str, wanted: &Wanted, staged: Option<Box<ContainerCreateBody>>) -> Result<String, NEVec<DockerError>> {
    let labels = wanted.body.labels.as_ref();
    let owned = wanted
        .body
        .host_config
        .iter()
        .flat_map(|host| host.mounts.iter().flatten())
        .filter(|mount| mount.typ == Some(MountType::VOLUME))
        .filter_map(|mount| mount.source.as_deref())
        .collect::<BTreeSet<_>>();
    for volume in owned {
        let held = docker.inspect_volume(volume).await.map_err(DockerError::from)?;
        let owns = [Label::Project, Label::Name].into_iter().all(|key| labelled(labels, key).is_some_and(|expected| labelled(Some(&held.labels), key) == Some(expected)));
        owns.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: volume.to_owned(), holder: Holder::Volume }]))?;
    }
    let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
    let body = staged.map_or_else(|| wanted.body.clone(), |body| *body);
    let ContainerCreateResponse { id, warnings } = docker.create_container(Some(options), body).await.map_err(DockerError::from)?;
    warned(name, warnings);
    Ok(id)
}

pub async fn upload(docker: &Docker, id: &str, files: &[Upload]) -> Result<(), DockerError> {
    if !files.is_empty() {
        let files = files.iter().map(|Upload { path, uid, gid, bytes }| (path.trim_start_matches('/'), 0o600, *uid, *gid, bytes.expose_secret()));
        let archive = archived(files)?;
        let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
        docker.upload_to_container(id, Some(root), body_full(archive.into())).await?;
    }
    Ok(())
}

pub(crate) async fn installed(docker: &Docker, wanted: &Wanted) -> Result<(), NEVec<DockerError>> {
    let replacement = Replacement::new(&wanted.name);
    let staged = !wanted.uploads.is_empty();
    let address = if staged { replacement.incoming() } else { &wanted.name };
    let id = create(docker, address, wanted, None).await?;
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

pub(crate) async fn retired(docker: &Docker, container: &str) -> Result<(), DockerError> {
    gone(docker.stop_container(container, None).await)?;
    discarded(docker, container).await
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
        Change::CreateNetwork(request) => {
            let name = request.name.clone();
            let NetworkCreateResponse { id: _, warning } = docker.create_network(*request).await.map_err(DockerError::from)?;
            warned(&name, [warning]);
            Ok(())
        }
        Change::RemoveNetwork { name, id } => Ok(networking::remove(docker, &name, &id).await?),
        Change::CreateVolume { name, mut body } => {
            let expected = body.labels.clone();
            body.name = Some(name.clone());
            let volume = docker.create_volume(*body).await.map_err(DockerError::from)?;
            let ours = expected.iter().flatten().all(|(key, value)| volume.labels.get(key) == Some(value));
            ours.then_some(()).ok_or_else(|| DockerError::Held(NEVec::new(Held { name, holder: Holder::Volume })).into())
        }
        Change::Create(wanted) => installed(docker, &wanted).await,
        Change::Group(group) => group.applied(docker).await,
        Change::Recreate { id, wanted } => Replacement::new(&wanted.name).replaced(docker, &wanted, &id).await,
        Change::Start { id, wanted, update } => {
            if let Some(body) = update {
                docker.update_container(&id, *body).await.map_err(DockerError::from)?;
            }
            if !wanted.uploads.is_empty() {
                let observed = docker.inspect_container(&id, None).await.map_err(DockerError::from)?;
                let created = observed.state.and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED);
                for file in &wanted.uploads {
                    if created || crate::file::read(docker, &id, file.path).await?.is_none() {
                        upload(docker, &id, slice::from_ref(file)).await?;
                    }
                }
            }
            begun(docker, &wanted, &id).await
        }
        Change::Update { name: _, id, body } => Ok(docker.update_container(&id, *body).await.map_err(DockerError::from)?),
        Change::Probe { name, id, gate } => ready_for(docker, &name, &id, &gate).await,
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name: _, id } => Ok(retired(docker, &id).await?),
    }
}
