use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::HashMap;

use bollard::models::{ContainerCreateBody, DeviceRequest, EndpointSettings, HostConfig, Mount, MountType, PortBinding, VolumeCreateRequest};
use nonempty_collections::nev;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, ProcessReference};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::{ContainerSpec, Daemon, Label, Project};
use zirbana_placement::PlanError;
use zirbana_placement::resources::Run;

use super::Runtime;
use super::configuration::Configuration;
use super::image::Runnable;
use crate::DeploymentError;
use crate::containers::spec;
use crate::host::paths::RESOURCE_PREFIX;
use crate::observation::telemetry::{Instrumentation, RESOURCE_ATTRIBUTES, release_attributes};
use crate::ownership::{NAMESPACE, WorkloadLabel};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SITE_FILE: &str = "/public/zirbana.json";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct ProcessSettings {
    pub(crate) port: Option<NonZero<u16>>,
    pub(crate) published: Option<NonZero<u16>>,
    pub(crate) entry: Option<Vec<String>>,
    pub(crate) ready: Option<Ready<NonZero<u16>>>,
}

impl ProcessSettings {
    pub(crate) fn new(app: &App, (process, stated): (&Name, &Process)) -> Result<Self, DeploymentError> {
        let run = Run::local(app, process, stated)?;
        let entry = run.command(&app.source)?.map(|words| words.iter().cloned().collect());
        Ok(Self { port: run.port, published: run.published, entry, ready: run.keep.ready })
    }
}

#[derive(Clone, Copy)]
pub(super) enum Mode<'run> {
    Session,
    Release { runtime: &'run Runtime<'run>, document: &'run Document, environment: &'run Environment },
    Task(Option<&'run DeviceRequest>),
}

pub(super) struct ProcessContainer {
    pub(super) reference: ProcessReference,
    pub(super) replica: Option<NonZero<usize>>,
    pub(super) volumes: Vec<VolumeCreateRequest>,
    pub(super) spec: Box<ContainerSpec>,
    pub(super) once: bool,
    pub(super) port: Option<NonZero<u16>>,
    pub(super) revision: Option<Uuid>,
    pub(super) attributes: Option<usize>,
}

impl ProcessContainer {
    pub(super) fn new(
        (project, daemon): (&Project, &Daemon),
        app: &App,
        (process, stated, settings): (&Name, &Process, ProcessSettings),
        (mode, replica): (Mode<'_>, Option<NonZero<usize>>),
        image: &Runnable,
        Configuration { variables, site }: &Configuration,
    ) -> Result<Self, DeploymentError> {
        const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
        let ProcessSettings { port, published, entry, ready } = settings;
        let app_name = app.id.name();
        let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
        let once = stated.once.is_task();
        let invalid = |reason: &str| DeploymentError::Unsupported { target: app_name.clone(), reason: format!("{reference} {reason}") };
        let memory = stated
            .memory
            .map(|bytes| i64::try_from(bytes.0.get()).map_err(|_| Site::from(&app.id).keys(&["processes", process.as_ref(), "memory"]).refuse("exceeds the memory Docker can represent")))
            .transpose()?;
        let nano_cpus = stated.cpus.map(|cores| i64::from(cores.get()) * 1_000_000_000);
        let device = stated.gpus.map(|devices| {
            let assigned = match mode {
                Mode::Session => Some(gpu_request(devices)),
                Mode::Release { runtime, .. } => runtime.devices.get(&(reference.clone(), replica.unwrap_or(FIRST))).cloned(),
                Mode::Task(device) => device.cloned(),
            };
            assigned.ok_or_else(|| invalid("has no native GPU assignment"))
        });
        let device_requests = device.transpose()?.map(|device| vec![device]);
        let address = reference.hostname().to_string();
        let name = process_name(project, app_name, process, replica);
        let release = match mode {
            Mode::Release { runtime, document, environment } => Some((runtime, document, environment)),
            Mode::Session | Mode::Task(_) => None,
        };
        let durable = image.volumes.iter().filter(|_| release.is_some()).map(|target| storage(&address, &name, target)).collect::<Result<Vec<_>, _>>()?;
        let (volumes, mounts): (Vec<_>, Vec<_>) = durable.into_iter().unzip();
        let routed = release.is_some_and(|(runtime, ..)| runtime.routed.contains(&reference));
        let origin = release.and_then(|(runtime, ..)| runtime.origin.filter(|_| routed));
        let published = published.filter(|_| !routed && replica.is_none_or(|replica| replica == FIRST));
        let bridge = project.network().name;
        let exposed = port.map(|port| format!("{port}/tcp"));
        let port_bindings = exposed.clone().map(|key| {
            let loopback = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: published.map(|fixed| fixed.to_string()) };
            let origin = origin.map(|ip| PortBinding { host_ip: Some(ip.to_string()), host_port: None });
            HashMap::from([(key, Some(iter::once(loopback).chain(origin).collect()))])
        });
        let listening = port.map(|target| format!("PORT={target}"));
        let served = site.iter().flat_map(|_| iter::once("SERVER_ROOT=/public".to_owned()).chain(port.map(|port| format!("SERVER_PORT={port}"))));
        let mut telemetry = release.map_or_default(|(_, document, environment)| {
            let instrumentation = Instrumentation {
                namespace: document.backend.as_ref(),
                environment: environment.id.name().as_ref(),
                service: app_name.as_ref(),
                instance: &name,
                revision: None,
                process: Some(&address),
                settings: environment.telemetry.as_ref().or(document.telemetry.as_ref()),
            };
            instrumentation.variables(&app.source)
        });
        telemetry.retain(|(variable, _)| !variables.contains_key(*variable));
        let revision = release.map(|(runtime, ..)| runtime.release.id);
        let mut env = variables.iter().map(|(key, value)| format!("{key}={value}")).chain(listening).chain(served).collect::<Vec<_>>();
        let attributes = telemetry.iter().position(|(key, _)| *key == RESOURCE_ATTRIBUTES).map(|offset| env.len() + offset);
        env.extend(telemetry.into_iter().map(|(key, value)| format!("{key}={value}")));
        let base = ContainerCreateBody {
            entrypoint: entry,
            labels: Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), address.clone()), (NAMESPACE.key(Label::Manager), "application".to_owned())])),
            exposed_ports: exposed.map(|key| vec![key]),
            env: Some(env),
            host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Supervision { start: Start::Manual, restart: if once { Restart::Never } else { Restart::Always }, ready, stop: stated.keep.stop, .. };
        let container = Container { id: Id::try_from(process.clone()).map_err(PlanError::from)?, image: (), lifetime: Lifetime::Stable, keep, port, on: (), .. };
        let endpoint = EndpointSettings { aliases: (!once).then(|| vec![address]), ..EndpointSettings::default() };
        let mut spec = spec(project, &container, base, daemon.gateway, &image.reference, &nev![bridge.clone()])?;
        spec.body.networking_config.iter_mut().for_each(|config| config.endpoints_config = Some(HashMap::from([(bridge.clone(), endpoint.clone())])));
        let uploads = site.iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), .. }).collect();
        let spec = Box::new(ContainerSpec { identity: name.clone(), name, started: !once, uploads, ..spec });
        Ok(Self { reference, replica, volumes, spec, once, port, revision, attributes })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn process_name(project: &Project, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> String {
    match replica {
        Some(replica) => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}.{replica}"),
        None => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}"),
    }
}

pub(super) fn gpu_request(devices: NonZero<u16>) -> DeviceRequest {
    DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }
}

fn storage(application: &str, container: &str, target: &str) -> Result<(VolumeCreateRequest, Mount), DeploymentError> {
    let name = format!("{RESOURCE_PREFIX}{}", super::fingerprint(&(container, target, Option::<&str>::None))?);
    let labels = HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), application.to_owned()), (NAMESPACE.key(Label::Name), container.to_owned())]);
    let mount = Mount { typ: Some(MountType::VOLUME), source: Some(name.clone()), target: Some(target.to_owned()), ..Mount::default() };
    Ok((VolumeCreateRequest { name: Some(name), labels: Some(labels), ..VolumeCreateRequest::default() }, mount))
}

pub(super) fn attributed(spec: &ContainerSpec, revision: Uuid, attributes: Option<usize>) -> ContainerSpec {
    let mut launch = spec.clone();
    launch.body.labels.get_or_insert_default().insert(NAMESPACE.key(WorkloadLabel::Release), revision.to_string());
    if let Some(entry) = attributes.and_then(|index| launch.body.env.as_mut()?.get_mut(index)) {
        *entry = release_attributes(entry, revision);
    }
    launch
}
