use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, DeviceRequest, EndpointSettings, HostConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::nev;
use secrecy::ExposeSecret;
use url::Host;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::container::Container;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, ProcessReference};
use zirbana_docker::containers::Provenance;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Label, Project};
use zirbana_placement::resources::Run;
use zirbana_provisioning::execution::Outputs;
use zirbana_service_manager::supervision::Logs;
use zirbana_telemetry::ServiceIdentity;

use super::configuration::Configuration;
use super::image::Runnable;
use super::{AppHost, Runtime};
use crate::DeploymentError;
use crate::containers::{limits, spec};
use crate::host::paths::RESOURCE_PREFIX;
use crate::observation::{RESOURCE_ATTRIBUTES, identity, instrumentation};
use crate::ownership::{NAMESPACE, WorkloadLabel};

// --- [VALUES] --------------------------------------------------------------------------

const SITE_FILE: &str = "/public/zirbana.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Mode<'run> {
    Session,
    Release(&'run Runtime<'run>),
    Task(Option<&'run DeviceRequest>),
}

pub(crate) struct Workload<'run> {
    pub app: &'run App,
    pub name: &'run Name,
    pub process: &'run Process,
    pub mode: Mode<'run>,
    pub image: &'run Runnable,
    pub configuration: &'run Configuration,
}

pub(super) struct ProcessContainer {
    pub(super) reference: ProcessReference,
    pub(super) replica: Option<NonZero<usize>>,
    pub(super) spec: Box<ContainerSpec>,
    pub(super) port: Option<NonZero<u16>>,
}

impl Workload<'_> {
    pub(crate) fn deferred(&self, host: AppHost<'_>, machine: Option<Name>) -> Result<Outputs, DeploymentError> {
        let schedule = match &self.process.run {
            Trigger::Schedule(schedule) => Some(schedule.clone()),
            Trigger::Manual | Trigger::Continuous | Trigger::Release | Trigger::Seed(_) => None,
        };
        let ProcessContainer { spec, reference, .. } = self.container(host, None, 1)?;
        let spec = ContainerSpec { image: self.image.published.clone().unwrap_or(spec.image), ..*spec };
        let state = host.claim.state();
        let previous = state.record(&Address::from(&reference)).and_then(|held| held.outputs());
        crate::workloads::Registration::container(machine, schedule, self.process.timeout, spec).outputs(previous)
    }

    pub(super) fn container(
        &self,
        AppHost { project, daemon, document, environment, claim, .. }: AppHost<'_>,
        replica: Option<NonZero<usize>>,
        copies: usize,
    ) -> Result<ProcessContainer, DeploymentError> {
        const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
        let Self { app, name: process, process: stated, mode, image, configuration: Configuration { variables, site, authorities, telemetry } } = *self;
        let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
        let run = Run::of(app, reference.clone(), stated);
        let entrypoint = run.command(&app.source)?.map(|words| words.iter().cloned().collect());
        let port = run.port;
        let device = stated.gpus.map(|devices| {
            let assigned = match mode {
                Mode::Session => Some(gpu_request(devices)),
                Mode::Release(runtime) => runtime.devices.get(&(reference.clone(), replica.unwrap_or(FIRST))).cloned(),
                Mode::Task(device) => device.cloned(),
            };
            assigned.ok_or_else(|| DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{reference} has no native GPU assignment") })
        });
        let device_requests = device.transpose()?.map(|device| vec![device]);
        let (address, name) = (reference.hostname().to_string(), process_name(project, app.id.name(), process, replica));
        let release = if let Mode::Release(runtime) = mode { Some(runtime) } else { None };
        let named = crate::volumes::mounts(project, &claim.state().volumes, &stated.mounts);
        let existing_volumes = named.iter().filter_map(|mount| mount.source.clone()).collect();
        let mounts = named.into_iter().chain(release.and_then(|runtime| runtime.mounts.get(&replica)).into_iter().flatten().cloned()).collect::<Vec<_>>();
        let origin = release.and_then(|runtime| runtime.origin);
        let published = release.map_or(run.published, |runtime| runtime.published).filter(|_| replica.is_none_or(|replica| replica == FIRST));
        let addresses = iter::once((Ipv4Addr::LOCALHOST.into(), published)).chain(origin.map(|ip| (ip, None)));
        let port_bindings = port.map(|port| publish(addresses.map(|(ip, fixed)| PublishedPort::tcp(port, ip, fixed))));
        let identity = ServiceIdentity { instance: Some(name.clone()), host: release.map(|runtime| runtime.machine.to_string()), ..identity(document, environment, app) };
        let described = |service: &ServiceIdentity| {
            site.is_none().then(|| instrumentation(service, Some(&address), telemetry, &app.source)).into_iter().flatten().filter(|(variable, _)| !variables.contains_key(variable.as_str()))
        };
        let provenance = release.map_or_default(|runtime| {
            let revision = runtime.release.id.to_string();
            let released = described(&ServiceIdentity { version: Some(revision.clone()), deployment: Some(revision.clone()), ..identity.clone() });
            let released = released.filter(|(variable, _)| variable == RESOURCE_ATTRIBUTES).collect();
            Provenance { labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Release), revision)]), variables: released }
        });
        let served = site.iter().flat_map(|_| iter::once(("SERVER_ROOT", "/public".to_owned())).chain(port.map(|port| ("SERVER_PORT", port.to_string()))));
        let defaults = port.map(listening).into_iter().chain(served).filter(|(variable, _)| !variables.contains_key(*variable));
        let stated_env = variables.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).chain(defaults.map(|(variable, value)| format!("{variable}={value}")));
        let restart_policy = stated.run.is_task().then(|| RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() });
        let host = HostConfig { restart_policy, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() };
        let base = ContainerCreateBody {
            entrypoint,
            labels: Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), address.clone()), (NAMESPACE.key(Label::Manager), "application".to_owned())])),
            exposed_ports: port.map(|port| vec![ContainerPort::tcp(port).to_string()]),
            env: Some(stated_env.chain(described(&identity).map(|(key, value)| format!("{key}={value}"))).collect()),
            host_config: Some(limits(host, stated.memory, stated.cpus, &Site::from(&reference))?),
            ..ContainerCreateBody::default()
        };
        let container = Container { id: Id::try_from(process.clone())?, image: (), keep: run.keep, port, logs: Logs::default(), on: (), .. };
        let bridge = project.network().name;
        let mut spec = spec(project, &container, base, daemon.gateway, &image.reference, &nev![bridge.clone()])?;
        spec.fixed_ports = origin.is_some();
        port.zip(release).map(|(port, runtime)| crate::ingress::liveness::mark(&mut spec, port, &container.keep, runtime.routes.iter().copied())).transpose().map(drop)?;
        let endpoint = EndpointSettings { aliases: (copies > 1).then(|| vec![address]), ..EndpointSettings::default() };
        spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(bridge, endpoint)])) });
        let trusted = authorities.iter().map(|(path, text)| Upload { path: path.clone(), mode: 0o644, bytes: text.clone().into_bytes().into(), .. });
        let uploads = site.iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. }).chain(trusted).collect();
        let (retention, drain) = release.map_or((Retention::Remove, Duration::ZERO), |_| (Retention::Keep, spec.drain));
        let spec = Box::new(ContainerSpec { identity: name.clone(), name, uploads, retention, drain, provenance, existing_volumes, ..spec });
        Ok(ProcessContainer { reference, replica, spec, port })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn listening(port: NonZero<u16>) -> (&'static str, String) { ("PORT", port.to_string()) }

pub(crate) fn process_name(project: &Project, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> String {
    match replica {
        Some(replica) => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}.{replica}"),
        None => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}"),
    }
}

pub(crate) fn gpu_request(devices: NonZero<u16>) -> DeviceRequest {
    DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }
}

pub(crate) fn hostnames<'run>(project: &Project, runs: impl IntoIterator<Item = (&'run ProcessReference, Option<NonZero<usize>>)>) -> BTreeMap<ProcessReference, Host<String>> {
    let network = project.network().name;
    let hosts = runs.into_iter().map(|(run, replica)| (run.clone(), Host::Domain(format!("{}.{network}", process_name(project, run.app.name(), &run.process, replica)))));
    hosts.collect()
}
