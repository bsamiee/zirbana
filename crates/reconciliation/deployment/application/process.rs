use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::Path;

use bollard::body_full;
use bollard::errors::Error;
use bollard::models::{ContainerCreateBody, ContainerInspectResponse, DeviceRequest, EndpointSettings, HostConfig, PortBinding};
use bollard::query_parameters::{LogsOptions, UploadToContainerOptions};
use futures::TryStreamExt;
use nonempty_collections::{NEVec, nev};
use tokio::sync::{OnceCell, Semaphore};
use zirbana_docker::{At, DIGEST, Daemon, Docker, DockerError, Label, PIN, Project, Wanted, archived, created, inspect_container, labelled, network, ready_at, staged};
use zirbana_document::{App, Base, Container, Http, Id, Keep, Lifetime, Name, Probe, Process, ProcessReference, Ready, Restart, Source, Start};
use zirbana_plan::{EngineHome, OWN, Own, kept};

use super::ApplicationFailure;
use super::durable::{Replacement, Stored, completed, running};
use super::image::Runnable;
use crate::DeploymentError;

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
    Durable,
}

pub(super) struct ProcessRun<'configuration> {
    pub reference: ProcessReference,
    replica: Option<NonZero<usize>>,
    durable: bool,
    volumes: Vec<Stored>,
    wanted: Box<Wanted>,
    pub once: bool,
    port: Option<NonZero<u16>>,
    site: Option<&'configuration [u8]>,
}

pub(crate) struct Answer {
    pub(crate) reference: ProcessReference,
    pub(crate) replica: Option<NonZero<usize>>,
    pub(crate) name: String,
    image: String,
    outcome: Outcome,
}

enum Outcome {
    Ready { endpoint: Option<SocketAddr> },
    Completed,
}

impl Answer {
    pub(super) const fn continuous(&self) -> bool { matches!(self.outcome, Outcome::Ready { .. }) }

    pub(crate) const fn endpoint(&self) -> Option<SocketAddr> {
        match self.outcome {
            Outcome::Ready { endpoint } => endpoint,
            Outcome::Completed => None,
        }
    }
}

impl core::fmt::Display for Answer {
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
const SITE_PORT: NonZero<u16> = const { NonZero::new(8787).unwrap() };

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn name(project: &Project, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> String {
    match replica {
        Some(replica) => format!("{OWN}{project}.app.{app}.{process}.{replica}"),
        None => format!("{OWN}{project}.app.{app}.{process}"),
    }
}

pub(crate) fn settings(app: &App, (process, stated): (&Name, &Process)) -> Result<ProcessSettings, DeploymentError> {
    let app_name = app.id.name();
    let reference = ProcessReference { app: app.id.clone(), process: process.clone() };
    let invalid = |reason: &str| DeploymentError::AppOption { app: app_name.clone(), reason: format!("{reference} {reason}") };
    let default_port = matches!(app.source, Source::Files(_)).then_some(SITE_PORT);
    let port = stated.port.or(default_port);
    let entry = match (&app.source, &stated.entry) {
        (Source::Files(_), Some(_)) => Err(invalid("cannot replace the file server's entry")),
        (_, Some(entry)) => Ok(Some(entry.iter().cloned().collect())),
        (Source::Files(_) | Source::Image(_), None) => Ok(None),
        (Source::Base(Base::Node(_)), None) => Ok(Some(vec!["npm".to_owned(), "start".to_owned()])),
        (Source::Base(Base::Rust(source)), None) => source.bin.as_ref().map(|bin| Some(vec![bin.clone()])).ok_or_else(|| invalid("requires an explicit entry or Rust binary")),
        (Source::Base(Base::Python(_) | Base::Dotnet(_)), None) => Err(invalid("requires an explicit entry")),
    }?;
    let ready = match &stated.keep.ready {
        Some(_) if stated.once => Err(invalid("cannot declare readiness for a once process")),
        Some(Ready::Notify) => Err(invalid("cannot use readiness notification with Docker")),
        Some(Ready::Probe { probe, within }) => {
            let probe = match probe {
                Probe::Http(Http { port: explicit, path }) =>
                    explicit.or(port).map(|target| Probe::Http(Http { port: target, path: path.clone() })).ok_or_else(|| invalid("declares an HTTP readiness probe without a port")),
                Probe::Tcp(target) => Ok(Probe::Tcp(*target)),
                Probe::Exec(words) => Ok(Probe::Exec(words.clone())),
            }?;
            Ok(Some(Ready::Probe { probe, within: *within }))
        }
        None => Ok(default_port.and(port).map(|target| Ready::Probe { probe: Probe::Tcp(target), within: Ready::within() })),
    }?;
    (!stated.once || port.is_none()).then_some(()).ok_or_else(|| invalid("cannot publish a port for a once process"))?;
    Ok(ProcessSettings { port, published: stated.port, entry, ready })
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
    let device_requests =
        stated.gpus.map(|devices| vec![DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }]);
    let durable = matches!(mode, Mode::Durable);
    let process_name = format!("{app_name}.{process}");
    let container_name = name(project, app_name, process, replica);
    let (volumes, mounts) = image
        .volumes
        .iter()
        .filter(|_| durable)
        .map(|target| Stored::mounted(project, &process_name, &container_name, target))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .unzip::<_, _, Vec<_>, Vec<_>>();
    let published = published.filter(|_| replica.is_none_or(|replica| replica == NonZero::<usize>::MIN));
    let bridge = network(project).name;
    let exposed = port.map(|port| format!("{port}/tcp"));
    let port_bindings =
        exposed.clone().map(|key| HashMap::from([(key, Some(vec![PortBinding { host_ip: Some(Ipv4Addr::LOCALHOST.to_string()), host_port: published.map(|fixed| fixed.to_string()) }]))]));
    let listening = port.map(|target| format!("PORT={target}"));
    let served = site.map(|_| ["SERVER_ROOT=/public".to_owned(), format!("SERVER_PORT={}", port.unwrap_or(SITE_PORT))]);
    let mut ownership = match mode {
        Mode::Session(session) => session.clone(),
        Mode::Durable => HashMap::new(),
    };
    ownership.insert(Label::Application.to_string(), process_name.clone());
    let base = ContainerCreateBody {
        entrypoint: entry,
        labels: Some(ownership),
        exposed_ports: exposed.map(|key| vec![key]),
        env: Some(variables.iter().cloned().chain(listening).chain(served.into_iter().flatten()).collect()),
        host_config: Some(HostConfig { memory, nano_cpus, device_requests, port_bindings, mounts: (!mounts.is_empty()).then_some(mounts), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    let container = Container {
        id: Id::try_from(process.clone()).map_err(|source| DockerError::Refused(nev![source]))?,
        image: (),
        lifetime: Lifetime::Stable,
        keep: Keep { start: Start::Manual, restart: if stated.once { Restart::Never } else { Restart::Always }, ready, stop: stated.keep.stop, .. },
        port,
        on: (),
        ..
    };
    let mut wanted = created(project, &container, base, daemon.gateway, &image.selector, None, &nev![bridge.clone()])?;
    wanted.name = container_name;
    let endpoint = EndpointSettings { aliases: Some(vec![process_name]), ..EndpointSettings::default() };
    wanted.body.networking_config.iter_mut().for_each(|config| config.endpoints_config = Some(HashMap::from([(bridge.clone(), endpoint.clone())])));
    let mut labels = wanted.body.labels.take().unwrap_or_default();
    let gate = labelled(Some(&labels), Label::Readiness);
    let config = super::fingerprint(&(&wanted.body, gate, site))?;
    labels.insert(Label::ConfigHash.to_string(), config);
    if durable {
        labels.insert(Label::Name.to_string(), wanted.name.clone());
    }
    wanted.body.labels = Some(labels);
    Ok(ProcessRun { reference, replica, durable, volumes, wanted: Box::new(wanted), once: stated.once, port, site })
}

pub(super) async fn run(
    docker: &Docker,
    project: &Project,
    home: &Path,
    prepared: ProcessRun<'_>,
    (probe, starting, desired_names): (&OnceCell<()>, &Semaphore, &BTreeSet<String>),
) -> Result<Answer, DeploymentError> {
    let ProcessRun { reference, replica, durable, volumes, wanted, once, port, site } = prepared;
    let (name, image) = (wanted.name.clone(), wanted.image.digest.to_string());
    let no_answer = || DockerError::Unanswered { subject: name.clone() };
    let seal = labelled(wanted.body.labels.as_ref(), Label::ConfigHash).ok_or_else(no_answer)?;
    let application = labelled(wanted.body.labels.as_ref(), Label::Application).ok_or_else(no_answer)?;
    let release = super::fingerprint(&(&name, seal))?;
    let stored = (once && durable).then(|| Stored::completed(project, application, &name, &release)).transpose()?;
    let file = (once && !durable).then(|| kept(EngineHome::User(home), Own::ApplicationRun { container: &release }));
    let receipt = match (stored.as_ref(), file.as_ref()) {
        (Some(stored), _) => stored.found(docker).await?,
        (_, Some(file)) => match fs_err::tokio::read_to_string(file).await {
            Ok(held) => held == release,
            Err(absent) if absent.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        },
        (None, None) => false,
    };
    let outcome = if receipt {
        Outcome::Completed
    } else {
        let replacement = Replacement::new(&name)?;
        let mut activated = None;
        let attempt = async {
            let preparing = starting.acquire().await.map_err(std::io::Error::other)?;
            if wanted.gate.as_ref().is_some_and(|gate| matches!(gate.probe, Probe::Http(_) | Probe::Tcp(_))) {
                probe.get_or_try_init(async || zirbana_image::acquire(docker, &zirbana_image::Image::from_reference(PIN, DIGEST)).await).await?;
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
                labelled(labels, Label::ConfigHash) == Some(seal) && held.image.as_deref() == Some(image.as_str()) && ((running(held) && (once || connected())) || (once && completed(held)))
            };
            let observed = Box::pin(replacement.current(docker, &wanted, reusable)).await?;
            let (present, fresh) = match observed {
                Some(held) if reusable(&held) => (held.id.ok_or_else(no_answer)?, false),
                prior => {
                    for volume in &volumes {
                        volume.kept(docker).await?;
                    }
                    let prepare = async |created: &str| -> Result<(), DeploymentError> {
                        if let Some(bytes) = site {
                            zirbana_docker::read(docker, created, SITE_FILE).await?.is_none().then_some(()).ok_or_else(|| DeploymentError::AppOption {
                                app: reference.app.name().clone(),
                                reason: format!("already serves its own {SITE_FILE}, which supplies the app's public settings"),
                            })?;
                            let archive = archived([(SITE_FILE.trim_start_matches('/'), 0o644, 0, 0, bytes)])?;
                            let options = UploadToContainerOptions { path: "/".to_owned(), ..UploadToContainerOptions::default() };
                            docker.upload_to_container(created, Some(options), body_full(archive.into())).await.map_err(DockerError::from)?;
                        }
                        Ok(())
                    };
                    let gate = async |candidate: &str| {
                        let failure = ready_at(docker, &wanted, candidate).await.err();
                        available(docker, &reference, &name, candidate, failure).await.map(drop)
                    };
                    let candidate = Box::pin(replacement.replaced(docker, &wanted, (prior, desired_names), once, (prepare, gate))).await?;
                    activated = Some(candidate.clone());
                    (candidate, true)
                }
            };
            drop(preparing);
            if once {
                if fresh {
                    docker.start_container(&present, None).await.map_err(DockerError::from)?;
                }
                let status = pin!(docker.wait_container(&present, None)).try_next().await;
                match status {
                    Ok(Some(answer)) if answer.status_code == 0 => Ok(()),
                    Ok(Some(answer)) => Err(exited(docker, &reference, &name, &present, answer.status_code, answer.error.and_then(|error| error.message).unwrap_or_default()).await),
                    Err(Error::DockerContainerWaitError { error, code }) => Err(exited(docker, &reference, &name, &present, code, error).await),
                    Ok(None) => Err(no_answer()),
                    Err(error) => Err(error.into()),
                }?;
                match (stored, file) {
                    (Some(stored), _) => stored.kept(docker).await?,
                    (_, Some(file)) => tokio::task::spawn_blocking(move || staged(&file, 0o600, release.as_bytes())).await.map_err(std::io::Error::from)??,
                    (None, None) => (),
                }
                Ok(Outcome::Completed)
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
                            .and_then(|bindings| bindings.iter().find_map(|binding| Some(SocketAddr::new(binding.host_ip.as_ref()?.parse().ok()?, binding.host_port.as_ref()?.parse().ok()?))))
                            .ok_or_else(no_answer)
                    })
                    .transpose()?;
                Ok(Outcome::Ready { endpoint: published })
            }
        };
        match Box::pin(attempt).await {
            Ok(outcome) => {
                replacement.committed(docker, &wanted).await?;
                outcome
            }
            Err(failure) => match Box::pin(replacement.reversed(docker, &wanted, activated.as_deref(), once)).await {
                Ok(()) => return Err(failure),
                Err(rollback) => {
                    let app = reference.app.name();
                    let failed = |source| ApplicationFailure { app: app.clone(), source: Box::new(source) };
                    return Err(DeploymentError::Applications(nev![failed(failure), failed(rollback.into())]));
                }
            },
        }
    };
    Ok(Answer { reference, replica, name, image, outcome })
}

async fn available(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, failure: Option<NEVec<DockerError>>) -> Result<ContainerInspectResponse, DeploymentError> {
    let observed = inspect_container(docker, id).await?;
    match observed {
        Some(actual) if running(&actual) => failure.map_or(Ok(actual), |failure| Err(failure.into())),
        Some(actual) => {
            let state = actual.state.unwrap_or_default();
            let reason = if state.oom_killed == Some(true) { "Docker killed the process after it ran out of memory".to_owned() } else { state.error.unwrap_or_default() };
            match state.exit_code {
                Some(status) => Err(exited(docker, reference, name, id, status, reason).await.into()),
                None => Err(DockerError::Unanswered { subject: name.to_owned() }.into()),
            }
        }
        None => Err(failure.map_or_else(|| DockerError::Unanswered { subject: name.to_owned() }.into(), DeploymentError::from)),
    }
}

async fn exited(docker: &Docker, reference: &ProcessReference, name: &str, id: &str, status: i64, reason: String) -> DockerError {
    let options = LogsOptions { stdout: true, stderr: true, tail: "10".to_owned(), ..LogsOptions::default() };
    let mut output = Vec::new();
    let _logs = tokio::time::timeout(Duration::from(Ready::within()) / 16, async {
        let mut logs = pin!(docker.logs(id, Some(options)));
        while let Some(chunk) = logs.try_next().await? {
            let chunk = chunk.into_bytes();
            let tail = chunk.get(chunk.len().saturating_sub(4096)..).unwrap_or_default();
            drop(output.drain(..(output.len() + tail.len()).saturating_sub(4096)));
            output.extend_from_slice(tail);
        }
        Ok::<_, Error>(())
    })
    .await;
    let logs = String::from_utf8_lossy(&output);
    let said = [&reason, logs.trim()].into_iter().filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n");
    DockerError::Exited { at: At::Container(name.to_owned()), command: reference.to_string(), status, said }
}
