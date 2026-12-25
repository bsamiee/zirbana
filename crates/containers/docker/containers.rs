pub mod comparison;
pub mod connections;
pub mod exec;
pub mod files;
pub mod health;
pub mod helpers;
pub mod ports;

use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::container::StartContainerResult;
use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
    MountVolumeOptions, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum, Volume,
};
use bollard::query_parameters::{CreateContainerOptions, ListContainersOptions, RemoveContainerOptions, RenameContainerOptions, WaitContainerOptions};
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::Serialize;
use uuid::Uuid;
use zirbana_registry::{PinnedImage, canonical_digest, sha256};

use self::comparison::{fields, inherited, variable};
use self::files::{Upload, UploadChange};
use self::health::Probe;
use self::ports::{PublishedPort, publish};
use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, found};
use crate::projects::plan::Resource;
use crate::projects::replacement::Retention;
use crate::projects::{Label, Project, filters, warn};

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
    #[must_use]
    pub fn service(project: &Project, alias: &str, image: PinnedImage, ports: &[(NonZero<u16>, Option<NonZero<u16>>)], body: ContainerCreateBody) -> Self {
        let network = project.network().name;
        let host = body.host_config.unwrap_or_default();
        let joined = host.network_mode.as_ref().is_none_or(|mode| *mode == network).then(|| {
            let endpoint = EndpointSettings { aliases: Some(vec![alias.to_owned()]), ..EndpointSettings::default() };
            NetworkingConfig { endpoints_config: Some(HashMap::from([(network.clone(), endpoint)])) }
        });
        let on_loopback = |&(container, port): &(NonZero<u16>, Option<NonZero<u16>>)| PublishedPort::tcp(container, Ipv4Addr::LOCALHOST.into(), port);
        let bindings = host.port_bindings.unwrap_or_else(|| publish(ports.iter().map(on_loopback)));
        let restart = (host.auto_remove != Some(true)).then(|| RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), ..RestartPolicy::default() });
        let rotated = HostConfigLogConfig { typ: Some("local".to_owned()), config: None };
        let host = HostConfig {
            network_mode: host.network_mode.or(Some(network)),
            port_bindings: (!bindings.is_empty()).then_some(bindings),
            restart_policy: host.restart_policy.or(restart),
            log_config: host.log_config.or(Some(rotated)),
            ..host
        };
        let body = ContainerCreateBody { networking_config: body.networking_config.or(joined), host_config: Some(host), ..body };
        let probe = Probe { port: ports.first().map(|&(container, _)| container), .. };
        Self { project: project.clone(), name: project.container_name(alias), identity: alias.to_owned(), image, body, probe, .. }
    }

    pub fn labels(&self) -> Result<HashMap<String, String>, DockerError> {
        let digests = fields(&self.image.digest, &self.request())?.into_iter().map(|(field, value)| Ok((field, fingerprint(&value)?))).collect::<Result<BTreeMap<_, _>, DockerError>>()?;
        let namespace = &self.project.namespace;
        let uploads = self
            .uploads
            .iter()
            .map(|Upload { path, mode, uid, gid, bytes, on_change, .. }| (path, mode, uid, gid, (*on_change == UploadChange::Recreate).then(|| sha256(bytes.expose_secret()).digest().to_owned())))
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

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> { [Some(&self.name), self.replaces.as_ref()].into_iter().flatten() }

    pub(crate) fn networks(&self) -> impl Iterator<Item = (&String, &EndpointSettings)> { self.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten()) }

    pub fn volumes(&self) -> impl Iterator<Item = &str> {
        let mounts = self.body.host_config.iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
        mounts.filter_map(|mount: &Mount| mount.source.as_deref()).unique()
    }

    pub(crate) fn is_temporary(&self) -> bool {
        let expires = self.project.namespace.value(self.body.labels.as_ref(), Label::Time).is_some();
        self.project.owner.is_some() || expires || auto_removes(self.body.host_config.as_ref())
    }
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

    pub(crate) async fn container_body(&self, spec: &ContainerSpec) -> Result<(ContainerCreateBody, Vec<Mount>), DockerError> {
        let image = self.acquire(&spec.image, None).await?;
        let (id, config, request) = (image.id.to_string(), image.config.unwrap_or_default(), spec.request());
        let check = spec.probe.asked([&request.healthcheck, &config.healthcheck].into_iter().flatten(), config.shell.as_deref());
        self.acquire_probe(check.as_ref()).await?;
        let inherited = (spec.project.namespace.key(Label::Inherited), fingerprint(&inherited(config.env.as_deref(), request.env.as_deref()))?);
        let labels = spec.labels()?.into_iter().chain([inherited]).collect();
        let recorded = |entry: String| match spec.provenance.variables.get_key_value(variable(&entry)) {
            Some((name, value)) => format!("{name}={value}"),
            None => entry,
        };
        let env = request.env.map(|env| env.into_iter().map(recorded).collect());
        let paths = iter::chain(config.volumes.into_iter().flatten(), request.volumes.iter().flatten().cloned()).unique_by(|path| Path::new(path).to_owned()).collect();
        let storage = self.storage(spec, paths).await?;
        Ok((ContainerCreateBody { image: Some(id), labels: Some(labels), env, ..request }, storage))
    }

    async fn storage(&self, spec: &ContainerSpec, paths: Vec<String>) -> Result<Vec<Mount>, DockerError> {
        let ContainerSpec { project, identity, .. } = spec;
        if spec.is_temporary() || paths.is_empty() {
            return Ok(paths.into_iter().map(|path| Mount { typ: Some(MountType::VOLUME), target: Some(path), ..Mount::default() }).collect());
        }
        let made = project.volume_labels(identity);
        let own = filters("label", made.iter().map(|(key, value)| format!("{key}={value}")).collect());
        let free = self.volumes(own.into_iter().chain(filters("dangling", vec!["true".to_owned()])).collect()).await?;
        let stores = |held: &Volume, path: &str| project.namespace.value(Some(&held.labels), Label::Path).map(Path::new) == Some(Path::new(path));
        let mounted = paths.into_iter().map(|path| {
            let earlier = free.iter().filter(|held| stores(held, &path)).max_by(|left, right| left.created_at.cmp(&right.created_at));
            let source = earlier.map_or_else(|| project.container_name(Uuid::new_v4().simple()), |held| held.name.clone());
            let labels = made.clone().into_iter().chain(project.namespace.keyed([(Label::Path, &path)])).collect();
            let volume_options = Some(MountVolumeOptions { labels: Some(labels), ..MountVolumeOptions::default() });
            Mount { typ: Some(MountType::VOLUME), source: Some(source), target: Some(path), volume_options, ..Mount::default() }
        });
        Ok(mounted.collect())
    }

    pub(crate) async fn create_named(&self, spec: &ContainerSpec, name: &str, body: ContainerCreateBody) -> Result<String, DockerError> {
        let checking = spec.volumes().map(async |volume| match self.volume(volume).await? {
            Some(held) => spec.project.conflict(Some(&held.labels), ConflictOwner::Volume).map_or(Ok(()), |owner| Err(DockerError::from(Conflict { name: volume.to_owned(), owner }))),
            None => Err(DockerError::InputChanged { resource: Resource::Volume(volume.to_owned()) }),
        });
        future::join_all(checking).await.into_iter().collect::<Result<(), _>>()?;
        let stated = body.labels.clone().unwrap_or_default();
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let created = self.api().create_container(Some(options), body).await;
        let recovered = |held: &ContainerInspectResponse| {
            let is_unstarted = held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::CREATED);
            let is_requested = is_unstarted && labels(held).is_some_and(|held| stated.iter().all(|(key, value)| held.get(key) == Some(value)));
            held.id.clone().filter(|_| is_requested).map(|id| ContainerCreateResponse { id, warnings: Vec::new() })
        };
        let ContainerCreateResponse { id, warnings } = self.recovering("create container", name, created, recovered).await?;
        warn(name, warnings);
        Ok(id)
    }

    pub async fn rename(&self, id: &str, name: &str) -> Result<(), DockerError> {
        let renamed = self.api().rename_container(id, RenameContainerOptions { name: name.to_owned() }).await;
        self.recovering("rename container", id, renamed, |held| (name_of(held) == Some(name)).then_some(())).await
    }

    pub async fn launch(&self, container: &str) -> Result<StartContainerResult, DockerError> {
        let started = self.api().start_container(container, None).await;
        self.recovering("start container", container, started, |held| is_running(held).then_some(StartContainerResult::Started)).await
    }

    async fn recovering<T>(&self, operation: &'static str, container: &str, answer: Result<T, Error>, recovered: impl FnOnce(&ContainerInspectResponse) -> Option<T>) -> Result<T, DockerError> {
        match answer {
            Ok(done) => Ok(done),
            Err(refused) => {
                let held = self.container(container).await.ok().flatten();
                let subject = held.as_ref().and_then(name_of).unwrap_or(container);
                held.as_ref().and_then(recovered).ok_or_else(|| DockerError::operation(operation, subject)(refused))
            }
        }
    }

    pub async fn stop(&self, container: &str) -> Result<(), DockerError> { found(self.api().stop_container(container, None).await).map(drop) }
}

// --- [REMOVAL]

impl Docker {
    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(held) = self.container(container).await? else { return Ok(()) };
        let (docker, id, volumes) = (self.clone(), id_of(&held)?.to_owned(), self.anonymous_volumes(&held).await?);
        self.stop(&id).await?;
        let removing = async move {
            docker.remove(&id).await?;
            let removed = future::join_all(volumes.iter().map(async |volume| match docker.remove_volume(volume).await {
                Err(in_use) if in_use.status() == Some(409) => Ok(()),
                removed => removed,
            }));
            removed.await.into_iter().collect::<Result<(), DockerError>>()
        };
        self.finishing(Box::pin(removing)).await
    }

    pub(crate) async fn stop_and_retire(&self, container: &str, carried: &BTreeSet<String>) -> Result<(), DockerError> {
        let Some(held) = self.container(container).await? else { return Ok(()) };
        let volumes = mounted_volumes(&held).filter(|volume| !carried.contains(*volume)).collect::<Vec<_>>();
        self.stop(container).await?;
        self.remove_with(container, false).await?;
        let standing = future::join_all(volumes.iter().map(|volume| self.volume(volume))).await;
        let left = iter::zip(&volumes, standing).filter(|(_, found)| !matches!(found, Ok(None))).map(|(volume, _)| volume).join(" ");
        if !left.is_empty() {
            tracing::warn!(container = name_of(&held), volumes = left, "the new version stores elsewhere, so these volumes keep what the previous one stored until `docker volume rm` removes them");
        }
        Ok(())
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> { self.remove_with(container, true).await }

    async fn remove_with(&self, container: &str, volumes: bool) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: volumes, ..RemoveContainerOptions::default() };
        match self.api().remove_container(container, Some(options.clone())).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => {
                match self.wait_exit(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).await {
                    Err(gone) if gone.status() == Some(404) => Ok(()),
                    ended => {
                        ended?;
                        found(self.api().remove_container(container, Some(options)).await).map(drop)
                    }
                }
            }
            removal => found(removal).map(drop),
        }
    }

    async fn anonymous_volumes(&self, held: &ContainerInspectResponse) -> Result<Vec<String>, DockerError> {
        let volumes = future::join_all(mounted_volumes(held).map(|name| self.volume(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(volumes.into_iter().flatten().filter(|volume| volume.labels.contains_key(ANONYMOUS)).map(|volume| volume.name).collect())
    }
}

fn fingerprint(value: &impl Serialize) -> Result<String, DockerError> { Ok(canonical_digest(value)?.digest().to_owned()) }

// --- [INSPECTION]

#[must_use]
pub fn labels(held: &ContainerInspectResponse) -> Option<&HashMap<String, String>> { held.config.as_ref()?.labels.as_ref() }

#[must_use]
pub fn name_of(held: &ContainerInspectResponse) -> Option<&str> { held.name.as_deref().map(|name| name.trim_start_matches('/')) }

pub fn names(held: &ContainerSummary) -> impl Iterator<Item = &str> { held.names.iter().flatten().map(|name| name.trim_start_matches('/')) }

pub(crate) fn mounted_volumes(held: &ContainerInspectResponse) -> impl Iterator<Item = &str> {
    held.mounts.iter().flatten().filter(|mount| mount.typ.as_deref() == Some("volume")).filter_map(|mount| mount.name.as_deref()).unique()
}

pub fn id_of(held: &ContainerInspectResponse) -> Result<&str, DockerError> { held.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", name_of(held).unwrap_or_default()))) }

pub(crate) fn summary_id(held: &ContainerSummary) -> Result<&str, DockerError> { held.id.as_deref().ok_or_else(|| DockerError::missing(format!("ID of container {}", names(held).format(", ")))) }

pub fn instant(subject: &str, stated: Option<&str>) -> Result<Option<Timestamp>, DockerError> {
    let stated = stated.filter(|text| !text.is_empty()).map(str::parse::<Timestamp>).transpose();
    Ok(stated.map_err(|source| DockerError::malformed(subject, source))?.filter(|at| *at > Timestamp::UNIX_EPOCH))
}

#[must_use]
pub fn is_running(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true)) }

pub(crate) fn is_active(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true)) }

#[must_use]
pub fn has_ended(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    let stays_ended = match policy {
        None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY) => true,
        Some(RestartPolicyNameEnum::ON_FAILURE) => has_succeeded(held),
        Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED) => false,
    };
    stays_ended && held.state.as_ref().and_then(|state| state.status) == Some(ContainerStateStatusEnum::EXITED)
}

#[must_use]
pub fn is_completed(held: &ContainerInspectResponse) -> bool { has_ended(held) && has_succeeded(held) }

fn has_succeeded(held: &ContainerInspectResponse) -> bool { held.state.as_ref().and_then(|state| state.exit_code) == Some(0) }

pub(crate) fn auto_removes(host: Option<&HostConfig>) -> bool { host.is_some_and(|host| host.auto_remove == Some(true)) }
