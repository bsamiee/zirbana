use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::body_full;
use bollard::errors::Error;
use bollard::models::{ContainerCreateResponse, ContainerInspectResponse, ContainerSummary, NetworkCreateResponse, Volume, VolumeCreateRequest, VolumeListResponse};
use bollard::query_parameters::{
    CreateContainerOptions, ListContainersOptions, ListNetworksOptions, ListVolumesOptions, RemoveContainerOptions, RenameContainerOptions, UploadToContainerOptions, WaitContainerOptions,
};
use bollard_stubs::models::{ContainerUpdateBody, HostConfig, MountType, Network, NetworkCreateRequest};
use futures::{StreamExt as _, TryStreamExt as _, future, stream};
use itertools::Itertools as _;
use nonempty_collections::NEVec;
use secrecy::ExposeSecret as _;
use validated::Validated;
use zirbana_document::Upload;

use crate::container::{Wanted, updated};
use crate::endpoint::Docker;
use crate::file::archived;
use crate::probe::ready;
use crate::project::{Label, Project, labelled, network};
use crate::{DockerError, Held, Holder};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectObservation {
    pub containers: Vec<ContainerInspectResponse>,
    pub networks: Vec<Network>,
    pub listed: Vec<ContainerSummary>,
    pub volumes: Vec<Volume>,
}

#[derive(Debug, PartialEq)]
pub enum Change {
    CreateNetwork(NetworkCreateRequest),
    RemoveNetwork { name: String },
    CreateVolume { name: String, body: VolumeCreateRequest },
    Create(Wanted),
    Recreate(Wanted),
    Update { name: String, body: ContainerUpdateBody },
    Unchanged { name: String },
    Remove { name: String },
}

#[derive(Debug, Default, PartialEq)]
pub struct Steps {
    pub prepared: Vec<Change>,
    pub waves: Vec<Vec<Change>>,
    pub cleared: Vec<Change>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn planned(project: &Project, wanted: &[Wanted], parts: &[NEVec<Wanted>], observed: &ProjectObservation) -> Result<Steps, DockerError> {
    let ProjectObservation { containers: observed, networks, listed, volumes } = observed;
    let staged = iter::chain(wanted.iter().map(|row| (0, row)), parts.iter().flat_map(|part| part.iter().enumerate())).collect::<Vec<_>>();
    let spelled = project.to_string();
    let names = staged.iter().map(|(_, row)| row.name.as_str()).collect::<BTreeSet<_>>();
    let joining =
        staged.iter().flat_map(|(_, row)| row.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flat_map(HashMap::keys)).map(move |joined| (joined.as_str(), *row)));
    let joining = joining.into_group_map();
    let projected = network(project);
    let known = BTreeMap::from([(projected.name.clone(), projected)]);
    let network_of = |joined: &str, rows: &[&Wanted]| {
        let shared = |key: Label| rows.iter().map(|row| labelled(row.body.labels.as_ref(), key)).all_equal_value().ok().flatten().map(|value| (key.to_string(), value.to_owned()));
        let labels = iter::chain([(Label::Project.to_string(), spelled.clone())], [Label::Session, Label::Engine].into_iter().filter_map(shared)).collect();
        known.get(joined).cloned().unwrap_or_else(|| NetworkCreateRequest { name: joined.to_owned(), driver: Some("bridge".to_owned()), labels: Some(labels), ..NetworkCreateRequest::default() })
    };
    let requests = joining.iter().map(|(joined, rows)| ((*joined).to_owned(), network_of(joined, rows))).collect::<BTreeMap<_, _>>();
    let foreign = |labels: Option<&HashMap<String, String>>| labelled(labels, Label::Project) != Some(spelled.as_str());
    let short = |id: Option<&String>| id.map(|held| held.get(..12).unwrap_or(held).to_owned());
    let mounted = staged.iter().flat_map(|(_, row)| row.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).map(move |mount| (mount, *row)));
    let mounted = mounted.filter(|(mount, _)| mount.typ == Some(MountType::VOLUME)).filter_map(|(mount, row)| Some((mount.source.as_deref()?, labelled(row.body.labels.as_ref(), Label::Name)?)));
    let mounted = mounted.collect::<BTreeMap<_, _>>();
    let holders = listed.iter().flat_map(|held| held.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), held))).collect::<HashMap<_, _>>();
    let existing = volumes.iter().map(|held| (held.name.as_str(), &held.labels)).collect::<HashMap<_, _>>();
    let occupied = names.iter().filter_map(|name| holders.get(name).filter(|held| foreign(held.labels.as_ref())).map(move |held| ((*name).to_owned(), Holder::Container(short(held.id.as_ref())))));
    let taken = networks.iter().filter(|held| foreign(held.labels.as_ref())).filter_map(|held| Some((held.name.clone().filter(|name| requests.contains_key(name))?, held)));
    let taken = taken.map(|(name, held)| (name, Holder::Network(short(held.id.as_ref()))));
    let claimed = mounted.keys().filter(|volume| existing.get(*volume).is_some_and(|labels| foreign(Some(labels)))).map(|volume| ((*volume).to_owned(), Holder::Volume));
    let refused = occupied.chain(taken).chain(claimed).map(|(name, holder)| Held { name, holder }).collect();
    NEVec::try_from_vec(refused).map_or(Ok(()), |refused| Err(DockerError::Held(refused)))?;
    let ours = observed.iter().filter(|held| !foreign(container_labels(held))).filter_map(|held| Some((named(held)?, held))).collect::<BTreeMap<_, _>>();
    let changed = |row: &Wanted| {
        let Some(held) = ours.get(row.name.as_str()) else { return Change::Create(row.clone()) };
        let keys = [Label::ConfigHash, Label::Image, Label::Lifetime, Label::Renew, Label::Time, Label::Session, Label::Engine, Label::Uploads];
        let relabelled = keys.into_iter().any(move |key| labelled(row.body.labels.as_ref(), key) != labelled(container_labels(held), key));
        let unset = HostConfig::default();
        match updated(row.body.host_config.as_ref().unwrap_or(&unset), held.host_config.as_ref().unwrap_or(&unset)).filter(move |_| !relabelled) {
            None => Change::Recreate(row.clone()),
            Some(None) => Change::Unchanged { name: row.name.clone() },
            Some(Some(body)) => Change::Update { name: row.name.clone(), body },
        }
    };
    let ordered = staged.iter().map(|(wave, row)| ((*wave, row.name.as_str()), changed(row))).collect::<BTreeMap<_, _>>();
    let waves = ordered.into_iter().chunk_by(|((wave, _), _)| *wave).into_iter().map(|(_, wave)| wave.map(|(_, change)| change).collect()).collect();
    let identified = |identity: &str| Some(HashMap::from([(Label::Project.to_string(), spelled.clone()), (Label::Name.to_string(), identity.to_owned())]));
    let mounts = mounted.iter().filter(|(volume, _)| !existing.contains_key(*volume));
    let mounts = mounts.map(|(volume, identity)| Change::CreateVolume { name: (*volume).to_owned(), body: VolumeCreateRequest { labels: identified(identity), ..VolumeCreateRequest::default() } });
    let sessioned = ours.values().filter(|held| labelled(container_labels(held), Label::Session).is_some());
    let attached = sessioned.flat_map(|held| held.network_settings.iter().flat_map(|settings| settings.networks.iter().flat_map(HashMap::keys))).collect::<BTreeSet<_>>();
    let owned = networks.iter().filter(|held| !foreign(held.labels.as_ref())).filter_map(|held| held.name.clone()).collect::<BTreeSet<_>>();
    let unjoined = owned.iter().filter(|name| !requests.contains_key(*name) && !attached.contains(name)).map(|name| Change::RemoveNetwork { name: name.clone() }).collect();
    let bridged = requests.into_iter().filter(|(name, _)| !owned.contains(name)).map(|(_, asked)| Change::CreateNetwork(asked));
    let orphans = ours.iter().filter(|(name, held)| !names.contains(*name) && labelled(container_labels(held), Label::Session).is_none()).map(|(name, _)| Change::Remove { name: (*name).to_owned() });
    let prepared = bridged.chain(mounts).chain(orphans).collect();
    Ok(Steps { prepared, waves, cleared: unjoined })
}

pub(crate) fn named(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

pub(crate) fn container_labels(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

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
    for warning in warnings.into_iter().filter(|warning| !warning.is_empty()) {
        tracing::warn!(subject, warning, "Docker answered with a warning");
    }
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
        Err(Error::DockerResponseServerError { status_code: 409, message: _ }) => {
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

pub async fn observe_project(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<ProjectObservation, NEVec<DockerError>> {
    let request = network(project);
    let prefix = regex_syntax::escape(&format!("{}.", request.name));
    let listing = async |key: &str, values: Vec<String>| {
        let options = ListContainersOptions { all: true, filters: Some(filters(key, values)), ..ListContainersOptions::default() };
        docker.list_containers(Some(options)).await.map_err(DockerError::from)
    };
    let inspections = async {
        let labelled = listing("label", request.labels.into_iter().flatten().map(|(key, value)| format!("{key}={value}")).collect()).await;
        let ids = iter::once(labelled).flatten_ok().map(|held| identified(&held?).map(str::to_owned));
        let outcomes = stream::iter(ids).map(async |id| inspect_container(docker, &id?).await).buffer_unordered(bound.get()).filter_map(async |outcome| outcome.transpose());
        outcomes.collect::<Vec<_>>().await.into_iter().collect::<Validated<Vec<_>, _>>()
    };
    let (named, volumes) = (listing("name", vec![format!("^/{prefix}")]), listed_volumes(docker, filters("name", vec![format!("^{prefix}")])));
    let (inspections, named, networks, volumes) = future::join4(inspections, named, docker.list_networks(None::<ListNetworksOptions>), volumes).await;
    let networks = Validated::from(networks.map_err(DockerError::from));
    let observed = inspections.map4(Validated::from(named), networks, Validated::from(volumes), |containers, listed, networks, volumes| ProjectObservation { containers, networks, listed, volumes });
    observed.ok()
}

pub async fn changed(docker: &Docker, change: Change) -> Result<(), NEVec<DockerError>> {
    let undone = async |container: &str, outcome: Result<(), DockerError>| match outcome {
        Ok(()) => Ok(()),
        Err(failure) => Validated::<(), _>::fail(failure).map2(Validated::from(discarded(docker, container).await), |(), ()| ()).ok(),
    };
    let made = async |container: &str, wanted: &Wanted| -> Result<(), NEVec<DockerError>> {
        let options = CreateContainerOptions { name: Some(container.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id: _, warnings } = docker.create_container(Some(options), wanted.body.clone()).await.map_err(DockerError::from)?;
        warned(container, warnings);
        let uploaded = async {
            if wanted.uploads.is_empty() {
                return Ok(());
            }
            let archive = archived(wanted.uploads.iter().map(|Upload { path, uid, gid, bytes }| (path.trim_start_matches('/'), 0o600, *uid, *gid, bytes.expose_secret())))?;
            let root = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
            Ok::<_, DockerError>(docker.upload_to_container(container, Some(root), body_full(archive.into())).await?)
        };
        undone(container, uploaded.await).await
    };
    let removed = async |container: &str| -> Result<(), DockerError> {
        let Some(held) = inspect_container(docker, container).await? else { return Ok(()) };
        let stop = held.config.and_then(|config| config.stop_timeout).map_or(0, |seconds| seconds.max(0).cast_unsigned());
        gone(docker.clone().with_timeout(docker.timeout() + Duration::from_secs(stop)).stop_container(container, None).await)?;
        discarded(docker, container).await
    };
    let swapped = async |beside: &str, wanted: &Wanted| -> Result<(), DockerError> {
        removed(&wanted.name).await?;
        Ok(docker.rename_container(beside, RenameContainerOptions { name: wanted.name.clone() }).await?)
    };
    let begun = async |wanted: &Wanted| -> Result<(), NEVec<DockerError>> {
        if !wanted.started {
            return Ok(());
        }
        undone(&wanted.name, docker.start_container(&wanted.name, None).await.map_err(DockerError::from)).await?;
        ready(docker, wanted).await
    };
    match change {
        Change::CreateNetwork(request) => {
            let name = request.name.clone();
            let NetworkCreateResponse { id: _, warning } = docker.create_network(request).await.map_err(DockerError::from)?;
            warned(&name, [warning]);
            Ok(())
        }
        Change::RemoveNetwork { name } => Ok(gone(docker.remove_network(&name).await).map(drop)?),
        Change::CreateVolume { name, body } => {
            docker.create_volume(VolumeCreateRequest { name: Some(name), ..body }).await.map_err(DockerError::from)?;
            Ok(())
        }
        Change::Create(wanted) => {
            made(&wanted.name, &wanted).await?;
            begun(&wanted).await
        }
        Change::Recreate(wanted) => {
            let held = inspect_container(docker, &wanted.name).await?;
            let id = held.map(|container| container.id.ok_or_else(|| DockerError::Unanswered { subject: wanted.name.clone() })).transpose()?;
            let Some(id) = id else {
                made(&wanted.name, &wanted).await?;
                return begun(&wanted).await;
            };
            let beside = format!("{}_{}", id.get(..12).unwrap_or(&id), wanted.name);
            discarded(docker, &beside).await?;
            made(&beside, &wanted).await?;
            undone(&beside, swapped(&beside, &wanted).await).await?;
            begun(&wanted).await
        }
        Change::Update { name, body } => Ok(docker.update_container(&name, body).await.map_err(DockerError::from)?),
        Change::Unchanged { name: _ } => Ok(()),
        Change::Remove { name } => Ok(removed(&name).await?),
    }
}
