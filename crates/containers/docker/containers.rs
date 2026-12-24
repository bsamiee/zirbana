pub mod comparison;
pub mod exec;
pub mod files;
pub mod health;
mod logs;
pub mod ports;
pub mod temporary;

use core::fmt;
use std::collections::{BTreeMap, HashMap};

use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, EndpointSettings, HostConfig, Mount, MountType,
    RestartPolicyNameEnum,
};
use bollard::query_parameters::{CreateContainerOptions, ListContainersOptions, RemoveContainerOptions, RemoveVolumeOptions, RenameContainerOptions, WaitContainerOptions};
use futures::{TryStreamExt, future};
use hmac_sha256::Hash;
use itertools::Itertools;
use secrecy::ExposeSecret;
use serde::Serialize;
use tokio::sync::RwLock;

use self::comparison::{digests, inherited};
use self::files::{Upload, UploadChange};
use self::health::Probe;
use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::images::ImageReference;
use crate::projects::plan::{Inputs, Resource};
use crate::projects::{Label, Project, warn};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct ContainerSpec {
    pub project: Project,
    pub name: String,
    pub identity: String,
    pub image: ImageReference,
    pub body: ContainerCreateBody,
    pub started: bool = true,
    pub probe: Probe = Probe { .. },
    pub uploads: Vec<Upload> = Vec::new(),
}

impl fmt::Debug for ContainerSpec {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { project, name, identity, image, body, started, probe, uploads } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", pair.split_once('=').map_or(pair.as_str(), |(variable, _)| variable))).collect());
        let body = ContainerCreateBody { env, ..body.clone() };
        out.debug_struct("ContainerSpec")
            .field("project", project)
            .field("name", name)
            .field("identity", identity)
            .field("image", image)
            .field("body", &body)
            .field("started", started)
            .field("probe", probe)
            .field("uploads", uploads)
            .finish()
    }
}

impl ContainerSpec {
    pub fn labels(&self) -> Result<HashMap<String, String>, DockerError> { self.labels_with(&digests(&self.image.name, &self.body)?) }

    pub(super) fn labels_with(&self, config: &BTreeMap<String, String>) -> Result<HashMap<String, String>, DockerError> {
        let namespace = &self.project.namespace;
        let uploads = self
            .uploads
            .iter()
            .map(|Upload { path, mode, uid, gid, bytes, on_change }| {
                let contents = (*on_change == UploadChange::Recreate).then(|| hex::encode(Hash::hash(bytes.expose_secret())));
                (path, mode, uid, gid, contents)
            })
            .collect::<Vec<_>>();
        let derived = [
            (Label::Name, self.identity.clone()),
            (Label::ConfigHash, serde_json::to_string(config)?),
            (Label::Image, self.image.digest.to_string()),
            (Label::Readiness, serde_json::to_string(&self.probe)?),
        ];
        let uploaded = (!uploads.is_empty()).then(|| fingerprint(&uploads).map(|hash| (Label::Uploads, hash))).transpose()?;
        let derived = derived.into_iter().chain(uploaded).map(|(label, value)| (namespace.key(label), value));
        Ok(self.body.labels.iter().flatten().map(|(key, value)| (key.clone(), value.clone())).chain(self.project.labels()).chain(derived).collect())
    }

    pub(crate) fn networks(&self) -> impl Iterator<Item = (&String, &EndpointSettings)> { self.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LIFECYCLE]

impl Docker {
    pub(crate) async fn containers(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<ContainerSummary>, DockerError> {
        Ok(self.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() })).await?)
    }

    pub async fn container(&self, name: &str) -> Result<Option<ContainerInspectResponse>, DockerError> { found(self.api().inspect_container(name, None).await) }

    pub async fn create(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let inputs = RwLock::default();
        let (body, _) = self.container_body(spec, &inputs).await?;
        self.create_named(spec, &spec.name, body, |_| false, &inputs).await
    }

    pub(crate) async fn container_body(&self, spec: &ContainerSpec, inputs: &RwLock<Inputs>) -> Result<(ContainerCreateBody, Vec<String>), DockerError> {
        let pins =
            future::join_all(spec.networks().map(async |(network, endpoint)| Ok::<_, DockerError>((network.as_str(), self.network_pin(network, endpoint.network_id.as_deref(), inputs).await?))));
        let (image, pinned) = future::join(self.image_for(&spec.image), pins).await;
        let (image, mut pinned) = (image?, pinned.into_iter().collect::<Result<HashMap<_, _>, _>>()?);
        let (environment, volumes) = image.config.map_or_default(|config| (config.env, config.volumes.unwrap_or_default()));
        let id = image.id.to_string();
        let extra = [(Label::ImageId, id.clone()), (Label::Inherited, fingerprint(&inherited(environment.as_deref(), spec.body.env.as_deref()))?)];
        let labels = spec.labels()?.into_iter().chain(extra.map(|(label, value)| (spec.project.namespace.key(label), value))).collect();
        let mut body = ContainerCreateBody { image: Some(id), labels: Some(labels), ..spec.body.clone() };
        for (network, endpoint) in body.networking_config.iter_mut().flat_map(|config| config.endpoints_config.iter_mut().flat_map(HashMap::iter_mut)) {
            endpoint.network_id = pinned.remove(network.as_str());
        }
        Ok((body, volumes))
    }

    pub(crate) async fn create_named(
        &self,
        spec: &ContainerSpec,
        name: &str,
        body: ContainerCreateBody,
        is_inherited: impl Fn(&Mount) -> bool,
        inputs: &RwLock<Inputs>,
    ) -> Result<String, DockerError> {
        let volumes = volume_mounts(&body).filter_map(|mount| Some((mount.source.as_deref()?, is_inherited(mount)))).unique();
        let checked = future::join_all(volumes.map(async |(volume, inherited)| {
            let missing = || DockerError::InputChanged { resource: Resource::Volume(volume.to_owned()) };
            let held = self.volume(volume).await?.ok_or_else(missing)?;
            (inherited || owns_volume(spec, &held.labels)).ok_or_else(|| Conflict { name: volume.to_owned(), owner: ConflictOwner::Volume })?;
            inputs.read().await.preserves(&held).ok_or_else(missing)
        }));
        checked.await.into_iter().try_for_each(core::convert::identity)?;
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let ContainerCreateResponse { id, warnings } = self.api().create_container(Some(options), body).await?;
        warn(name, warnings);
        Ok(id)
    }

    pub async fn rename(&self, id: &str, name: &str) -> Result<(), DockerError> {
        match self.api().rename_container(id, RenameContainerOptions { name: name.to_owned() }).await {
            Ok(()) => Ok(()),
            Err(source) => match self.container(id).await {
                Ok(Some(held)) if held.id.as_deref() == Some(id) && name_of(&held) == Some(name) => Ok(()),
                _ => Err(source.into()),
            },
        }
    }

    pub(crate) async fn launch(&self, id: &str) -> Result<StartContainerResult, DockerError> { Ok(self.api().start_container(id, None).await?) }

    pub(crate) async fn update(&self, id: &str, body: ContainerUpdateBody) -> Result<(), DockerError> { Ok(self.api().update_container(id, body).await?) }

    pub async fn stop(&self, container: &str) -> Result<(), DockerError> { found(self.api().stop_container(container, None).await).map(drop) }

    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        match self.container(container).await? {
            Some(held) => self.stop_and_remove_held(&held).await,
            None => Ok(()),
        }
    }

    async fn stop_and_remove_held(&self, held: &ContainerInspectResponse) -> Result<(), DockerError> {
        const ANONYMOUS: &str = "com.docker.volume.anonymous";
        let id = id_of(held)?;
        self.stop(id).await?;
        self.remove(id).await?;
        let mounts = held.mounts.iter().flatten().filter(|mount| mount.typ.as_deref().is_none_or(|kind| kind == "volume")).filter_map(|mount| mount.name.as_deref()).unique();
        let removed = future::join_all(mounts.map(async |name| match self.volume(name).await? {
            Some(volume) if volume.labels.contains_key(ANONYMOUS) => match found(self.api().remove_volume(name, None::<RemoveVolumeOptions>).await) {
                Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 409, .. })) => Ok(()),
                removed => removed.map(drop),
            },
            _ => Ok(()),
        }));
        removed.await.into_iter().try_for_each(core::convert::identity)
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() };
        match self.api().remove_container(container, Some(options.clone())).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => {
                let ended = self.api().wait_container(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).try_for_each(async |_| Ok(())).await;
                found(ended.or_else(|refusal| match refusal {
                    Error::DockerContainerWaitError { .. } => Ok(()),
                    other => Err(other),
                }))?;
                found(self.api().remove_container(container, Some(options)).await).map(drop)
            }
            removal => found(removal).map(drop),
        }
    }

    pub async fn remove_owned_container(&self, project: &Project, id: &str) -> Result<(), DockerError> {
        match self.container(id).await? {
            None => Ok(()),
            Some(held) if held.id.as_deref() == Some(id) && project.owns(labels(&held)) && project.label(labels(&held), Label::Session).is_none() => self.remove_held_confirmed(&held, id).await,
            Some(held) => Err(Conflict { name: id.to_owned(), owner: ConflictOwner::Container(held.id) }.into()),
        }
    }

    pub(crate) async fn remove_confirmed(&self, id: &str) -> Result<(), DockerError> {
        match self.container(id).await? {
            Some(held) if held.id.as_deref() == Some(id) => self.remove_held_confirmed(&held, id).await,
            Some(_) | None => Ok(()),
        }
    }

    async fn remove_held_confirmed(&self, held: &ContainerInspectResponse, id: &str) -> Result<(), DockerError> {
        self.stop_and_remove_held(held).await?;
        self.container(id).await?.is_none_or(|remaining| remaining.id.as_deref() != Some(id)).ok_or_else(|| DockerError::NotRemoved { subject: id.to_owned() })
    }
}

pub(crate) fn volume_mounts(body: &ContainerCreateBody) -> impl Iterator<Item = &Mount> {
    body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME))
}

pub(crate) fn owns_volume(spec: &ContainerSpec, labels: &HashMap<String, String>) -> bool { spec.project.shares(Some(labels)) && spec.project.label(Some(labels), Label::Name) == Some(&spec.identity) }

fn fingerprint(value: &impl Serialize) -> Result<String, DockerError> {
    let mut value = serde_json::to_value(value)?;
    value.sort_all_objects();
    Ok(hex::encode(Hash::hash(&serde_json::to_vec(&value)?)))
}

// --- [INSPECTION]

#[must_use]
pub fn labels(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

#[must_use]
pub fn name_of(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

pub fn id_of(held: &ContainerInspectResponse) -> Result<&str, DockerError> { held.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", name_of(held).unwrap_or_default()))) }

pub(crate) fn summary_id(held: &ContainerSummary) -> Result<&str, DockerError> {
    held.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", held.names.as_deref().unwrap_or_default().join(", "))))
}

#[must_use]
pub fn is_running(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true)) }

pub(crate) fn is_active(held: &ContainerInspectResponse) -> bool {
    held.state.as_ref().is_some_and(|state| state.running == Some(true) || state.restarting == Some(true) || state.paused == Some(true))
}

#[must_use]
pub fn is_completed(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()).and_then(|restart| restart.name);
    matches!(policy, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))
        && held.state.as_ref().is_some_and(|state| state.status == Some(ContainerStateStatusEnum::EXITED) && state.exit_code == Some(0))
}

pub(crate) fn auto_removes(host: Option<&HostConfig>) -> bool { host.is_some_and(|host| host.auto_remove == Some(true)) }
