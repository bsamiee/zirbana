use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};

use bollard::models::{ContainerCreateBody, DeviceRequest, EndpointSettings, HostConfig, Mount, MountType, NetworkingConfig};
use nonempty_collections::nev;
use url::Host;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Process;
use zirbana::container::{Container, Lifetime};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::Size;
use zirbana::reference::{Id, ProcessReference};
use zirbana_docker::containers::Provenance;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::ports::{ContainerPort, PublishedPort, publish};
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Label, Project};
use zirbana_placement::resources::Run;
use zirbana_service_manager::supervision::{Logs, Start};
use zirbana_state::records::Fingerprint;
use zirbana_telemetry::ServiceIdentity;

use super::configuration::Configuration;
use super::image::Runnable;
use super::{AppHost, Runtime};
use crate::DeploymentError;
use crate::containers::spec;
use crate::host::paths::RESOURCE_PREFIX;
use crate::observation::{RESOURCE_ATTRIBUTES, instrumentation};
use crate::ownership::{NAMESPACE, WorkloadLabel};
use crate::release::{MountPoint, Replica};

// --- [VALUES] --------------------------------------------------------------------------

const SITE_FILE: &str = "/public/zirbana.json";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(crate) enum Mode<'run> {
    Session,
    Release { runtime: &'run Runtime<'run>, document: &'run Document, environment: &'run Environment },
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
    pub(super) fn container(&self, AppHost { project, daemon, .. }: AppHost<'_>, replica: Option<NonZero<usize>>, copies: usize) -> Result<ProcessContainer, DeploymentError> {
        const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
        let Self { app, name: process, process: stated, mode, image, configuration: Configuration { variables, site, authorities } } = *self;
        let (reference, once) = (ProcessReference { app: app.id.clone(), process: process.clone() }, stated.run.is_task());
        let run = Run::of(app, reference.clone(), stated, Start::Manual);
        let entrypoint = run.command(&app.source)?.map(|words| words.iter().cloned().collect());
        let port = run.port;
        let represented =
            |bytes: Size| i64::try_from(bytes.0.get()).map_err(|_| Site::from(&app.id).keys(&["processes", process.as_ref(), "memory"]).refuse("exceeds the memory Docker can represent"));
        let memory = stated.memory.map(represented).transpose()?;
        let nano_cpus = stated.cpus.map(|count| i64::from(count.thousandths().get()) * 1_000_000);
        let device = stated.gpus.map(|devices| {
            let assigned = match mode {
                Mode::Session => Some(gpu_request(devices)),
                Mode::Release { runtime, .. } => runtime.devices.get(&(reference.clone(), replica.unwrap_or(FIRST))).cloned(),
                Mode::Task(device) => device.cloned(),
            };
            assigned.ok_or_else(|| DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{reference} has no native GPU assignment") })
        });
        let device_requests = device.transpose()?.map(|device| vec![device]);
        let (address, name) = (reference.hostname().to_string(), process_name(project, app.id.name(), process, replica));
        let release = if let Mode::Release { runtime, document, environment } = mode { Some((runtime, document, environment)) } else { None };
        let mounted = release.iter().flat_map(|(runtime, ..)| runtime.volumes).filter(|(point, _)| point.replica.number == replica);
        let mounts = mounted.map(|(point, volume)| Mount { typ: Some(MountType::VOLUME), source: Some(volume.clone()), target: Some(point.path.clone()), ..Mount::default() }).collect::<Vec<_>>();
        let is_routed = release.is_some_and(|(runtime, ..)| runtime.is_routed);
        let origin = release.and_then(|(runtime, ..)| runtime.origin).filter(|_| is_routed);
        let published = run.published.filter(|_| !is_routed && replica.is_none_or(|replica| replica == FIRST));
        let addresses = iter::once((Ipv4Addr::LOCALHOST.into(), published)).chain(origin.map(|ip| (ip, None)));
        let port_bindings = port.map(|port| publish(addresses.map(|(ip, fixed)| PublishedPort::tcp(port, ip, fixed))));
        let (telemetry, provenance) = release.map_or_default(|(runtime, document, environment)| {
            let identity = ServiceIdentity {
                instance: Some(name.clone()),
                host: Some(runtime.machine.to_string()),
                ..ServiceIdentity::new(document.backend.as_ref(), environment.id.name().as_ref(), app.id.name().as_ref())
            };
            let described = |service: &ServiceIdentity| {
                let settings = crate::observation::settings(document, Some(environment));
                instrumentation(service, Some(&address), settings, &app.source)
                    .into_iter()
                    .filter(|(variable, _)| !variables.contains_key(*variable))
                    .map(|(variable, value)| (variable.to_owned(), value))
            };
            let revision = runtime.release.id.to_string();
            let released = described(&ServiceIdentity { version: Some(revision.clone()), deployment: Some(revision.clone()), ..identity.clone() });
            let released = released.filter(|(variable, _)| variable == RESOURCE_ATTRIBUTES).collect();
            (described(&identity).collect::<Vec<_>>(), Provenance { labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Release), revision)]), variables: released })
        });
        let served = site.iter().flat_map(|_| iter::once("SERVER_ROOT=/public".to_owned()).chain(port.map(|port| format!("SERVER_PORT={port}"))));
        let stated_env = variables.iter().map(|(key, value)| format!("{key}={value}")).chain(port.map(listening).map(|(variable, value)| format!("{variable}={value}"))).chain(served);
        let base = ContainerCreateBody {
            entrypoint,
            labels: Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), address.clone()), (NAMESPACE.key(Label::Manager), "application".to_owned())])),
            exposed_ports: port.map(|port| vec![ContainerPort::tcp(port).to_string()]),
            env: Some(stated_env.chain(telemetry.into_iter().map(|(key, value)| format!("{key}={value}"))).collect()),
            host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let container = Container { id: Id::try_from(process.clone())?, image: (), lifetime: Lifetime::Stable, keep: run.keep, port, logs: Logs::default(), on: (), .. };
        let bridge = project.network().name;
        let mut spec = spec(project, &container, base, daemon.gateway, &image.reference, &nev![bridge.clone()])?;
        let endpoint = EndpointSettings { aliases: (!once && copies > 1).then(|| vec![address]), ..EndpointSettings::default() };
        spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(bridge, endpoint)])) });
        let trusted = authorities.iter().map(|(path, text)| Upload { path: path.clone(), mode: 0o644, bytes: text.clone().into_bytes().into(), .. });
        let uploads = site.iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. }).chain(trusted).collect();
        let (retention, drain) = release.map_or((Retention::Remove, Duration::ZERO), |_| (Retention::Keep, spec.drain));
        let spec = Box::new(ContainerSpec { identity: name.clone(), name, started: !once, uploads, retention, drain, provenance, ..spec });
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

pub(crate) fn volume_name(project: &Project, point: &MountPoint, recorded: &BTreeMap<MountPoint, String>) -> Result<String, serde_json::Error> {
    let MountPoint { replica: Replica { machine, process, number }, path } = point;
    let derived = format!("{RESOURCE_PREFIX}{}", Fingerprint::of(&(process_name(project, process.app.name(), &process.process, *number), path))?);
    Ok(match recorded.get(point) {
        Some(volume) => volume.clone(),
        None if recorded.iter().any(|(other, volume)| other.replica.machine == *machine && *volume == derived) => format!("{derived}.{}", Uuid::new_v4().simple()),
        None => derived,
    })
}

pub(crate) fn gpu_request(devices: NonZero<u16>) -> DeviceRequest {
    DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }
}

pub(crate) fn hostnames<'run>(project: &Project, runs: impl IntoIterator<Item = (&'run ProcessReference, Option<NonZero<usize>>)>) -> BTreeMap<ProcessReference, Host<String>> {
    let network = project.network().name;
    let hosts = runs.into_iter().map(|(run, replica)| (run.clone(), Host::Domain(format!("{}.{network}", process_name(project, run.app.name(), &run.process, replica)))));
    hosts.collect()
}
