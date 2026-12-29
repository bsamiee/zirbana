use core::{fmt, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType,
    MountVolumeOptions, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum, Volume,
};
use bollard::query_parameters::{CreateContainerOptions, KillContainerOptions, ListContainersOptions, RemoveContainerOptions, RenameContainerOptions, UploadToContainerOptions, WaitContainerOptions};
use bollard::{container::StartContainerResult, errors::Error};
use futures::future;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::{PinnedImage, sha256};

use self::comparison::{fingerprint, inherited, variable};
use self::files::{Contents, Upload, UploadChange};
use self::health::Probe;
use self::ports::{PublishedPort, publish};
use crate::client::Docker;
use crate::errors::{Conflict, ConflictOwner, DockerError, allow_missing};
use crate::networks::SharedNetwork;
use crate::projects::{Label, Project, filters, warn};
use crate::{projects::plan::Resource, projects::replacement::Retention};

// --- [MODULES] -------------------------------------------------------------------------

pub mod comparison;
pub mod connections;
pub mod events;
pub mod exec;
pub mod files;
pub mod health;
pub mod output;
pub mod pause;
pub mod ports;
#[cfg(feature = "ssh")]
pub mod relay;
mod revision;
pub mod supervision;
pub mod temporary;

// --- [VALUES] --------------------------------------------------------------------------

const ANONYMOUS_VOLUME_LABEL: &str = "com.docker.volume.anonymous";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct ContainerSpec {
    pub project: Project,
    pub name: String,
    pub identity: String,
    #[serde(with = "PinnedImage")]
    pub image: PinnedImage,
    pub body: ContainerCreateBody,
    pub started: bool = true,
    pub probe: Probe = Probe { .. },
    #[serde(with = "files")]
    pub uploads: Vec<Upload> = Vec::new(),
    pub reload: Reload = Reload::Signal(Signal::Hup),
    pub revision: Option<Revision> = None,
    pub drain: Duration = Duration::from_secs(10),
    pub retention: Retention = Retention::Remove,
    pub allow_extra_networks: bool = false,
    pub shared: BTreeSet<SharedNetwork> = BTreeSet::new(),
    pub existing_volumes: BTreeSet<String> = BTreeSet::new(),
    pub replaces: Option<String> = None,
    pub provenance: Provenance = Provenance { .. },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct Provenance {
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
    pub variables: BTreeMap<String, String> = BTreeMap::new(),
}

impl fmt::Debug for ContainerSpec {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { project, name, identity, image, body, started, probe, uploads, reload, revision, drain, retention, allow_extra_networks, shared, existing_volumes, replaces, provenance } = self;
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
            .field("reload", reload)
            .field("revision", revision)
            .field("drain", drain)
            .field("retention", retention)
            .field("allow_extra_networks", allow_extra_networks)
            .field("shared", shared)
            .field("existing_volumes", existing_volumes)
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
        let journal = project.journal.as_ref().map(|labels| HostConfigLogConfig {
            typ: Some("journald".to_owned()),
            config: Some(HashMap::from([("tag".to_owned(), format!("{}.{project}", project.namespace)), ("labels".to_owned(), labels.join(","))])),
        });
        let host = HostConfig {
            network_mode: host.network_mode.or(Some(network)),
            port_bindings: (!bindings.is_empty()).then_some(bindings),
            restart_policy: host.restart_policy.or(restart),
            log_config: journal.or(host.log_config).or(Some(rotated)),
            ..host
        };
        let body = ContainerCreateBody { networking_config: body.networking_config.or(joined), host_config: Some(host), ..body };
        let probe = Probe { port: ports.first().map(|&(container, _)| container), .. };
        Self { project: project.clone(), name: project.container_name(alias), identity: alias.to_owned(), image, body, probe, .. }
    }

    #[must_use]
    pub fn invocation(self, name: String, labels: impl IntoIterator<Item = (String, String)>) -> Self {
        let host_config = self.body.host_config.map(|host| HostConfig { auto_remove: None, restart_policy: None, ..host });
        let unnamed = |(network, endpoint)| (network, EndpointSettings { aliases: None, ..endpoint });
        let networking_config = self.body.networking_config.map(|config| NetworkingConfig { endpoints_config: config.endpoints_config.map(|endpoints| endpoints.into_iter().map(unnamed).collect()) });
        let labels = labels.into_iter().chain([(self.project.namespace.key(Label::Invocation), name.clone())]).collect();
        let body = ContainerCreateBody { labels: Some(labels), host_config, networking_config, ..self.body };
        Self { name: name.clone(), identity: name, body, ..self }
    }

    #[must_use]
    pub fn sharing(self, networks: impl IntoIterator<Item = SharedNetwork>) -> Self {
        networks.into_iter().fold(self, |mut spec, network| {
            let aliases = (network.owner == spec.project.name).then(|| vec![spec.name.clone()]);
            let endpoints = spec.body.networking_config.get_or_insert_default().endpoints_config.get_or_insert_default();
            endpoints.insert(network.name(&spec.project.namespace), EndpointSettings { aliases, ..EndpointSettings::default() });
            spec.shared.insert(network);
            spec
        })
    }

    pub fn labels(&self) -> Result<HashMap<String, String>, DockerError> {
        let namespace = &self.project.namespace;
        let file =
            |upload: &Upload| (upload.path.clone(), upload.mode, upload.owner.clone(), (upload.on_change == UploadChange::Recreate).then(|| sha256(upload.bytes.expose_secret()).digest().to_owned()));
        let files = self.uploads.iter().map(file).collect::<Vec<_>>();
        let settings = self.fields()?.into_iter().map(|(field, value)| fingerprint(&value).map(|digest| (field, digest)));
        let digests = settings.chain((!files.is_empty()).then(|| fingerprint(&files).map(|digest| ("Files".to_owned(), digest)))).collect::<Result<BTreeMap<_, _>, _>>()?;
        let derived = [
            (Label::Name, self.identity.clone()),
            (Label::ConfigHash, serde_json::to_string(&digests)?),
            (Label::Readiness, serde_json::to_string(&self.probe)?),
            (Label::Drain, self.drain.as_millis().to_string()),
        ];
        let revision = self.revision.as_ref().map(|revision| (Label::Revision, revision.digest.to_string()));
        let has_contents = self.revision.is_some() || !self.uploads.is_empty();
        let contents = has_contents.then(|| serde_json::to_string(&Contents::declared(self)).map(|contents| (Label::Contents, contents))).transpose()?;
        let derived = namespace.keyed(derived.into_iter().chain(revision).chain(contents));
        let stated = self.provenance.labels.clone().into_iter().chain(self.body.labels.clone().into_iter().flatten());
        Ok(stated.chain(self.project.labels()).chain(derived).collect())
    }

    pub(crate) fn request(&self) -> ContainerCreateBody { ContainerCreateBody { healthcheck: Some(self.probe.health(self.body.healthcheck.as_ref())), ..self.body.clone() } }

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> { [Some(&self.name), self.replaces.as_ref()].into_iter().flatten() }

    pub(crate) fn networks(&self) -> impl Iterator<Item = (&String, &EndpointSettings)> { self.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten()) }

    pub fn volumes(&self) -> impl Iterator<Item = &str> {
        let host = self.body.host_config.as_ref();
        let mounts = host.into_iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
        let binds = host.into_iter().flat_map(|host| host.binds.iter().flatten()).filter_map(|bind| bind.split_once(':').map(|(source, _)| source)).filter(|source| !Path::new(source).is_absolute());
        mounts.filter_map(|mount| mount.source.as_deref()).chain(binds).filter(|source| !source.is_empty()).unique()
    }

    pub(crate) fn is_temporary(&self) -> bool {
        let expires = self.project.namespace.value(self.body.labels.as_ref(), Label::Time).is_some();
        let invocation = self.project.namespace.value(self.body.labels.as_ref(), Label::Invocation).is_some();
        self.project.owner.is_some() || expires || invocation || auto_removes(self.body.host_config.as_ref())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [LIFECYCLE]

impl Docker {
    pub async fn containers(&self, filters: HashMap<String, Vec<String>>) -> Result<Vec<ContainerSummary>, DockerError> {
        Ok(self.api().list_containers(Some(ListContainersOptions { all: true, filters: Some(filters), ..ListContainersOptions::default() })).await?)
    }

    pub async fn running_containers(&self) -> Result<Vec<ContainerSummary>, DockerError> { Ok(self.api().list_containers(None::<ListContainersOptions>).await?) }

    pub async fn container(&self, name: &str) -> Result<Option<ContainerInspectResponse>, DockerError> { allow_missing(self.api().inspect_container(name, None).await) }

    pub async fn create(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let (body, _) = self.container_body(spec).await?;
        self.create_named(spec, &spec.name, body).await
    }

    pub(crate) async fn container_body(&self, spec: &ContainerSpec) -> Result<(ContainerCreateBody, Vec<Mount>), DockerError> {
        let image = self.acquire(&spec.image, None).await?;
        let (id, config, mut request) = (image.id.to_string(), image.config.unwrap_or_default(), spec.request());
        self.assign_ports(request.host_config.as_mut()).await?;
        let check = spec.probe.selected_check([&request.healthcheck, &config.healthcheck].into_iter().flatten(), config.shell.as_deref());
        self.acquire_probe(check.as_ref()).await?;
        let inherited = (spec.project.namespace.key(Label::Inherited), fingerprint(&inherited(config.env.as_deref(), request.env.as_deref()))?);
        let labels = spec.labels()?.into_iter().chain([inherited]).collect();
        let recorded = |entry: String| match spec.provenance.variables.get_key_value(variable(&entry)) {
            Some((name, value)) => format!("{name}={value}"),
            None => entry,
        };
        let env = request.env.map(|env| env.into_iter().map(recorded).collect());
        let kept = (!spec.is_temporary()).then(|| MountVolumeOptions { labels: Some(spec.project.volume_labels(&spec.identity)), ..MountVolumeOptions::default() });
        let paths = iter::chain(config.volumes.into_iter().flatten(), request.volumes.iter().flatten().cloned()).unique_by(|path| Path::new(path).to_owned());
        let source = || kept.as_ref().map(|_| spec.project.container_name(Uuid::new_v4().simple()));
        let storage = paths.map(|path| Mount { typ: Some(MountType::VOLUME), source: source(), target: Some(path), volume_options: kept.clone(), ..Mount::default() }).collect();
        Ok((ContainerCreateBody { image: Some(id), labels: Some(labels), env, ..request }, storage))
    }

    pub(crate) async fn create_named(&self, spec: &ContainerSpec, name: &str, body: ContainerCreateBody) -> Result<String, DockerError> {
        let inherited = body
            .host_config
            .iter()
            .flat_map(|host| host.mounts.iter().flatten())
            .filter(|mount| mount.typ == Some(MountType::VOLUME) && mount.volume_options.as_ref().and_then(|options| options.no_copy) == Some(true))
            .filter_map(|mount| mount.source.as_deref())
            .filter(|source| !source.is_empty());
        let checking = spec.volumes().chain(inherited).unique().map(async |volume| match self.volume(volume).await? {
            Some(held) if held.labels.contains_key(ANONYMOUS_VOLUME_LABEL) && !spec.volumes().any(|source| source == volume) => Ok(held),
            Some(held) => spec.project.conflict(Some(&held.labels), ConflictOwner::Volume).map_or(Ok(held), |owner| Err(DockerError::from(Conflict { name: volume.to_owned(), owner }))),
            None => Err(DockerError::InputChanged { resource: Resource::Volume(volume.to_owned()) }),
        });
        let volumes = future::join_all(checking).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let stated = body.labels.clone().unwrap_or_default();
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let created = self.api().create_container(Some(options), body).await;
        let recovered = |held: &ContainerInspectResponse| {
            let is_unstarted = status(held) == Some(ContainerStateStatusEnum::CREATED);
            let is_requested = is_unstarted && labels(held).is_some_and(|held| stated.iter().all(|(key, value)| held.get(key) == Some(value)));
            held.id.clone().filter(|_| is_requested).map(|id| ContainerCreateResponse { id, warnings: Vec::new() })
        };
        let ContainerCreateResponse { id, warnings } = self.recover_request("create container", name, created, recovered).await?;
        warn(name, warnings);
        let standing = future::join_all(volumes.iter().map(|volume| self.require_volume(volume))).await.into_iter().collect::<Result<(), _>>();
        match standing {
            Ok(()) => Ok(id),
            Err(failure) => DockerError::cleaned(Err(failure), self.remove_with(&id, true).await),
        }
    }

    pub async fn rename(&self, id: &str, name: &str) -> Result<(), DockerError> {
        let renamed = self.api().rename_container(id, RenameContainerOptions { name: name.to_owned() }).await;
        self.recover_request("rename container", id, renamed, |held| (name_of(held) == Some(name)).then_some(())).await
    }

    pub async fn launch(&self, container: &str) -> Result<StartContainerResult, DockerError> {
        let started = self.api().start_container(container, None).await;
        self.recover_request("start container", container, started, |held| is_running(held).then_some(StartContainerResult::Started)).await
    }

    async fn recover_request<T>(&self, operation: &'static str, container: &str, answer: Result<T, Error>, recovered: impl FnOnce(&ContainerInspectResponse) -> Option<T>) -> Result<T, DockerError> {
        match answer {
            Ok(done) => Ok(done),
            Err(refused) => {
                let held = self.container(container).await.ok().flatten();
                let subject = held.as_ref().and_then(name_of).unwrap_or(container);
                held.as_ref().and_then(recovered).ok_or_else(|| DockerError::operation(operation, subject)(refused))
            }
        }
    }

    pub async fn stop(&self, container: &str) -> Result<(), DockerError> { allow_missing(self.api().stop_container(container, None).await).map(drop) }

    pub async fn kill(&self, container: &str) -> Result<(), DockerError> {
        match self.api().kill_container(container, None).await {
            Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => Ok(()),
            killed => Ok(killed?),
        }
    }

    pub async fn signal(&self, container: &str, signal: Signal) -> Result<(), DockerError> {
        let options = KillContainerOptions { signal: format!("SIG{signal}") };
        self.api().kill_container(container, Some(options)).await.map_err(DockerError::operation("signal", container))
    }

    pub async fn restart(&self, container: &str) -> Result<(), DockerError> { self.api().restart_container(container, None).await.map_err(DockerError::operation("restart", container)) }
}

// --- [FILES]

impl Docker {
    pub async fn populate(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        if let Some(Revision { archive, .. }) = &spec.revision {
            let options = UploadToContainerOptions { path: "/".to_owned(), copy_uidgid: Some("true".to_owned()), ..UploadToContainerOptions::default() };
            self.extract(container, options, fs_err::tokio::File::open(archive).await?).await?;
        }
        self.upload(container, &spec.uploads).await
    }
}

// --- [REMOVAL]

impl Docker {
    pub async fn stop_and_remove(&self, container: &str) -> Result<(), DockerError> {
        let Some(current) = self.container(container).await? else { return Ok(()) };
        let (docker, id, (anonymous, _)) = (self.clone(), id_of(&current)?.to_owned(), self.volumes_of(&current).await?);
        let removing = async move {
            docker.stop(&id).await?;
            docker.remove_beside(&id, &anonymous).await
        };
        self.finishing(Box::pin(removing)).await
    }

    pub(crate) async fn retire(&self, container: &str) -> Result<(), DockerError> {
        let Some(former) = self.container(container).await? else { return Ok(()) };
        let (anonymous, named) = self.volumes_of(&former).await?;
        self.remove_beside(id_of(&former)?, &anonymous).await?;
        let names = named.into_iter().map(|volume| volume.name).collect::<Vec<_>>();
        if names.is_empty() {
            return Ok(());
        }
        let unused = iter::chain(filters("dangling", vec!["true".to_owned()]), filters("name", names.clone())).collect();
        let left = self.volumes(unused).await?.into_iter().map(|volume| volume.name).filter(|name| names.contains(name)).join(" ");
        if !left.is_empty() {
            tracing::warn!(container = name_of(&former), volumes = left, "the new version stores elsewhere, so these volumes keep what the previous one stored until `docker volume rm` removes them");
        }
        Ok(())
    }

    async fn remove_beside(&self, id: &str, anonymous: &[Volume]) -> Result<(), DockerError> {
        self.remove_with(id, true).await?;
        let removing = anonymous.iter().map(async |volume| match self.remove_observed_volume(volume).await {
            Err(in_use) if in_use.status() == Some(409) => Ok(()),
            removed => removed,
        });
        future::join_all(removing).await.into_iter().collect()
    }

    pub async fn remove(&self, container: &str) -> Result<(), DockerError> {
        match self.container(container).await? {
            Some(held) => self.remove_with(id_of(&held)?, true).await,
            None => Ok(()),
        }
    }

    pub async fn remove_stopped(&self, id: &str) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { v: true, ..RemoveContainerOptions::default() };
        allow_missing(self.api().remove_container(id, Some(options)).await).map(drop)
    }

    async fn remove_with(&self, container: &str, volumes: bool) -> Result<(), DockerError> {
        let options = RemoveContainerOptions { force: true, v: volumes, ..RemoveContainerOptions::default() };
        match self.api().remove_container(container, Some(options)).await {
            Err(Error::DockerResponseServerError { status_code: 409, message }) if message.ends_with(" is already in progress") => self.wait_removed(container).await,
            removal => allow_missing(removal).map(drop),
        }
    }

    async fn wait_removed(&self, container: &str) -> Result<(), DockerError> {
        match self.wait_exit(container, Some(WaitContainerOptions { condition: "removed".to_owned() })).await {
            Err(gone) if gone.status() == Some(404) => Ok(()),
            ended => ended.map(drop),
        }
    }

    async fn volumes_of(&self, container: &ContainerInspectResponse) -> Result<(Vec<Volume>, Vec<Volume>), DockerError> {
        let volumes = future::join_all(mounted_volumes(container).map(|name| self.volume(name))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(volumes.into_iter().flatten().partition(|volume| volume.labels.contains_key(ANONYMOUS_VOLUME_LABEL)))
    }
}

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

pub(crate) fn status(held: &ContainerInspectResponse) -> Option<ContainerStateStatusEnum> { held.state.as_ref()?.status }

#[must_use]
pub fn is_running(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true)) }

pub(crate) fn is_active(held: &ContainerInspectResponse) -> bool { held.state.as_ref().is_some_and(|state| state.running == Some(true)) }

pub(crate) fn has_restarted(held: &ContainerInspectResponse) -> Result<bool, DockerError> {
    let finished = held.state.as_ref().and_then(|state| state.finished_at.as_deref());
    Ok(held.restart_count.is_some_and(|count| count > 0) || instant("end of a container", finished)?.is_some())
}

#[must_use]
pub fn has_ended(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    let stays_ended = match policy {
        None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY) => true,
        Some(RestartPolicyNameEnum::ON_FAILURE) => has_succeeded(held),
        Some(RestartPolicyNameEnum::ALWAYS | RestartPolicyNameEnum::UNLESS_STOPPED) => false,
    };
    stays_ended && status(held) == Some(ContainerStateStatusEnum::EXITED)
}

#[must_use]
pub fn is_completed(held: &ContainerInspectResponse) -> bool { has_ended(held) && has_succeeded(held) }

fn has_succeeded(held: &ContainerInspectResponse) -> bool { held.state.as_ref().and_then(|state| state.exit_code) == Some(0) }

pub(crate) fn auto_removes(host: Option<&HostConfig>) -> bool { host.is_some_and(|host| host.auto_remove == Some(true)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_service_manager::supervision::{Reload, Signal};

pub use self::revision::Revision;
