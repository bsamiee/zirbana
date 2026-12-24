use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, DeviceRequest, EndpointSettings, HostConfig, Mount, MountType, PortBinding};
use nonempty_collections::nev;
use url::Host;
use zirbana::app::App;
use zirbana::app::process::{Process, Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, ProcessReference};
use zirbana_docker::containers::Provenance;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::projects::replacement::Retention;
use zirbana_docker::{ContainerSpec, Daemon, Label, Project};
use zirbana_placement::resources::Run;
use zirbana_registry::PinnedImage;

use super::Runtime;
use super::configuration::Configuration;
use super::image::Runnable;
use crate::DeploymentError;
use crate::containers::spec;
use crate::host::paths::RESOURCE_PREFIX;
use crate::observation::telemetry::{Instrumentation, RESOURCE_ATTRIBUTES, release_attributes};
use crate::ownership::{NAMESPACE, WorkloadLabel};

// --- [VALUES] --------------------------------------------------------------------------

const SITE_FILE: &str = "/public/zirbana.json";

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
    pub(super) spec: Box<ContainerSpec>,
    pub(super) once: bool,
    pub(super) port: Option<NonZero<u16>>,
    pub(super) names: BTreeSet<Name>,
}

impl ProcessContainer {
    pub(super) fn new(
        (project, daemon): (&Project, &Daemon),
        app: &App,
        (process, stated, settings): (&Name, &Process, ProcessSettings),
        (mode, replica, copies): (Mode<'_>, Option<NonZero<usize>>, usize),
        image: &Runnable,
        Configuration { variables, site }: &Configuration,
    ) -> Result<Self, DeploymentError> {
        const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
        let ProcessSettings { port, published, entry, ready } = settings;
        let app_name = app.id.name();
        let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
        let once = stated.run.is_task();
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
        let mounts = image.volumes.iter().filter(|_| release.is_some()).map(|target| storage(&name, target)).collect::<Result<Vec<_>, _>>()?;
        let routed = release.is_some_and(|(runtime, ..)| runtime.is_routed);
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
        let provenance = release.map_or_default(|(runtime, ..)| {
            let revision = runtime.release.id;
            let attributes = telemetry.iter().filter(|(key, _)| *key == RESOURCE_ATTRIBUTES).map(|(key, value)| ((*key).to_owned(), release_attributes(value, revision)));
            Provenance { labels: BTreeMap::from([(NAMESPACE.key(WorkloadLabel::Release), revision.to_string())]), variables: attributes.collect() }
        });
        let env = variables.iter().map(|(key, value)| format!("{key}={value}")).chain(listening).chain(served).chain(telemetry.into_iter().map(|(key, value)| format!("{key}={value}"))).collect();
        let base = ContainerCreateBody {
            entrypoint: entry,
            labels: Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), address.clone()), (NAMESPACE.key(Label::Manager), "application".to_owned())])),
            exposed_ports: exposed.map(|key| vec![key]),
            env: Some(env),
            host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
            ..ContainerCreateBody::default()
        };
        let keep = Supervision { start: Start::Manual, restart: if once { Restart::Never } else { Restart::Always }, ready, stop: stated.keep.stop, .. };
        let container = Container { id: Id::try_from(process.clone())?, image: (), lifetime: Lifetime::Stable, keep, port, on: (), .. };
        let endpoint = EndpointSettings { aliases: (!once && copies > 1).then(|| vec![address]), ..EndpointSettings::default() };
        let pinned = PinnedImage { reference: image.reference.name.clone(), digest: image.reference.digest.clone(), credential: None };
        let mut spec = spec(project, &container, base, daemon.gateway, &pinned, &nev![bridge.clone()])?;
        spec.body.networking_config.iter_mut().for_each(|config| config.endpoints_config = Some(HashMap::from([(bridge.clone(), endpoint.clone())])));
        let uploads = site.iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. }).collect();
        let (retention, drain) = release.map_or((Retention::Remove, Duration::ZERO), |_| (Retention::Keep, spec.drain));
        let spec = Box::new(ContainerSpec { identity: name.clone(), name, started: !once, uploads, retention, drain, provenance, ..spec });
        Ok(Self { reference, replica, spec, once, port, names: app.names().cloned().collect() })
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

pub(crate) fn hostnames<'run>(project: &Project, runs: impl IntoIterator<Item = (&'run ProcessReference, Option<NonZero<usize>>)>) -> BTreeMap<ProcessReference, Host<String>> {
    let network = project.network().name;
    let hosts = runs.into_iter().map(|(run, replica)| (run.clone(), Host::Domain(format!("{}.{network}", process_name(project, run.app.name(), &run.process, replica)))));
    hosts.collect()
}

fn storage(container: &str, target: &str) -> Result<Mount, DeploymentError> {
    let source = Some(format!("{RESOURCE_PREFIX}{}", super::fingerprint(&(container, target, Option::<&str>::None))?));
    Ok(Mount { typ: Some(MountType::VOLUME), source, target: Some(target.to_owned()), ..Mount::default() })
}
