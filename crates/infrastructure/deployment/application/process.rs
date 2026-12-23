use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, DeviceRequest, EndpointSettings, HostConfig, Mount, MountType, PortBinding, VolumeCreateRequest,
};
use futures::future::OptionFuture;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use tokio::sync::{OnceCell, Semaphore};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Once, Process, Ready, Restart, Start, Supervision};
use zirbana::container::{Container, Lifetime};
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, ProcessReference};
use zirbana_docker::containers::exec::Exit;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::probe_image;
use zirbana_docker::containers::ports::bindings;
use zirbana_docker::containers::{id_of, is_completed, is_running, labels};
use zirbana_docker::projects::plan::Change;
use zirbana_docker::projects::replacement::{Failure, Member, Replaced, Retention};
use zirbana_docker::{Conflict, ConflictOwner, ContainerSpec, Daemon, Docker, DockerError, Label, Project};
use zirbana_placement::PlanError;
use zirbana_placement::resources::Run;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationId, OperationOutcome};

use super::image::Runnable;
use super::{LaunchFailure, Runtime};
use crate::DeploymentError;
use crate::containers::spec;
use crate::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use crate::observation::telemetry::{Instrumentation, RESOURCE_ATTRIBUTES, release_attributes};
use crate::ownership::{NAMESPACE, WorkloadLabel, has_same_owner, labelled};
use crate::record::Deployed;

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct ProcessSettings {
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub entry: Option<Vec<String>>,
    pub ready: Option<Ready<NonZero<u16>>>,
}

#[derive(Clone, Copy)]
pub(super) enum Mode<'run> {
    Session,
    Release { runtime: &'run Runtime<'run>, document: &'run Document, environment: &'run Environment },
    Task(Option<&'run DeviceRequest>),
}

pub(super) struct ProcessRun {
    pub reference: ProcessReference,
    replica: Option<NonZero<usize>>,
    volumes: Vec<VolumeCreateRequest>,
    spec: Box<ContainerSpec>,
    pub once: bool,
    port: Option<NonZero<u16>>,
    instrumented: Option<Uuid>,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub reference: ProcessReference,
    pub replica: Option<NonZero<usize>>,
    pub name: String,
    pub id: Option<String>,
    pub port: Option<NonZero<u16>>,
    pub image: Digest,
    pub predecessor: Option<String>,
    outcome: Outcome,
}

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    Ready { endpoint: Option<SocketAddr> },
    Completed,
}

impl Launch {
    #[must_use]
    pub const fn continuous(&self) -> bool { matches!(self.outcome, Outcome::Ready { .. }) }

    #[must_use]
    pub const fn endpoint(&self) -> Option<SocketAddr> {
        match self.outcome {
            Outcome::Ready { endpoint } => endpoint,
            Outcome::Completed => None,
        }
    }
}

impl core::fmt::Display for Launch {
    fn fmt(&self, out: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let Self { reference, replica, image, outcome, .. } = self;
        write!(out, "{reference}")?;
        if let Some(replica) = replica {
            write!(out, " replica {replica}")?;
        }
        match outcome {
            Outcome::Ready { endpoint: Some(endpoint) } => write!(out, " ready at {endpoint} ({image})"),
            Outcome::Ready { endpoint: None } => write!(out, " ready ({image})"),
            Outcome::Completed => write!(out, " completed ({image})"),
        }
    }
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const SITE_FILE: &str = "/public/zirbana.json";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn process_name(project: &Project, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> String {
    match replica {
        Some(replica) => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}.{replica}"),
        None => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}"),
    }
}

pub(crate) fn settings(app: &App, (process, stated): (&Name, &Process)) -> Result<ProcessSettings, DeploymentError> {
    let run = Run::local(app, process, stated)?;
    let entry = run.command(&app.source)?.map(|words| words.iter().cloned().collect());
    Ok(ProcessSettings { port: run.port, published: run.published, entry, ready: run.keep.ready })
}

pub(super) fn wanted(
    project: &Project,
    daemon: &Daemon,
    app: &App,
    (process, stated, settings): (&Name, &Process, ProcessSettings),
    (mode, replica): (Mode<'_>, Option<NonZero<usize>>),
    image: &Runnable,
    (variables, site): (&[String], Option<&[u8]>),
) -> Result<ProcessRun, DeploymentError> {
    let ProcessSettings { port, published, entry, ready } = settings;
    let app_name = app.id.name();
    let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
    let invalid = |reason: &str| DeploymentError::AppOption { app: app_name.clone(), reason: format!("{reference} {reason}") };
    let memory = stated.memory.map(|bytes| i64::try_from(bytes.0.get()).map_err(|_| invalid("declares more memory than Docker can represent"))).transpose()?;
    let nano_cpus = stated.cpus.map(|cores| i64::from(cores.get()) * 1_000_000_000);
    let device_requests = match (stated.gpus, mode) {
        (None, _) => None,
        (Some(devices), Mode::Session) => Some(vec![gpu_request(devices)]),
        (Some(_), Mode::Release { runtime, .. }) =>
            Some(vec![runtime.devices.get(&(reference.clone(), replica.unwrap_or(NonZero::<usize>::MIN))).cloned().ok_or_else(|| invalid("has no native GPU assignment"))?]),
        (Some(_), Mode::Task(device)) => Some(vec![device.cloned().ok_or_else(|| invalid("has no native GPU assignment"))?]),
    };
    let durable = matches!(mode, Mode::Release { .. });
    let address = reference.hostname().to_string();
    let container_name = process_name(project, app_name, process, replica);
    let (volumes, mounts) =
        image.volumes.iter().filter(|_| durable).map(|target| storage(&address, &container_name, target)).collect::<Result<Vec<_>, _>>()?.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
    let (routed, origin) = match mode {
        Mode::Release { runtime, .. } => (runtime.routed.contains(&reference), runtime.origin.filter(|_| runtime.routed.contains(&reference))),
        Mode::Session | Mode::Task(_) => (false, None),
    };
    let published = published.filter(|_| !routed && replica.is_none_or(|replica| replica == NonZero::<usize>::MIN));
    let bridge = project.network().name;
    let exposed = port.map(|port| format!("{port}/tcp"));
    let port_bindings = exposed.clone().map(|key| {
        let loopback = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: published.map(|fixed| fixed.to_string()) };
        let origin = origin.map(|ip| PortBinding { host_ip: Some(ip.to_string()), host_port: None });
        HashMap::from([(key, Some(core::iter::once(loopback).chain(origin).collect()))])
    });
    let listening = port.map(|target| format!("PORT={target}"));
    let served = site.into_iter().flat_map(|_| core::iter::once("SERVER_ROOT=/public".to_owned()).chain(port.map(|port| format!("SERVER_PORT={port}"))));
    let telemetry = match mode {
        Mode::Release { document, environment, .. } => Instrumentation {
            namespace: document.backend.as_ref(),
            environment: environment.id.name().as_ref(),
            service: app_name.as_ref(),
            instance: &container_name,
            revision: None,
            process: Some(&address),
            settings: environment.telemetry.as_ref().or(document.telemetry.as_ref()),
        }
        .variables(&app.source),
        Mode::Session | Mode::Task(_) => Vec::new(),
    };
    let telemetry = telemetry.into_iter().filter(|(name, _)| !variables.iter().any(|pair| pair.split_once('=').is_some_and(|(key, _)| key == *name)));
    let instrumented = match mode {
        Mode::Release { runtime, .. } if telemetry.clone().any(|(key, _)| key == RESOURCE_ATTRIBUTES) => Some(runtime.release.id),
        _ => None,
    };
    let base = ContainerCreateBody {
        entrypoint: entry,
        labels: Some(HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), address.clone()), (NAMESPACE.key(Label::Manager), "application".to_owned())])),
        exposed_ports: exposed.map(|key| vec![key]),
        env: Some(variables.iter().cloned().chain(listening).chain(served).chain(telemetry.map(|(name, value)| format!("{name}={value}"))).collect()),
        host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let container = Container {
        id: Id::try_from(process.clone()).map_err(PlanError::from)?,
        image: (),
        lifetime: Lifetime::Stable,
        keep: Supervision { start: Start::Manual, restart: if stated.once.is_task() { Restart::Never } else { Restart::Always }, ready, stop: stated.keep.stop, .. },
        port,
        on: (),
        ..
    };
    let endpoint = EndpointSettings { aliases: (!stated.once.is_task()).then_some(vec![address]), ..EndpointSettings::default() };
    let mut spec = spec(project, &container, base, daemon.gateway, &image.reference, &nev![bridge.clone()])?;
    spec.identity.clone_from(&container_name);
    spec.name = container_name;
    spec.started = !stated.once.is_task();
    spec.uploads = site.into_iter().map(|bytes| Upload { path: SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.to_vec().into(), .. }).collect();
    spec.body.networking_config.iter_mut().for_each(|config| config.endpoints_config = Some(HashMap::from([(bridge.clone(), endpoint.clone())])));
    Ok(ProcessRun { reference, replica, volumes, spec: Box::new(spec), once: stated.once.is_task(), port, instrumented })
}

fn storage(application: &str, container: &str, target: &str) -> Result<(VolumeCreateRequest, Mount), DeploymentError> {
    let name = format!("{RESOURCE_PREFIX}{}", super::fingerprint(&(container, target, Option::<&str>::None))?);
    let labels = HashMap::from([(NAMESPACE.key(WorkloadLabel::Application), application.to_owned()), (NAMESPACE.key(Label::Name), container.to_owned())]);
    let mount = Mount { typ: Some(MountType::VOLUME), source: Some(name.clone()), target: Some(target.to_owned()), ..Mount::default() };
    Ok((VolumeCreateRequest { name: Some(name), labels: Some(labels), ..VolumeCreateRequest::default() }, mount))
}

fn attributed(spec: &ContainerSpec, revision: Uuid) -> ContainerSpec {
    let mut launch = spec.clone();
    if let Some(attributes) = launch.body.env.iter_mut().flatten().find(|entry| entry.split_once('=').is_some_and(|(key, _)| key == RESOURCE_ATTRIBUTES))
        && let Some((key, value)) = attributes.split_once('=')
    {
        *attributes = format!("{key}={}", release_attributes(value, revision));
        launch.body.labels.get_or_insert_default().insert(NAMESPACE.key(WorkloadLabel::Release), revision.to_string());
    }
    launch
}

async fn reusable(docker: &Docker, spec: &ContainerSpec, once: bool, instrumented: Option<Uuid>, held: &ContainerInspectResponse) -> Result<Option<Change>, DockerError> {
    let revision = instrumented.and_then(|_| labelled(labels(held), WorkloadLabel::Release)?.parse().ok());
    let comparable = revision.map_or(Cow::Borrowed(spec), |revision| Cow::Owned(attributed(spec, revision)));
    if once {
        let same = comparable.differences(held)?.is_empty() && (is_running(held) || is_completed(held));
        return Ok(same.then(|| Change::Unchanged { name: spec.name.clone() }));
    }
    Ok(match docker.plan_container(&comparable, held).await? {
        Change::Recreate { .. } => None,
        change => Some(change),
    })
}

async fn port_holder(docker: &Docker, spec: &ContainerSpec, application: &Name, desired: &BTreeSet<String>) -> Result<Option<String>, DockerError> {
    let fixed = bindings(spec.body.host_config.as_ref().and_then(|host| host.port_bindings.as_ref())).filter_map(|(_, _, port)| port).collect::<BTreeSet<_>>();
    if fixed.is_empty() {
        return Ok(None);
    }
    let project = &spec.project;
    let owner = project.labels();
    Ok(docker.project_containers(project).await?.into_iter().find_map(|held| {
        let labels = held.labels.as_ref();
        let same = labelled(labels, WorkloadLabel::Application).and_then(|address| address.split_once('.')).is_some_and(|(app, _)| app == application.as_ref());
        let publishes = held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port));
        let desired = held.names.iter().flatten().any(|name| desired.contains(name.trim_start_matches('/')));
        (same && publishes && !desired && project.runs_currently(&held) && has_same_owner(labels, Some(&owner))).then_some(held.id).flatten()
    }))
}

pub(super) async fn run(
    docker: &Docker,
    home: &Path,
    prepared: ProcessRun,
    (probe, starting, desired_names): (&OnceCell<()>, &Semaphore, &BTreeSet<String>),
    retain_previous: bool,
) -> Result<Launch, DeploymentError> {
    let ProcessRun { reference, replica, volumes, spec, once, port, instrumented } = prepared;
    let (project, name, image) = (&spec.project, spec.name.clone(), spec.image.digest.clone());
    let no_answer = || DockerError::Missing { subject: name.clone() };
    let receipt = once.then(|| completion(home, &spec)).transpose()?;
    let prior_completion = match &receipt {
        Some((file, key)) => match fs_err::tokio::read_to_string(file).await {
            Ok(held) => &held == key,
            Err(absent) if absent.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        },
        None => false,
    };
    if prior_completion {
        return Ok(Launch { reference, replica, name, id: None, port, image, predecessor: None, outcome: Outcome::Completed });
    }
    docker.recover_replacements(project, Some(&name)).await?;
    let mut activated = None;
    let attempt = async {
        let mut preparing = Some(starting.acquire().await.map_err(std::io::Error::other)?);
        if spec.probe.runs_in_helper() {
            probe.get_or_try_init(async || docker.acquire(&probe_image()?, None).await.map(drop)).await?;
        }
        let observe = async || {
            let held = docker.container(&name).await?;
            let change = OptionFuture::from(held.as_ref().map(|held| reusable(docker, &spec, once, instrumented, held))).await.transpose()?.flatten();
            Ok::<_, DockerError>((held, change))
        };
        let (mut held, mut change) = observe().await?;
        if change.is_none() && !docker.predecessors(project, &name).await?.is_empty() {
            if held.as_ref().is_some_and(|held| is_running(held) || is_completed(held)) {
                docker.complete_handover(project, &name).await?;
            } else {
                docker.roll_back_handover(project, &name).await?;
                (held, change) = observe().await?;
            }
        }
        let (present, fresh) = match (held, change) {
            (Some(held), Some(change)) => {
                let started = matches!(change, Change::Start { .. });
                if matches!(change, Change::Start { .. } | Change::Update { .. }) {
                    Box::pin(docker.apply_change(project, change, Retention::Remove)).await?;
                }
                (id_of(&held)?.to_owned(), started)
            }
            (held, _) => {
                for volume in volumes {
                    docker.ensure_volume(&project.namespace, volume).await?;
                }
                let predecessor = match held {
                    Some(held) => Some(id_of(&held)?.to_owned()),
                    None => port_holder(docker, &spec, reference.app.name(), desired_names).await?,
                };
                let prepare = async |member: &ContainerSpec, created: &str| -> Result<(), DeploymentError> {
                    let served = OptionFuture::from((!member.uploads.is_empty()).then(|| docker.file_status(created, SITE_FILE))).await.transpose()?.flatten();
                    served.is_none().ok_or_else(|| DeploymentError::AppOption {
                        app: reference.app.name().clone(),
                        reason: format!("already serves its own {SITE_FILE}, which supplies the app's public settings"),
                    })
                };
                let ready = async |member: &ContainerSpec, candidate: &str| {
                    drop(preparing.take());
                    let failure = docker.wait_ready(member, candidate).await.err();
                    available(docker, &reference, &name, candidate, failure).await.map(drop)
                };
                let launch = instrumented.map_or(Cow::Borrowed(spec.as_ref()), |revision| Cow::Owned(attributed(&spec, revision)));
                let members = nev![Member { spec: &launch, predecessor }];
                let replaced = Box::pin(docker.replace(project, &name, members, Retention::Keep, prepare, ready)).await;
                let Replaced { containers, .. } = replaced.map_err(|Failure { cause, recovery }| unrecovered(&reference, cause, recovery.map_err(DeploymentError::from)))?;
                let candidate = containers.into_iter().next().ok_or_else(no_answer)?;
                activated = Some(candidate.clone());
                (candidate, true)
            }
        };
        drop(preparing);
        if once {
            if fresh {
                docker.api().start_container(&present, None).await.map_err(DockerError::from)?;
            }
            let Exit { status, message } = docker.wait_exit(&present, None).await?;
            let message = exit_message(docker, &present, status, message).await;
            if status != 0 || message.is_some() {
                return Err(exited(docker, &reference, &name, &present, status, message.unwrap_or_default()).await.into());
            }
            if let Some((file, key)) = receipt {
                tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, key.as_bytes())).await.map_err(std::io::Error::from)??;
            }
            return Ok((Outcome::Completed, present));
        }
        let readiness = if fresh { None } else { docker.wait_ready(&spec, &present).await.err() };
        let actual = available(docker, &reference, &name, &present, readiness).await?;
        let published = port
            .map(|target| {
                let key = format!("{target}/tcp");
                actual
                    .network_settings
                    .as_ref()
                    .and_then(|network| network.ports.as_ref())
                    .and_then(|bound| bound.get(&key))
                    .and_then(Option::as_ref)
                    .and_then(|bindings| {
                        bindings
                            .iter()
                            .filter_map(|binding| Some(SocketAddr::new(binding.host_ip.as_ref()?.parse().ok()?, binding.host_port.as_ref()?.parse().ok()?)))
                            .find(|addr| addr.ip().is_loopback())
                    })
                    .ok_or_else(no_answer)
            })
            .transpose()?;
        Ok((Outcome::Ready { endpoint: published }, present))
    };
    match Box::pin(attempt).await {
        Ok((outcome, id)) => {
            let predecessor = if retain_previous {
                docker.predecessors(project, &name).await?.into_iter().next()
            } else {
                docker.complete_handover(project, &name).await?;
                None
            };
            Ok(Launch { reference, replica, name, id: Some(id), port, image, predecessor, outcome })
        }
        Err(failure) => {
            let undone = OptionFuture::from(activated.map(|candidate| Box::pin(withdraw(docker, &spec, candidate, once)))).await.transpose();
            Err(unrecovered(&reference, failure, undone.map(drop)))
        }
    }
}

fn completion(home: &Path, spec: &ContainerSpec) -> Result<(PathBuf, String), DeploymentError> {
    let labels = spec.labels()?;
    let configuration = [Label::ConfigHash, Label::Uploads].map(|label| labelled(Some(&labels), label));
    let key = super::fingerprint(&(&spec.name, configuration))?;
    Ok((EngineHome::User(home).path(Location::Completion { container: &key }), key))
}

async fn withdraw(docker: &Docker, spec: &ContainerSpec, candidate: String, once: bool) -> Result<(), DeploymentError> {
    let held = docker.container(&candidate).await?;
    if once && held.is_some_and(|held| is_running(&held) || is_completed(&held)) {
        return Ok(());
    }
    if docker.predecessors(&spec.project, &spec.name).await?.is_empty() { Ok(docker.stop_and_remove(&candidate).await?) } else { Ok(docker.roll_back_handover(&spec.project, &spec.name).await?) }
}

fn unrecovered(reference: &ProcessReference, failure: DeploymentError, recovery: Result<(), DeploymentError>) -> DeploymentError {
    let failed = |source| LaunchFailure { app: reference.app.name().clone(), source: Box::new(source) };
    match recovery {
        Ok(()) => failure,
        Err(recovery) => DeploymentError::Applications(nev![failed(failure), failed(recovery)]),
    }
}

pub(crate) async fn task<I: core::borrow::Borrow<Runnable>>(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process): (&Name, &Process),
    prepare: impl Future<Output = Result<(I, Vec<String>), DeploymentError>>,
    (device, machine): (Option<&DeviceRequest>, Option<&Id<{ zirbana::reference::Kind::Machine }>>),
    operation: &OperationId,
    claim: &mut Claim<'_, Deployed>,
) -> Result<(), DeploymentError> {
    let failed = |reason| DeploymentError::AppOption { app: app.id.name().clone(), reason };
    let held = claim.state().journal().get(operation);
    if let Some(entry) = held
        && entry.machine() != machine
    {
        return Err(failed(format!("{operation} was recorded on a different machine")));
    }
    match held.and_then(|entry| entry.outcome()) {
        Some(OperationOutcome::Applied) => {
            if let Some(NativeReceipt::Task { container, exit: Some(0) }) = held.and_then(|entry| entry.receipts().last()) {
                docker.stop_and_remove(container).await?;
            }
            return Ok(());
        }
        Some(OperationOutcome::Rejected { reason }) => return Err(failed(reason.clone())),
        None => (),
    }
    let prior = held.and_then(|entry| {
        entry.receipts().iter().rev().find_map(|receipt| match receipt {
            NativeReceipt::Task { container, exit } => Some((container.clone(), *exit)),
            _ => None,
        })
    });
    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
    if let Some((id, Some(exit))) = &prior {
        let observed = docker.container(id).await?;
        let label = observed.as_ref().and_then(|container| container.name.as_deref()).map_or(id.as_str(), |raw| raw.trim_start_matches('/'));
        let message = observed.as_ref().and_then(|container| exit_reason(container.state.as_ref()?));
        return settle_task((docker, &reference, label, id, Exit { status: *exit, message }), (claim, operation)).await;
    }
    let (prepared, variables) = prepare.await?;
    let image = prepared.borrow();
    let request = match held {
        Some(entry) => entry.request(),
        None => claim.intend(operation, Timestamp::now(), machine.cloned()).await?,
    };
    let exact = settings(app, (name, process))?;
    let local = stated_local_device(process, machine);
    let ProcessRun { mut spec, .. } = wanted(project, daemon, app, (name, process, exact), (Mode::Task(device.or(local.as_ref())), None), image, (&variables, None))?;
    let unique = format!("{}.{}", spec.name, request.simple());
    spec.name.clone_from(&unique);
    spec.identity.clone_from(&unique);
    let observed = docker.container(prior.as_ref().map_or(unique.as_str(), |(id, _)| id.as_str())).await?;
    let (id, status, code, message) = match (prior.as_ref(), observed) {
        (_, Some(found)) if project.owns(labels(&found)) && labelled(labels(&found), Label::Name) == Some(&unique) && spec.differences(&found)?.is_empty() => {
            let id = found.id.ok_or_else(|| DockerError::Missing { subject: unique.clone() })?;
            let state = found.state.ok_or_else(|| DockerError::Missing { subject: unique.clone() })?;
            let message = exit_reason(&state);
            (id, state.status, state.exit_code, message)
        }
        (Some(_), None) if matches!(process.once, Once::Seed { .. }) =>
            return Err(failed(format!("{reference} was started, and its container is gone. Whether it changed the new database is unknown"))),
        (_, Some(found)) => return Err(DockerError::from(Conflict { name: unique.clone(), owner: ConflictOwner::Container(found.id) }).into()),
        (_, None) => (docker.create(&spec).await?, Some(ContainerStateStatusEnum::CREATED), None, None),
    };
    let record = |exit| NativeReceipt::Task { container: id.clone(), exit };
    claim.receive(operation, record(None)).await?;
    let exit = match status {
        Some(ContainerStateStatusEnum::EXITED) => Exit { status: code.ok_or_else(|| DockerError::Missing { subject: unique.clone() })?, message },
        Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::RUNNING) => {
            if status == Some(ContainerStateStatusEnum::CREATED) {
                docker.api().start_container(&id, None).await.map_err(DockerError::from)?;
            }
            docker.wait_exit(&id, None).await?
        }
        _ => return Err(failed(format!("{reference} has an unresolved native status {status:?}"))),
    };
    settle_task((docker, &reference, &unique, &id, exit), (claim, operation)).await
}

async fn settle_task(
    (docker, reference, name, id, Exit { status, message }): (&Docker, &ProcessReference, &str, &str, Exit),
    (claim, operation): (&mut Claim<'_, Deployed>, &OperationId),
) -> Result<(), DeploymentError> {
    let message = exit_message(docker, id, status, message).await;
    let evidence = NativeReceipt::Task { container: id.to_owned(), exit: Some(status) };
    match (status, message) {
        (0, None) => {
            claim.complete(operation, evidence, Timestamp::now()).await?;
            Ok(docker.stop_and_remove(id).await?)
        }
        (code, message) => {
            let reason = message.as_ref().map_or_else(|| format!("{reference} exited with status {code}"), |message| format!("{reference} exited with status {code} ({message})"));
            claim
                .update(|state| {
                    state.journal_mut().receive(operation, evidence)?;
                    state.journal_mut().finish(operation, OperationOutcome::Rejected { reason }, Timestamp::now())
                })
                .await?;
            Err(exited(docker, reference, name, id, code, message.unwrap_or_default()).await.into())
        }
    }
}

fn gpu_request(devices: NonZero<u16>) -> DeviceRequest {
    DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }
}

fn stated_local_device(process: &Process, machine: Option<&Id<{ zirbana::reference::Kind::Machine }>>) -> Option<DeviceRequest> { process.gpus.filter(|_| machine.is_none()).map(gpu_request) }

fn exit_reason(state: &ContainerState) -> Option<String> {
    (state.oom_killed == Some(true)).then(|| "Docker killed the process after it ran out of memory".to_owned()).or_else(|| state.error.clone().filter(|error| !error.is_empty()))
}

async fn exit_message(docker: &Docker, id: &str, status: i64, message: Option<String>) -> Option<String> {
    match (status, message.filter(|message| !message.is_empty())) {
        (0, message) | (_, message @ Some(_)) => message,
        (_, None) => docker.container(id).await.ok().flatten().and_then(|container| exit_reason(container.state.as_ref()?)),
    }
}

async fn available(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, failure: Option<NEVec<DockerError>>) -> Result<ContainerInspectResponse, DeploymentError> {
    let observed = docker.container(id).await?;
    match observed {
        Some(actual) if is_running(&actual) => failure.map_or(Ok(actual), |failure| Err(failure.into())),
        Some(actual) => {
            let state = actual.state.unwrap_or_default();
            if state.paused == Some(true)
                && let Some(failure) = failure
            {
                return Err(failure.into());
            }
            let reason = exit_reason(&state).unwrap_or_default();
            match state.exit_code {
                Some(status) => Err(exited(docker, reference, name, id, status, reason).await.into()),
                None => Err(failure.map_or_else(|| DockerError::Missing { subject: name.to_owned() }.into(), DeploymentError::from)),
            }
        }
        None => Err(failure.map_or_else(|| DockerError::Missing { subject: name.to_owned() }.into(), DeploymentError::from)),
    }
}

async fn exited(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, status: i64, reason: String) -> DockerError {
    let logs = docker.tail_logs(id, 10, 4096, Duration::from(Ready::within()) / 16).await.unwrap_or_default();
    let stderr = [reason.as_str(), logs.trim()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
    DockerError::Exited { container: name.to_owned(), command: reference.to_string(), status, stderr }
}
