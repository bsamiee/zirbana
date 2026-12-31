use core::{fmt, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use bollard::models::{
    ContainerCreateBody, ContainerCreateResponse, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, MountType, MountVolumeOptions, NetworkingConfig, PortBinding, RestartPolicy,
    RestartPolicyNameEnum,
};
use bollard::query_parameters::{CreateContainerOptions, UploadToContainerOptions};
use futures::future;
use itertools::Itertools;
use secrecy::ExposeSecret;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_registry::{PinnedImage, sha256};
use zirbana_service_manager::supervision::{Reload, Signal};

use super::comparison::{fingerprint, inherited, variable};
use super::files::{self, Contents, Upload, UploadChange};
use super::liveness::Liveness;
use super::revision::Revision;
use super::succession::Order;
use super::{ANONYMOUS_VOLUME_LABEL, Container, State, health::Probe};
use crate::client::{Docker, ProjectClient, warn};
use crate::errors::DockerError;
use crate::networks;
use crate::ownership::{Conflict, Label, Namespace, Owner, Project, Resource, SharedNetwork};
use crate::ports::{self, PublishedPort, publish, requested};
use crate::volumes;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Deserialize, Serialize, derive_more::Deref, derive_more::DerefMut, derive_more::From)]
pub struct Body(pub ContainerCreateBody);

impl fmt::Debug for Body {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let env = self.env.as_ref().map(|env| env.iter().map(|entry| format!("{}=[REDACTED]", variable(entry))).collect());
        fmt::Debug::fmt(&ContainerCreateBody { env, ..self.0.clone() }, out)
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(remote = "Self")]
pub struct ContainerSpec {
    pub name: String,
    pub identity: String,
    pub owner: Option<Owner> = None,
    pub image: PinnedImage,
    pub body: Body,
    pub started: bool = true,
    pub probe: Probe = Probe { .. },
    pub liveness: Option<Liveness> = None,
    #[serde(with = "files")]
    pub uploads: Vec<Upload> = Vec::new(),
    pub reload: Reload = Reload::Signal(Signal::Hup),
    pub revision: Option<Revision> = None,
    pub drain: Duration = Duration::from_secs(10),
    pub order: Option<Order> = None,
    pub keeps_predecessor: bool = false,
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

impl ContainerSpec {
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
        Self { name: project.container_name(alias), identity: alias.to_owned(), owner: project.owner.clone(), image, body: Body(body), probe, .. }
    }

    pub fn invocation(self, project: &Project, name: String, labels: impl IntoIterator<Item = (String, String)>) -> Self {
        let Body(body) = self.body;
        let host_config = body.host_config.map(|host| HostConfig { auto_remove: None, restart_policy: None, ..host });
        let unnamed = |(network, endpoint)| (network, EndpointSettings { aliases: None, ..endpoint });
        let networking_config = body.networking_config.map(|config| NetworkingConfig { endpoints_config: config.endpoints_config.map(|endpoints| endpoints.into_iter().map(unnamed).collect()) });
        let labels = labels.into_iter().chain([(project.namespace.key(Label::Invocation), name.clone())]).collect();
        let body = Body(ContainerCreateBody { labels: Some(labels), host_config, networking_config, ..body });
        Self { name: name.clone(), identity: name, owner: project.owner.clone(), body, ..self }
    }

    pub fn sharing(self, project: &Project, networks: impl IntoIterator<Item = SharedNetwork>) -> Self {
        networks.into_iter().fold(self, |mut spec, network| {
            let aliases = (network.owner == project.name).then(|| vec![spec.name.clone()]);
            let endpoints = spec.body.networking_config.get_or_insert_default().endpoints_config.get_or_insert_default();
            endpoints.insert(network.name(&project.namespace), EndpointSettings { aliases, ..EndpointSettings::default() });
            spec.shared.insert(network);
            spec
        })
    }

    pub(crate) fn project(&self, project: &Project) -> Project { Project { owner: self.owner.clone(), ..project.clone() } }

    pub fn labels(&self, project: &Project) -> Result<HashMap<String, String>, DockerError> {
        let namespace = &project.namespace;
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
        let liveness = self.liveness.as_ref().map(|liveness| serde_json::to_string(liveness).map(|liveness| (Label::Liveness, liveness))).transpose()?;
        let revision = self.revision.as_ref().map(|revision| (Label::Revision, revision.digest.to_string()));
        let has_contents = self.revision.is_some() || !self.uploads.is_empty();
        let contents = has_contents.then(|| serde_json::to_string(&Contents::declared(self)).map(|contents| (Label::Contents, contents))).transpose()?;
        let derived = namespace.keyed(derived.into_iter().chain(liveness).chain(revision).chain(contents));
        let stated = self.provenance.labels.clone().into_iter().chain(self.body.labels.clone().into_iter().flatten());
        Ok(stated.chain(self.project(project).labels()).chain(derived).collect())
    }

    pub(crate) fn request(&self) -> ContainerCreateBody { ContainerCreateBody { healthcheck: Some(self.probe.health(self.body.healthcheck.as_ref())), ..self.body.0.clone() } }

    pub(crate) fn names(&self) -> impl Iterator<Item = &String> { [Some(&self.name), self.replaces.as_ref()].into_iter().flatten() }

    pub(crate) fn networks(&self) -> impl Iterator<Item = (&String, &EndpointSettings)> { self.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter().flatten()) }

    pub fn volumes(&self) -> impl Iterator<Item = &str> {
        let host = self.body.host_config.as_ref();
        let mounts = host.into_iter().flat_map(|host| host.mounts.iter().flatten()).filter(|mount| mount.typ == Some(MountType::VOLUME));
        let binds = host.into_iter().flat_map(|host| host.binds.iter().flatten()).filter_map(|bind| bind.split_once(':').map(|(source, _)| source)).filter(|source| !Path::new(source).is_absolute());
        mounts.filter_map(|mount| mount.source.as_deref()).chain(binds).filter(|source| !source.is_empty()).unique()
    }

    pub(crate) fn states_port(&self, port: NonZero<u16>) -> bool { requested(self.body.host_config.as_ref()).any(|published| published.port == Some(port)) }

    pub(crate) fn is_temporary(&self, namespace: &Namespace) -> bool {
        let has_label = |label| namespace.value(self.body.labels.as_ref(), label).is_some();
        let removes_itself = self.body.host_config.as_ref().is_some_and(|host| host.auto_remove == Some(true));
        self.owner.is_some() || has_label(Label::Time) || has_label(Label::Invocation) || removes_itself
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ProjectClient {
    pub(crate) fn owning(&self, spec: &ContainerSpec) -> Self { self.docker.project(&spec.project(&self.project), self.concurrency) }

    pub async fn create(&self, spec: &ContainerSpec) -> Result<String, DockerError> {
        let (client, (body, _)) = (self.owning(spec), self.container_body(spec).await?);
        let stated = volumes::stated(&client.project, spec).filter_map(|request| Some((request.name.clone().filter(|name| !spec.existing_volumes.contains(name))?, request)));
        let ensuring = stated.map(async |(name, request)| match self.volume(&name).await? {
            Some(_) => Ok(()),
            None => client.ensure_volume(request).await.map(drop),
        });
        let joining = networks::requested(&client.project, [spec]).into_iter().map(async |(name, request)| match self.network(&name).await? {
            Some(_) => Ok(()),
            None => client.ensure_network(request).await.map(drop),
        });
        let (ensured, joined) = future::join(future::join_all(ensuring), future::join_all(joining)).await;
        ensured.into_iter().chain(joined).collect::<Result<(), _>>()?;
        let id = client.create_named(&spec.volumes().collect(), &spec.name, body).await?;
        let completing = async {
            self.populate(spec, &id).await?;
            self.pass_fence().await
        };
        match completing.await {
            Ok(()) => Ok(id),
            Err(failure) => {
                let removed = match self.unfenced().remove_stopped(&id).await {
                    Err(running) if running.status() == Some(409) => Ok(()),
                    removed => removed,
                };
                DockerError::cleaned(Err(failure), removed)
            }
        }
    }

    pub(crate) async fn container_body(&self, spec: &ContainerSpec) -> Result<(ContainerCreateBody, Vec<Mount>), DockerError> {
        let (namespace, image) = (&self.project.namespace, self.acquire(&spec.image, None).await?);
        let (id, config, mut request) = (image.id.to_string(), image.config.unwrap_or_default(), spec.request());
        let drawn = self.assign_ports(request.host_config.as_mut()).await?;
        let check = spec.probe.selected_check([&request.healthcheck, &config.healthcheck].into_iter().flatten(), config.shell.as_deref());
        self.acquire_probe(check.as_ref()).await?;
        let inherited = (namespace.key(Label::Inherited), fingerprint(&inherited(config.env.as_deref(), request.env.as_deref()))?);
        let network = spec.networks().exactly_one().ok().map(|network| serde_jcs::to_string(&network)).transpose()?;
        let network = namespace.keyed(network.map(|network| (Label::Network, network)));
        let labels = spec.labels(&self.project)?.into_iter().chain([inherited]).chain(network).chain(namespace.drawn(drawn)).collect();
        let recorded = |entry: String| match spec.provenance.variables.get_key_value(variable(&entry)) {
            Some((name, value)) => format!("{name}={value}"),
            None => entry,
        };
        let env = request.env.map(|env| env.into_iter().map(recorded).collect());
        let kept = (!spec.is_temporary(namespace)).then(|| MountVolumeOptions { labels: Some(self.project.volume_labels(&spec.identity)), ..MountVolumeOptions::default() });
        let paths = iter::chain(config.volumes.into_iter().flatten(), request.volumes.iter().flatten().cloned()).unique_by(|path| Path::new(path).to_owned());
        let source = || kept.as_ref().map(|_| self.project.container_name(Uuid::new_v4().simple()));
        let storage = paths.map(|path| Mount { typ: Some(MountType::VOLUME), source: source(), target: Some(path), volume_options: kept.clone(), ..Mount::default() }).collect();
        Ok((ContainerCreateBody { image: Some(id), labels: Some(labels), env, ..request }, storage))
    }
}

impl Docker {
    pub(crate) async fn assign_ports(&self, host: Option<&mut HostConfig>) -> Result<Vec<NonZero<u16>>, DockerError> {
        let stated = requested(host.as_deref()).filter_map(|binding| binding.port).collect::<Vec<_>>();
        let bindings = host.into_iter().flat_map(|host| host.port_bindings.iter_mut().flat_map(HashMap::values_mut)).flat_map(|bindings| {
            let bindings = bindings.get_or_insert_default();
            bindings.resize_with(bindings.len().max(1), PortBinding::default);
            bindings
        });
        let open = bindings.filter(|binding| matches!(binding.host_port.as_deref(), None | Some("" | "0"))).collect::<Vec<_>>();
        if open.is_empty() {
            return Ok(Vec::new());
        }
        let mut candidates = ports::lasting(&self.occupied_ports().await?.into_iter().chain(stated).collect());
        let is_local = self.host().local_socket().is_some();
        let drawing = open.into_iter().map(|binding| {
            let port = if is_local { ports::reserve(&mut candidates)?.map(|reservation| reservation.port) } else { candidates.next() };
            let port = port.ok_or_else(|| DockerError::missing("available TCP port"))?;
            binding.host_port = Some(port.to_string());
            Ok(port)
        });
        drawing.collect()
    }

    pub(crate) async fn populate(&self, spec: &ContainerSpec, container: &str) -> Result<(), DockerError> {
        if let Some(Revision { archive, .. }) = &spec.revision {
            let options = UploadToContainerOptions { path: "/".to_owned(), copy_uidgid: Some("true".to_owned()), ..UploadToContainerOptions::default() };
            self.extract(container, options, fs_err::tokio::File::open(archive).await?).await?;
        }
        self.upload(container, &spec.uploads).await
    }
}

impl ProjectClient {
    pub(crate) async fn create_named(&self, declared: &BTreeSet<&str>, name: &str, body: ContainerCreateBody) -> Result<String, DockerError> {
        let inherited = body
            .host_config
            .iter()
            .flat_map(|host| host.mounts.iter().flatten())
            .filter(|mount| mount.typ == Some(MountType::VOLUME) && mount.volume_options.as_ref().and_then(|options| options.no_copy) == Some(true))
            .filter_map(|mount| mount.source.as_deref())
            .filter(|source| !source.is_empty());
        let checking = declared.iter().copied().chain(inherited).unique().map(async |name| match self.volume(name).await? {
            Some(volume) if volume.labels.contains_key(ANONYMOUS_VOLUME_LABEL) && !declared.contains(name) => Ok(volume),
            Some(volume) => Ok(Conflict::over(Resource::Volume(name.to_owned()), self.project.conflict(Some(&volume.labels), None)).map(|()| volume)?),
            None => Err(DockerError::InputChanged { resource: Resource::Volume(name.to_owned()) }),
        });
        let volumes = future::join_all(checking).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let drawn = self.project.namespace.key(Label::DrawnPorts);
        let stated = body.labels.iter().flatten().filter(|(key, _)| **key != drawn).map(|(key, value)| (key.clone(), value.clone())).collect::<HashMap<_, _>>();
        let options = CreateContainerOptions { name: Some(name.to_owned()), ..CreateContainerOptions::default() };
        let created = self.api().create_container(Some(options), body).await;
        let recovered = |container: &Container| {
            let is_unstarted = matches!(container.state, State::Created | State::Refused(_));
            let is_requested = is_unstarted && container.labels().is_some_and(|labels| stated.iter().all(|(key, value)| labels.get(key) == Some(value)));
            is_requested.then(|| ContainerCreateResponse { id: container.id.clone(), warnings: Vec::new() })
        };
        let ContainerCreateResponse { id, warnings } = self.recover_request("create container", name, created, recovered).await?;
        warn(name, warnings);
        let unchanged = future::join_all(volumes.iter().map(|volume| self.require_volume(volume))).await.into_iter().collect::<Result<(), _>>();
        match unchanged {
            Ok(()) => Ok(id),
            Err(failure) => DockerError::cleaned(Err(failure), self.remove_by_force(&id).await),
        }
    }
}
