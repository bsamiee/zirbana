use core::net::IpAddr;
use core::num::NonZero;
use std::collections::BTreeSet;

use bollard::models::{ContainerCreateBody, EndpointSettings, HostConfig, HostConfigLogConfig, Mount, NetworkingConfig};
use nonempty_collections::{NEVec, nev};
use secrecy::ExposeSecret;
use zirbana::app::process::{Lifecycle, Live, Probe};
use zirbana::app::source::ImageDigest;
use zirbana::container::Container;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, Segment};
use zirbana_docker::containers::files::{FileOwner, Upload, UploadChange};
use zirbana_docker::containers::health;
use zirbana_docker::containers::liveness::{Liveness, Question};
use zirbana_docker::networks::HOST_ALIAS;
use zirbana_docker::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::{ContainerSpec, Gateway, Label, Project, SharedNetwork};
use zirbana_placement::dependencies::Dependencies;
use zirbana_registry::PinnedImage;
use zirbana_service_manager::supervision::{Check, Logs, OnChange, Stop};

use crate::DeploymentError;
use crate::definition::values::{FileInput, Inputs};
use crate::errors::refused;
use crate::host::ownership::{Component, NAMESPACE, ServiceRole};
use crate::network::ingress::{PROBE_INTERVAL, PROBE_TIMEOUT};
use crate::state::Snapshot;
use crate::state::record::Record;
use crate::state::volumes::Volumes;

// --- [MODULES] -------------------------------------------------------------------------

pub mod volumes;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Base {
    pub component: Component,
    pub gateway: Gateway,
    pub networks: NEVec<String>,
    pub alias: Option<String>,
    pub shared: Vec<SharedNetwork>,
    pub logs: Logs<Size>,
    pub memory: Option<Size>,
    pub cpus: Option<Cpus>,
}

impl Base {
    pub(crate) fn finish(self, project: &Project, spec: ContainerSpec) -> Result<ContainerSpec, DeploymentError> {
        let Self { component, gateway, networks, alias, shared, logs, memory, cpus } = self;
        let body = spec.body.0;
        let mut host = limits(body.host_config.unwrap_or_default(), memory, cpus, &Site::from(Address::from(&component)))?;
        let gateway = match gateway {
            Gateway::Bridge(address) => Some(format!("{HOST_ALIAS}:{address}")),
            Gateway::Native => None,
        };
        let Logs { max_size: Size(size), max_files } = logs;
        let labels = [Label::Project, Label::Name].map(|label| NAMESPACE.key(label)).join(",");
        let limited = [("max-size", size.to_string()), ("max-file", max_files.to_string()), ("tag", "{{.Name}}".to_owned()), ("labels", labels)].map(|(option, value)| (option.to_owned(), value));
        let log_config = Some(HostConfigLogConfig { typ: Some("json-file".to_owned()), config: Some(limited.into()) });
        let hosts = host.extra_hosts.take().into_iter().flatten().chain(gateway).collect::<Vec<_>>();
        let endpoint = EndpointSettings { aliases: alias.map(|alias| vec![alias]), ..EndpointSettings::default() };
        let endpoints = networks.iter().map(|network| (network.clone(), endpoint.clone())).collect();
        let body = ContainerCreateBody {
            labels: Some(body.labels.into_iter().flatten().chain([component.label()]).collect()),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(endpoints) }),
            host_config: Some(HostConfig { log_config, network_mode: Some(networks.first().clone()), extra_hosts: (!hosts.is_empty()).then_some(hosts), ..host }),
            ..body
        };
        Ok(ContainerSpec { identity: spec.name.clone(), body: body.into(), ..spec }.sharing(project, shared))
    }
}

pub(crate) struct Program<'run> {
    pub name: String,
    pub component: Component,
    pub image: &'run PinnedImage,
    pub alias: Option<String>,
    pub volumes: &'run Volumes,
    pub retained: Vec<Mount>,
    pub inputs: &'run Inputs,
    pub addresses: Vec<(IpAddr, Option<NonZero<u16>>)>,
    pub is_routed: bool,
    pub body: ContainerCreateBody,
}

impl Program<'_> {
    pub(crate) fn spec<I>(self, project: &Project, gateway: Gateway, container: &Container<(), I>) -> Result<ContainerSpec, DeploymentError> {
        let Self { name, component, image, alias, volumes, retained, inputs: Inputs { variables, files, hosts, networks }, addresses, is_routed, body } = self;
        let Lifecycle { ready, start_timeout, live, reload, stop: Stop { signal, within: stop }, .. } = &container.keep;
        let owner = Address::from(&component);
        let asked = |probe: &Probe| probe.check(container.port).map_err(|unknown| refused(&owner, unknown));
        let probe = health::Probe { check: ready.as_ref().map(asked).transpose()?, port: container.port.filter(|_| ready.is_none()), within: (*start_timeout).into(), .. };
        let live = live.as_ref().map(|live| Ok::<_, DeploymentError>(liveness(live, asked(&live.probe)?))).transpose()?;
        let routed = |port| Liveness { question: Question::Response(port), every: PROBE_INTERVAL, within: PROBE_TIMEOUT, failures: const { NonZero::new(3).unwrap() } };
        let liveness = live.or_else(|| container.port.filter(|_| is_routed).map(routed));
        let declared = volumes::mounts(project, volumes, &container.mounts);
        let existing_volumes = declared.iter().filter_map(|mount| mount.source.clone()).collect();
        let mounts = declared.into_iter().chain(retained).collect::<Vec<_>>();
        let published = container.port.filter(|_| !addresses.is_empty());
        let host = HostConfig {
            mounts: (!mounts.is_empty()).then_some(mounts),
            extra_hosts: Some(hosts.iter().map(|(hostname, address)| format!("{hostname}:{address}")).collect()),
            port_bindings: published.map(|port| publish(addresses.into_iter().map(|(address, fixed)| PublishedPort::tcp(port, address, fixed)))),
            ..body.host_config.unwrap_or_default()
        };
        let env = variables.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).chain(body.env.into_iter().flatten()).collect::<Vec<_>>();
        let body = ContainerCreateBody {
            cmd: container.command.as_ref().map(|command| command.iter().cloned().collect()),
            env: (!env.is_empty()).then_some(env),
            exposed_ports: published.map(|port| vec![ContainerPort::tcp(port).to_string()]),
            stop_signal: signal.map(|signal| format!("SIG{signal}")),
            stop_timeout: Some(stop.seconds()),
            host_config: Some(host),
            ..body
        };
        let service = ContainerSpec::service(project, container.id.name().as_ref(), image.clone(), &[], body);
        let uploads = files.iter().map(Upload::from).collect();
        let base = Base {
            component,
            gateway,
            networks: nev![project.network().name],
            alias,
            shared: networks.iter().cloned().collect(),
            logs: container.logs,
            memory: container.memory,
            cpus: container.cpus,
        };
        base.finish(project, ContainerSpec { name, probe, liveness, uploads, reload: reload.clone().unwrap_or_default(), drain: container.keep.drains_within().into(), existing_volumes, ..service })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn pinned(image: &ImageDigest) -> PinnedImage { PinnedImage::new(&image.reference, image.digest.clone()) }

pub(crate) fn limits(host: HostConfig, memory: Option<Size>, cpus: Option<Cpus>, at: &Site) -> Result<HostConfig, DeploymentError> {
    let memory = memory.map(|Size(bytes)| i64::try_from(bytes.get()).map_err(|_| at.key("memory").refuse("exceeds the memory Docker can represent"))).transpose()?;
    let nano_cpus = cpus.map(|cpus| i64::from(cpus.thousandths().get()) * 1_000_000);
    Ok(HostConfig { memory: memory.or(host.memory), nano_cpus: nano_cpus.or(host.nano_cpus), ..host })
}

pub(crate) fn liveness(live: &Live, check: Check) -> Liveness { Liveness { question: Question::Check(check), every: live.every.into(), within: live.within.into(), failures: live.failures } }

impl Snapshot {
    pub(crate) fn kept_units(&self, project: &Project, awaited: &BTreeSet<Name>, dependencies: &Dependencies) -> BTreeSet<String> {
        let is_kept = |address: &Address| !dependencies.declares(address) && self.protection(address).is_some();
        let containers = self.records.keys().filter(|address| is_kept(address)).filter_map(|address| if let [Segment::Container(name)] = address.segments() { Some(name.clone()) } else { None });
        let proxies = self.proxies(is_kept).into_iter().filter(|proxy| !dependencies.declares(&Segment::Instance(proxy.clone()).into()));
        let stays = |name: &Name| awaited.contains(name) || is_kept(&self.services.address(name));
        let servers = self.services.instances.keys().filter(|name| stays(name)).map(|name| name.0.clone());
        let poolers = self.services.pooler_units(project, |name| stays(name) || dependencies.declares(&self.services.address(name)));
        containers.chain(proxies).chain(servers).map(|name| project.container_name(name)).chain(poolers).collect()
    }
}

impl Record {
    pub(crate) fn pooler_units(&self, project: &Project, includes: impl Fn(&Name) -> bool) -> impl Iterator<Item = String> {
        let pooled = self.instances.iter().filter(move |(name, held)| !held.poolers.is_empty() && includes(name));
        pooled.map(|(name, _)| ServiceRole::Pooler.container_name(project, name))
    }
}

impl From<&FileInput> for Upload {
    fn from(FileInput { path, owner, mode, change, content }: &FileInput) -> Self {
        let on_change = match change {
            OnChange::Restart => UploadChange::Recreate,
            OnChange::Reload => UploadChange::Reload,
            OnChange::None => UploadChange::Replace,
        };
        let owner = owner.as_ref().map_or(FileOwner::Container, |owner| {
            let (user, group) = owner.as_ref().split_once(':').map_or_else(|| (owner.as_ref(), None), |(user, group)| (user, Some(group.to_owned())));
            FileOwner::Named { user: user.to_owned(), group }
        });
        Self { path: path.clone(), mode: *mode, owner, bytes: content.expose_secret().to_vec().into(), on_change, .. }
    }
}
