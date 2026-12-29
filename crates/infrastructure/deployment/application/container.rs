use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::HashMap;

use bollard::models::{ContainerCreateBody, DeviceRequest, EndpointSettings, HostConfig, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use nonempty_collections::nev;
use secrecy::ExposeSecret;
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
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Logs;
use zirbana_telemetry::ServiceIdentity;

use super::configuration::{Configuration, SessionOrigin};
use super::image::Runnable;
use super::{AppHost, Runtime};
use crate::DeploymentError;
use crate::containers::{limits, spec};
use crate::host::ownership::{Component, NAMESPACE, WorkloadLabel, network_alias};
use crate::host::paths::RESOURCE_PREFIX;
use crate::observation::{self, RESOURCE_ATTRIBUTES, instrumentation, workload};

// --- [VALUES] --------------------------------------------------------------------------

const SITE_FILE: &str = "/public/zirbana.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Mode<'run> {
    Session,
    Fixture,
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
        let ContainerSpec { body, provenance, .. } = &*spec;
        let created = |entry: &String| {
            let recorded = entry.split_once('=').and_then(|(name, _)| provenance.variables.get_key_value(name));
            recorded.map_or_else(|| entry.clone(), |(name, value)| format!("{name}={value}"))
        };
        let body = ContainerCreateBody { env: body.env.as_ref().map(|env| env.iter().map(created).collect()), ..body.clone() };
        let spec = ContainerSpec { body, ..*spec };
        let state = host.claim.state();
        let previous = state.record(&Address::from(&reference)).and_then(|held| held.outputs());
        crate::application::workloads::Registration::container(machine, schedule, self.process.timeout, spec).outputs(previous)
    }

    pub(super) fn container(&self, AppHost { project, daemon, environment, claim, .. }: AppHost<'_>, replica: Option<NonZero<usize>>, copies: usize) -> Result<ProcessContainer, DeploymentError> {
        const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
        let Self { app, name: process, process: stated, mode, image, configuration: Configuration { variables, files, site, exporter, session, networks } } = *self;
        let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
        let run = Run::of(app, reference.clone(), stated);
        let command = match (mode, &stated.develop) {
            (Mode::Session, Some(server)) => Some(server.clone()),
            (Mode::Session | Mode::Fixture | Mode::Release(_) | Mode::Task(_), _) => run.command(&app.source)?,
        };
        let entrypoint = command.map(|words| words.iter().cloned().collect());
        let port = run.port;
        let device = stated.gpus.map(|devices| {
            let assigned = match mode {
                Mode::Session | Mode::Fixture => Some(gpu_request(devices)),
                Mode::Release(runtime) => runtime.devices.get(&(reference.clone(), replica.unwrap_or(FIRST))).cloned(),
                Mode::Task(device) => device.cloned(),
            };
            assigned.ok_or_else(|| DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{reference} has no native GPU assignment") })
        });
        let device_requests = device.transpose()?.map(|device| vec![device]);
        let (address, name) = (reference.hostname().to_string(), process_name(project, app.id.name(), process, replica));
        let release = if let Mode::Release(runtime) = mode { Some(runtime) } else { None };
        let named = crate::containers::volumes::mounts(project, &claim.state().volumes, &stated.mounts);
        let existing_volumes = named.iter().filter_map(|mount| mount.source.clone()).collect();
        let mounts = named.into_iter().chain(release.and_then(|runtime| runtime.mounts.get(&replica)).into_iter().flatten().cloned()).collect::<Vec<_>>();
        let origin = release.and_then(|runtime| runtime.origin);
        let published = release.and_then(|runtime| runtime.published).filter(|_| replica.is_none_or(|replica| replica == FIRST));
        let addresses = iter::once((Ipv4Addr::LOCALHOST.into(), published)).chain(origin.map(|ip| (ip, None)));
        let port_bindings = port.map(|port| publish(addresses.map(|(ip, fixed)| PublishedPort::tcp(port, ip, fixed))));
        let component = Component::Process { process: reference.clone(), replica };
        let place = ServiceIdentity { host: release.map(|runtime| runtime.machine.to_string()), ..observation::origin(project, environment) };
        let (session, revision) = match (release, session) {
            (Some(runtime), _) => (None, Some(runtime.release.id.to_string())),
            (None, Some(SessionOrigin { id, revision })) => (Some(id.to_string()), revision.clone()),
            (None, None) => (None, None),
        };
        let identity = workload(&place, Some(&component), Some(&name), None);
        let created = workload(&ServiceIdentity { session, ..place }, Some(&component), Some(&name), revision.as_deref());
        let described = |service: &ServiceIdentity| {
            site.is_none().then(|| instrumentation(service, exporter, &app.source)).into_iter().flatten().filter(|(variable, _)| !variables.contains_key(variable.as_str()))
        };
        let provenance = Provenance {
            labels: revision.into_iter().map(|revision| (NAMESPACE.key(WorkloadLabel::Release), revision)).collect(),
            variables: described(&created).filter(|(variable, _)| variable == RESOURCE_ATTRIBUTES).collect(),
        };
        let served = site.iter().flat_map(|_| iter::once(("SERVER_ROOT", "/public".to_owned())).chain(port.map(|port| ("SERVER_PORT", port.to_string()))));
        let defaults = port.map(listening).into_iter().chain(served).filter(|(variable, _)| !variables.contains_key(*variable));
        let stated_env = variables.iter().map(|(key, value)| format!("{key}={}", value.expose_secret())).chain(defaults.map(|(variable, value)| format!("{variable}={value}")));
        let restart_policy = (stated.run.is_task() || matches!(mode, Mode::Fixture)).then(|| RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() });
        let host = HostConfig { restart_policy, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() };
        let base = ContainerCreateBody {
            entrypoint,
            labels: Some(HashMap::from([(NAMESPACE.key(Label::Manager), "application".to_owned())])),
            exposed_ports: port.map(|port| vec![ContainerPort::tcp(port).to_string()]),
            env: Some(stated_env.chain(described(&identity).map(|(key, value)| format!("{key}={value}"))).collect()),
            host_config: Some(limits(host, stated.memory, stated.cpus, &Site::from(&reference))?),
            ..ContainerCreateBody::default()
        };
        let container = Container { id: Id::try_from(process.clone())?, image: (), keep: run.keep, port, logs: Logs::default(), on: (), .. };
        let bridge = project.network().name;
        let mut spec = spec(project, &Component::Process { process: reference.clone(), replica }, &container, base, daemon.gateway, &image.reference, &nev![bridge.clone()])?;
        port.zip(release).map(|(port, runtime)| crate::network::ingress::liveness::mark(&mut spec, port, &container.keep, runtime.routes.iter().copied())).transpose().map(drop)?;
        let endpoint = EndpointSettings { aliases: (copies > 1 || matches!(mode, Mode::Session | Mode::Fixture)).then(|| vec![network_alias(project, address)]), ..EndpointSettings::default() };
        spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(bridge, endpoint)])) });
        let served = site.iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. });
        let uploads = served.chain(files.iter().map(Upload::from)).collect();
        let (retention, drain) = match mode {
            Mode::Session | Mode::Fixture | Mode::Release(_) => (Retention::Keep, spec.drain),
            Mode::Task(_) => (Retention::Remove, Duration::ZERO),
        };
        let spec = Box::new(
            ContainerSpec { identity: name.clone(), name, uploads, revision: image.revision.as_ref().map(|locked| locked.revision.clone()), retention, drain, provenance, existing_volumes, ..spec }
                .sharing(networks.iter().cloned()),
        );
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
