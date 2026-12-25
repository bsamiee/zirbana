pub mod comparison;
pub mod connections;
pub mod exec;
pub mod files;
pub mod health;
pub mod helpers;
pub mod ports;

use core::fmt;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, EndpointSettings, HostConfig, Mount, MountType, RestartPolicyNameEnum,
};
use bollard::query_parameters::{CreateContainerOptions, ListContainersOptions, RemoveContainerOptions, RenameContainerOptions, WaitContainerOptions};
use futures::{TryStreamExt, future};
use hmac_sha256::Hash;
use itertools::Itertools;
use secrecy::ExposeSecret;
use serde::Serialize;
use zirbana_registry::PinnedImage;

use self::comparison::{fields, inherited, variable};
use self::files::{Upload, UploadChange};
use self::health::Probe;
use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::projects::plan::Resource;
use crate::projects::replacement::Retention;
use crate::projects::{Label, Project, warn};

// --- [VALUES] --------------------------------------------------------------------------

const ANONYMOUS: &str = "com.docker.volume.anonymous";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq)]
pub struct ContainerSpec {
    pub project: Project,
    pub name: String,
    pub identity: String,
    pub image: PinnedImage,
    pub body: ContainerCreateBody,
    pub started: bool = true,
    pub probe: Probe = Probe { .. },
    pub uploads: Vec<Upload> = Vec::new(),
    pub drain: Duration = Duration::from_secs(10),
    pub retention: Retention = Retention::Remove,
    pub replaces: Option<String> = None,
    pub provenance: Provenance = Provenance { .. },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provenance {
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
    pub variables: BTreeMap<String, String> = BTreeMap::new(),
}

impl fmt::Debug for ContainerSpec {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { project, name, identity, image, body, started, probe, uploads, drain, retention, replaces, provenance } = self;
        let env = body.env.as_ref().map(|env| env.iter().map(|pair| format!("{}=[REDACTED]", variable(pair))).collect());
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
            .field("drain", drain)
            .field("retention", retention)
            .field("replaces", replaces)
            .field("provenance", provenance)
            .finish()
    }
}

impl ContainerSpec {
    pub fn labels(&self) -> Result<HashMap<String, String>, DockerError> {
        let digests = fields(&self.image.digest, &self.request())?.into_iter().map(|(field, value)| Ok((field, fingerprint(&value)?))).collect::<Result<BTreeMap<_, _>, DockerError>>()?;
        let namespace = &self.project.namespace;
        let uploads = self
            .uploads
            .iter()
            .map(|Upload { path, mode, uid, gid, bytes, on_change, .. }| (path, mode, uid, gid, (*on_change == UploadChange::Recreate).then(|| hex::encode(Hash::hash(bytes.expose_secret())))))
            .collect::<Vec<_>>();
        let uploaded = (!uploads.is_empty()).then(|| fingerprint(&uploads).map(|hash| (Label::Uploads, hash))).transpose()?;
        let derived = [
            (Label::Name, self.identity.clone()),
            (Label::ConfigHash, serde_json::to_string(&digests)?),
            (Label::Readiness, serde_json::to_string(&self.probe)?),
            (Label::Drain, self.drain.as_millis().to_string()),
        ];
        let derived = namespace.keyed(derived.into_iter().chain(uploaded));
        let stated = self.provenance.labels.clone().into_iter().chain(self.body.labels.clone().into_iter().flatten());
        Ok(stated.chain(self.project.labels()).chain(derived).collect())
    }

    pub(crate) fn request(&self) -> ContainerCreateBody { ContainerCreateBody { healthcheck: Some(self.probe.health(self.body.healthcheck.as_ref())), ..self.body.clone() } }

    pub(crate) fn networks(&self) -> impl Iterator<Item = (&String, &EndpointSettings)> { self.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten()) }

    pub(crate) fn volumes(&self) -> impl Iterator<Item = &str> {
        let mounts = self.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
        mounts.filter_map(|mount: &Mount| mount.source.as_deref()).unique()
    }

    pub(crate) fn owns_volume(&self, labels: &HashMap<String, String>) -> bool { self.project.shares(Some(labels)) && self.project.namespace.value(Some(labels), Label::Name) == Some(&self.identity) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LIFECYCLE]

impl Docker {
    pub(crate) async fn containers(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<ContainerSummary>, DockerError> {
        Ok(self.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() })).await?)
    }

    pub async fn container(&self, name: &str) -> Result<Option<ContainerInspectResponse>, DockerError> { found(self.api().inspect_container(name, None).await) }

    pub async fn create(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let (body, _) = self.container_body(spec).await?;
        self.create_named(spec, &spec.name, body).await
    }

    pub(crate) async fn container_body(&self, spec: &ContainerSpec) -> Result<(ContainerCreateBody, Vec<String>), DockerError> {
        let (image, probed) = future::join(self.acquire(&spec.image, None), self.acquire_probe(&spec.probe)).await;
        let image = probed.and(image)?;
        let (environment, volumes) = image.config.map_or_default(|config| (config.env, config.volumes.unwrap_or_default()));
        let (id, request) = (image.id.to_string(), spec.request());
        let inherited = (spec.project.namespace.key(Label::Inherited), fingerprint(&inherited(environment.as_deref(), request.env.as_deref()))?);
        let labels = spec.labels()?.into_iter().chain([inherited]).collect();
        let recorded = |entry: String| match spec.provenance.variables.get_key_value(variable(&entry)) {
            Some((name, value)) => format!("{name}={value}"),
            None => entry,
        };
        let env = request.env.map(|env| env.into_iter().map(recorded).collect());
        Ok((ContainerCreateBody { image: Some(id), labels: Some(labels), env, ..request }, volumes))
    }

    pub(crate) async fn create_named(&self, spec: &ContainerSpec, name: &str, body: ContainerCreateBody) -> Result<String, DockerError> {
        let checked = future::join_all(spec.volumes().map(async |volume| {
            let held = self.volume(volume).await?.ok_or_else(|| DockerError::InputChanged { resource: Resource::Volume(volume.to_owned()) })?;
            spec.owns_volume(&held.labels).ok_or_else(|| Conflict { name: volume.to_owned(), owner: ConflictOwner::Volume })?;
            Ok::<_, DockerError>(())
        }));
        checked.await.into_iter().collect::<Result<(), _>>()?;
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

    pub async fn stop(&self, container: &str) -> Result<(), DockerError> { found(self.api().stop_container(container, None).await).map(drop) }

    pub(crate) async fn stop_and_retire(&self, container: &str, carried: &BTreeSet<String>) -> Result<(), DockerError> {
        let Some(held) = self.container(container).await? else { return Ok(()) };
        let own = held.mounts.iter().flatten().filter_map(|mount| mount.name.as_deref()).filter(|&name| !carried.contains(name));
        let own = future::join_all(own.map(async |name| Ok::<_, DockerError>(self.volume(name).await?.filter(|volume| volume.labels.contains_key(ANONYMOUS)).map(|volume| volume.name))));
        let left = own.await.into_iter().filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()?;
        if left.is_empty() {
            return self.stop_and_remove(container).await;
        }
        self.stop(container).await?;
        tracing::warn!(
            container = name_of(&held),
            volumes = left.join(" "),
            "the new version stores elsewhere, so these volumes keep what the previous one stored until `docker volume rm` removes them"
        );
        self.remove_with(container, false).await
    }

    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(held) = self.container(container).await? else { return Ok(()) };
        let id = id_of(&held)?.to_owned();
        self.stop(&id).await?;
        let mounts = held.mounts.into_iter().flatten().filter(|mount| mount.typ.as_deref().is_none_or(|kind| kind == "volume")).filter_map(|mount| mount.name).unique();
        let (docker, volumes) = (self.clone(), mounts.collect::<Vec<_>>());
        let removing = async move {
            docker.remove(&id).await?;
            let removed = future::join_all(volumes.iter().map(async |name| match docker.volume(name).await? {
                Some(volume) if volume.labels.contains_key(ANONYMOUS) => match docker.remove_volume(name).await {
                    Err(DockerError::Engine(Error::DockerResponseServerError { status_code: 409, .. })) => Ok(()),
                    removed => removed,
                },
                _ => Ok(()),
            }));
            removed.await.into_iter().collect::<Result<(), DockerError>>()
        };
        self.finishing(removing).await
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> { self.remove_with(container, true).await }

    async fn remove_with(&self, container: &str, volumes: bool) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: volumes, ..RemoveContainerOptions::default() };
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
}

fn fingerprint(value: &impl Serialize) -> Result<String, DockerError> { Ok(hex::encode(Hash::hash(&serde_jcs::to_vec(value)?))) }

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

pub(crate) fn is_active(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true)) }

#[must_use]
pub fn is_completed(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()).and_then(|restart| restart.name);
    matches!(policy, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY))
        && held.state.as_ref().is_some_and(|state| state.status == Some(ContainerStateStatusEnum::EXITED) && state.exit_code == Some(0))
}

pub(crate) fn auto_removes(host: Option<&HostConfig>) -> bool { host.is_some_and(|host| host.auto_remove == Some(true)) }
