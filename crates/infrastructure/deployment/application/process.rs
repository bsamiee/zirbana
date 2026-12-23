use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::Path;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, DeviceRequest, EndpointSettings, HostConfig, PortBinding};
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use tokio::sync::{OnceCell, Semaphore};
use uuid::Uuid;
use zirbana::application::{App, Process};
use zirbana::definition::Document;
use zirbana::environment::Environment;
use zirbana::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use zirbana::identity::{Id, ProcessReference};
use zirbana::local::Container;
use zirbana::names::Name;
use zirbana::process::{Keep, Lifetime, Probe, Ready, Restart, Start};
use zirbana_docker::archive::Entry;
use zirbana_docker::command::Exit;
use zirbana_docker::container::{Wanted, created};
use zirbana_docker::endpoint::{Daemon, Docker};
use zirbana_docker::project::{Label, Project, config_hash, labelled, network};
use zirbana_docker::readiness::{DIGEST, PIN, ready_at};
use zirbana_docker::rollout::{Change, changed, create, inspect_container, plan_container};
use zirbana_docker::{At, DockerError};
use zirbana_placement::resources::Run;
use zirbana_state::environment::Claim;
use zirbana_state::journal::{NativeReceipt, OperationId, OperationOutcome};

use super::image::Runnable;
use super::replacement::{Replacement, Stored, completed, running};
use super::{LaunchFailure, Runtime};
use crate::DeploymentError;
use crate::observation::telemetry::{Instrumentation, RESOURCE_ATTRIBUTES, release_attributes};

// --- [MODELS] --------------------------------------------------------------------------

pub(crate) struct ProcessSettings {
    pub port: Option<NonZero<u16>>,
    pub published: Option<NonZero<u16>>,
    pub entry: Option<Vec<String>>,
    pub ready: Option<Ready<NonZero<u16>>>,
}

#[derive(Clone, Copy)]
pub(super) enum Mode<'labels> {
    Session(&'labels HashMap<String, String>),
    Release { runtime: &'labels Runtime<'labels>, document: &'labels Document, environment: &'labels Environment },
    Task(Option<&'labels DeviceRequest>),
}

pub(super) struct ProcessRun<'configuration> {
    pub reference: ProcessReference,
    replica: Option<NonZero<usize>>,
    volumes: Vec<Stored>,
    wanted: Box<Wanted>,
    pub once: bool,
    port: Option<NonZero<u16>>,
    site: Option<&'configuration [u8]>,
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

pub(super) fn wanted<'configuration>(
    project: &Project,
    daemon: &Daemon,
    app: &App,
    (process, stated, settings): (&Name, &Process, ProcessSettings),
    (mode, replica): (Mode<'_>, Option<NonZero<usize>>),
    image: &Runnable,
    (variables, site): (&[String], Option<&'configuration [u8]>),
) -> Result<ProcessRun<'configuration>, DeploymentError> {
    let ProcessSettings { port, published, entry, ready } = settings;
    let app_name = app.id.name();
    let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
    let invalid = |reason: &str| DeploymentError::AppOption { app: app_name.clone(), reason: format!("{reference} {reason}") };
    let memory = stated.memory.map(|bytes| i64::try_from(bytes.0.get()).map_err(|_| invalid("declares more memory than Docker can represent"))).transpose()?;
    let nano_cpus = stated.cpus.map(|cores| i64::from(cores.get()) * 1_000_000_000);
    let device_requests = match (stated.gpus, mode) {
        (None, _) => None,
        (Some(devices), Mode::Session(_)) => Some(vec![gpu_request(devices)]),
        (Some(_), Mode::Release { runtime, .. }) =>
            Some(vec![runtime.devices.get(&(reference.clone(), replica.unwrap_or(NonZero::<usize>::MIN))).cloned().ok_or_else(|| invalid("has no native GPU assignment"))?]),
        (Some(_), Mode::Task(device)) => Some(vec![device.cloned().ok_or_else(|| invalid("has no native GPU assignment"))?]),
    };
    let durable = matches!(mode, Mode::Release { .. });
    let address = reference.hostname().to_string();
    let container_name = process_name(project, app_name, process, replica);
    let (volumes, mounts) =
        image.volumes.iter().filter(|_| durable).map(|target| Stored::mounted(project, &address, &container_name, target)).collect::<Result<Vec<_>, _>>()?.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
    let (routed, origin) = match mode {
        Mode::Release { runtime, .. } => (runtime.routed.contains(&reference), runtime.origin.filter(|_| runtime.routed.contains(&reference))),
        Mode::Session(_) | Mode::Task(_) => (false, None),
    };
    let published = published.filter(|_| !routed && replica.is_none_or(|replica| replica == NonZero::<usize>::MIN));
    let bridge = network(project).name;
    let exposed = port.map(|port| format!("{port}/tcp"));
    let port_bindings = exposed.clone().map(|key| {
        let loopback = PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: published.map(|fixed| fixed.to_string()) };
        let origin = origin.map(|ip| PortBinding { host_ip: Some(ip.to_string()), host_port: None });
        HashMap::from([(key, Some(core::iter::once(loopback).chain(origin).collect()))])
    });
    let listening = port.map(|target| format!("PORT={target}"));
    let served = site.into_iter().flat_map(|_| core::iter::once("SERVER_ROOT=/public".to_owned()).chain(port.map(|port| format!("SERVER_PORT={port}"))));
    let mut ownership = match mode {
        Mode::Session(session) => session.clone(),
        Mode::Release { .. } | Mode::Task(_) => HashMap::new(),
    };
    ownership.insert(Label::Application.to_string(), address.clone());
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
        Mode::Session(_) | Mode::Task(_) => Vec::new(),
    };
    let telemetry = telemetry.into_iter().filter(|(name, _)| !variables.iter().any(|pair| pair.split_once('=').is_some_and(|(key, _)| key == *name)));
    let instrumented = match mode {
        Mode::Release { runtime, .. } if telemetry.clone().any(|(key, _)| key == RESOURCE_ATTRIBUTES) => Some(runtime.release.id),
        _ => None,
    };
    let base = ContainerCreateBody {
        entrypoint: entry,
        labels: Some(ownership),
        exposed_ports: exposed.map(|key| vec![key]),
        env: Some(variables.iter().cloned().chain(listening).chain(served).chain(telemetry.map(|(name, value)| format!("{name}={value}"))).collect()),
        host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let container = Container {
        id: Id::try_from(process.clone()).map_err(|source| DockerError::Refused(nev![source]))?,
        image: (),
        lifetime: Lifetime::Stable,
        keep: Keep { start: Start::Manual, restart: if stated.once.is_task() { Restart::Never } else { Restart::Always }, ready, stop: stated.keep.stop, .. },
        port,
        on: (),
        ..
    };
    let mut wanted = created(project, &container, base, daemon.gateway, &image.selector, None, &nev![bridge.clone()])?;
    wanted.name = container_name;
    wanted.started = !stated.once.is_task();
    let endpoint = EndpointSettings { aliases: (!stated.once.is_task()).then_some(vec![address]), ..EndpointSettings::default() };
    wanted.body.networking_config.iter_mut().for_each(|config| config.endpoints_config = Some(HashMap::from([(bridge.clone(), endpoint.clone())])));
    let mut labels = wanted.body.labels.take().unwrap_or_default();
    let gate = labelled(Some(&labels), Label::Readiness);
    let config = super::fingerprint(&(config_hash(&wanted.body)?, gate, site))?;
    labels.insert(Label::ConfigHash.to_string(), config);
    if durable {
        labels.insert(Label::Name.to_string(), wanted.name.clone());
    }
    wanted.body.labels = Some(labels);
    Ok(ProcessRun { reference, replica, volumes, wanted: Box::new(wanted), once: stated.once.is_task(), port, site, instrumented })
}

fn attributed(wanted: &Wanted, revision: Uuid) -> Wanted {
    let mut launch = wanted.clone();
    if let Some(attributes) = launch.body.env.iter_mut().flatten().find(|entry| entry.split_once('=').is_some_and(|(key, _)| key == RESOURCE_ATTRIBUTES))
        && let Some((key, value)) = attributes.split_once('=')
    {
        *attributes = format!("{key}={}", release_attributes(value, revision));
        launch.body.labels.get_or_insert_default().insert(Label::Release.to_string(), revision.to_string());
    }
    launch
}

pub(super) async fn run(
    docker: &Docker,
    home: &Path,
    prepared: ProcessRun<'_>,
    (probe, starting, desired_names): (&OnceCell<()>, &Semaphore, &BTreeSet<String>),
    retain_previous: bool,
) -> Result<Launch, DeploymentError> {
    let ProcessRun { reference, replica, volumes, wanted, once, port, site, instrumented } = prepared;
    let (name, image) = (wanted.name.clone(), wanted.image.digest.clone());
    let no_answer = || DockerError::Unanswered { subject: name.clone() };
    let seal = labelled(wanted.body.labels.as_ref(), Label::ConfigHash).ok_or_else(no_answer)?;
    let receipt = once.then(|| super::fingerprint(&(&name, seal)).map(|key| (EngineHome::User(home).path(Location::Completion { container: &key }), key))).transpose()?;
    let prior_completion = match &receipt {
        Some((file, key)) => match fs_err::tokio::read_to_string(file).await {
            Ok(held) => &held == key,
            Err(absent) if absent.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        },
        None => false,
    };
    let (outcome, id, predecessor) = if prior_completion {
        (Outcome::Completed, None, None)
    } else {
        let replacement = Replacement::new(&name)?;
        let mut activated = None;
        let attempt = async {
            let mut preparing = Some(starting.acquire().await.map_err(std::io::Error::other)?);
            if wanted.gate.as_ref().is_some_and(|gate| matches!(gate.probe, Probe::Http(_) | Probe::Tcp(_))) {
                probe.get_or_try_init(async || zirbana_build::acquisition::acquire(docker, &zirbana_build::acquisition::Image::from_reference(PIN, DIGEST)).await).await?;
            }
            let assigned = wanted.body.networking_config.as_ref().and_then(|network| network.endpoints_config.as_ref());
            let reusable = |held: &ContainerInspectResponse| {
                let labels = held.config.as_ref().and_then(|config| config.labels.as_ref());
                let attached = held.network_settings.as_ref().and_then(|network| network.networks.as_ref());
                let connected = || {
                    assigned.iter().flat_map(|networks| networks.iter()).all(|(network, needed)| {
                        let aliases = attached.and_then(|networks| networks.get(network)).and_then(|endpoint| endpoint.aliases.as_deref()).unwrap_or_default();
                        needed.aliases.iter().flatten().all(|alias| aliases.contains(alias))
                    })
                };
                labelled(labels, Label::ConfigHash) == Some(seal) && held.image.as_deref() == Some(image.as_ref()) && ((running(held) && (once || connected())) || (once && completed(held)))
            };
            let observed = Box::pin(replacement.current(docker, &wanted, reusable)).await?;
            let native = match observed.as_ref().filter(|_| !once) {
                Some(held) => {
                    let comparable = instrumented.and_then(|_| labelled(held.config.as_ref()?.labels.as_ref(), Label::Release)?.parse().ok()).map(|revision| attributed(&wanted, revision));
                    Some(plan_container(docker, comparable.as_ref().unwrap_or(&wanted), held).await?)
                }
                None => None,
            };
            let (present, fresh) = match (observed, native) {
                (Some(held), None) if reusable(&held) => (held.id.ok_or_else(no_answer)?, false),
                (Some(held), Some(Change::Probe { .. } | Change::Unchanged { .. })) => (held.id.ok_or_else(no_answer)?, false),
                (Some(held), Some(change @ (Change::Start { .. } | Change::Update { .. }))) => {
                    let started = matches!(change, Change::Start { .. });
                    Box::pin(changed(docker, change)).await?;
                    (held.id.ok_or_else(no_answer)?, started)
                }
                (prior, _) => {
                    for volume in &volumes {
                        volume.kept(docker).await?;
                    }
                    let prepare = async |created: &str| -> Result<(), DeploymentError> {
                        if let Some(bytes) = site {
                            zirbana_docker::archive::stat(docker, created, SITE_FILE).await?.is_none().then_some(()).ok_or_else(|| DeploymentError::AppOption {
                                app: reference.app.name().clone(),
                                reason: format!("already serves its own {SITE_FILE}, which supplies the app's public settings"),
                            })?;
                            docker.put_files(created, "/", [Entry { path: SITE_FILE.trim_start_matches('/'), mode: 0o644, content: bytes, .. }]).await?;
                        }
                        Ok(())
                    };
                    let gate = async |candidate: &str| {
                        drop(preparing.take());
                        let failure = ready_at(docker, &wanted, candidate).await.err();
                        available(docker, &reference, &name, candidate, failure).await.map(drop)
                    };
                    let launch = instrumented.map(|revision| attributed(&wanted, revision));
                    let candidate = Box::pin(replacement.replaced(docker, launch.as_ref().unwrap_or(&wanted), (prior, desired_names), once, (prepare, gate))).await?;
                    activated = Some(candidate.clone());
                    (candidate, true)
                }
            };
            drop(preparing);
            if once {
                if fresh {
                    docker.start_container(&present, None).await.map_err(DockerError::from)?;
                }
                let Exit { status, message } = docker.wait_exit(&present, None).await?;
                let message = exit_message(docker, &present, status, message).await;
                if status != 0 || message.is_some() {
                    return Err(exited(docker, &reference, &name, &present, status, message.unwrap_or_default()).await.into());
                }
                if let Some((file, key)) = receipt {
                    tokio::task::spawn_blocking(move || zirbana_filesystem::replace(&file, 0o600, key.as_bytes())).await.map_err(std::io::Error::from)??;
                }
                Ok((Outcome::Completed, present))
            } else {
                let readiness = if fresh { None } else { ready_at(docker, &wanted, &present).await.err() };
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
            }
        };
        match Box::pin(attempt).await {
            Ok((outcome, id)) => {
                let retained = if retain_previous {
                    replacement.predecessor(docker, &id).await?
                } else {
                    replacement.committed(docker, &wanted).await?;
                    None
                };
                (outcome, Some(id), retained)
            }
            Err(failure) => match Box::pin(replacement.reversed(docker, &wanted, activated.as_deref(), once)).await {
                Ok(()) => return Err(failure),
                Err(rollback) => {
                    let app = reference.app.name();
                    let failed = |source| LaunchFailure { app: app.clone(), source: Box::new(source) };
                    return Err(DeploymentError::Applications(nev![failed(failure), failed(rollback.into())]));
                }
            },
        }
    };
    Ok(Launch { reference, replica, name, id, port, image, predecessor, outcome })
}

pub(crate) async fn task<I: core::borrow::Borrow<Runnable>>(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    app: &App,
    (name, process): (&Name, &Process),
    prepare: impl Future<Output = Result<(I, Vec<String>), DeploymentError>>,
    (device, machine): (Option<&DeviceRequest>, Option<&Id<{ zirbana::identity::Kind::Machine }>>),
    operation: &OperationId,
    claim: &mut Claim<'_>,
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
                zirbana_docker::rollout::retired(docker, container).await?;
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
        let observed = inspect_container(docker, id).await?;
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
    let ProcessRun { mut wanted, .. } = wanted(project, daemon, app, (name, process, exact), (Mode::Task(device.or(local.as_ref())), None), image, (&variables, None))?;
    let unique = format!("{}.{}", wanted.name, request.simple());
    wanted.name.clone_from(&unique);
    wanted.body.labels.get_or_insert_default().insert(Label::Name.to_string(), unique.clone());
    let seal = labelled(wanted.body.labels.as_ref(), Label::ConfigHash);
    let observed = inspect_container(docker, prior.as_ref().map_or(unique.as_str(), |(id, _)| id.as_str())).await?;
    let lost = || failed(format!("{reference} creation was recorded, but its native container is missing"));
    let (id, status, code, message) = match (prior.as_ref(), observed) {
        (_, Some(found))
            if {
                let actual = found.config.as_ref().and_then(|config| config.labels.as_ref());
                [Label::Project, Label::Name, Label::Application].into_iter().all(|field| labelled(actual, field) == labelled(wanted.body.labels.as_ref(), field))
                    && labelled(actual, Label::ConfigHash) == seal
                    && found.image.as_deref() == Some(image.selector.digest.as_ref())
            } =>
        {
            let id = found.id.ok_or_else(|| DockerError::Unanswered { subject: unique.clone() })?;
            let state = found.state.ok_or_else(|| DockerError::Unanswered { subject: unique.clone() })?;
            let message = exit_reason(&state);
            (id, state.status, state.exit_code, message)
        }
        (Some(_), None) => return Err(lost()),
        (_, Some(found)) => return Err(DockerError::Held(nev![zirbana_docker::Held { name: unique.clone(), holder: zirbana_docker::Holder::Container(found.id) }]).into()),
        (None, None) => (create(docker, &unique, wanted.body.clone()).await?, Some(ContainerStateStatusEnum::CREATED), None, None),
    };
    let record = |exit| NativeReceipt::Task { container: id.clone(), exit };
    claim.receive(operation, record(None)).await?;
    let exit = match status {
        Some(ContainerStateStatusEnum::EXITED) => Exit { status: code.ok_or_else(|| DockerError::Unanswered { subject: unique.clone() })?, message },
        Some(ContainerStateStatusEnum::CREATED | ContainerStateStatusEnum::RUNNING) => {
            if status == Some(ContainerStateStatusEnum::CREATED) {
                docker.start_container(&id, None).await.map_err(DockerError::from)?;
            }
            docker.wait_exit(&id, None).await?
        }
        _ => return Err(failed(format!("{reference} has an unresolved native status {status:?}"))),
    };
    settle_task((docker, &reference, &unique, &id, exit), (claim, operation)).await
}

async fn settle_task(
    (docker, reference, name, id, Exit { status, message }): (&Docker, &ProcessReference, &str, &str, Exit),
    (claim, operation): (&mut Claim<'_>, &OperationId),
) -> Result<(), DeploymentError> {
    let message = exit_message(docker, id, status, message).await;
    let evidence = NativeReceipt::Task { container: id.to_owned(), exit: Some(status) };
    match (status, message) {
        (0, None) => {
            claim.complete(operation, evidence, Timestamp::now()).await?;
            Ok(zirbana_docker::rollout::retired(docker, id).await?)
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

fn stated_local_device(process: &Process, machine: Option<&Id<{ zirbana::identity::Kind::Machine }>>) -> Option<DeviceRequest> { process.gpus.filter(|_| machine.is_none()).map(gpu_request) }

fn exit_reason(state: &ContainerState) -> Option<String> {
    (state.oom_killed == Some(true)).then(|| "Docker killed the process after it ran out of memory".to_owned()).or_else(|| state.error.clone().filter(|error| !error.is_empty()))
}

async fn exit_message(docker: &Docker, id: &str, status: i64, message: Option<String>) -> Option<String> {
    match (status, message.filter(|message| !message.is_empty())) {
        (0, message) | (_, message @ Some(_)) => message,
        (_, None) => inspect_container(docker, id).await.ok().flatten().and_then(|container| exit_reason(container.state.as_ref()?)),
    }
}

async fn available(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, failure: Option<NEVec<DockerError>>) -> Result<ContainerInspectResponse, DeploymentError> {
    let observed = inspect_container(docker, id).await?;
    match observed {
        Some(actual) if running(&actual) => failure.map_or(Ok(actual), |failure| Err(failure.into())),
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
                None => Err(failure.map_or_else(|| DockerError::Unanswered { subject: name.to_owned() }.into(), DeploymentError::from)),
            }
        }
        None => Err(failure.map_or_else(|| DockerError::Unanswered { subject: name.to_owned() }.into(), DeploymentError::from)),
    }
}

async fn exited(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, status: i64, reason: String) -> DockerError {
    let logs = docker.tail_logs(id, 10, 4096, Duration::from(Ready::within()) / 16).await.unwrap_or_default();
    let said = [reason.as_str(), logs.trim()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
    DockerError::Exited { at: At::Container(name.to_owned()), command: reference.to_string(), status, said }
}
