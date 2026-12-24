use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ContainerSummary, RestartPolicyNameEnum};
use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use nonempty_collections::NEVec;
use secrecy::SecretString;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::process::{Once, Process};
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Name, VariableName};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana_docker::containers::{is_completed, is_running};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_state::journal::Revision;

use self::configuration::{Configuration, plain};
use self::container::{Mode, ProcessContainer, ProcessSettings, process_name};
use self::process::{Launch, Launcher};
use crate::DeploymentError;
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled, session};
use crate::record::Record;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod image;
pub(crate) mod process;
pub(crate) mod seeds;
pub(crate) mod task;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[error("app `{app}` could not start: {source}")]
pub struct LaunchFailure {
    pub app: Name,
    pub source: Box<DeploymentError>,
}

struct AppRequest<'document> {
    app: &'document App,
    rows: Vec<(&'document Name, &'document Process, Option<NonZero<usize>>)>,
    configuration: Result<Configuration, DeploymentError>,
}

pub(crate) struct Runtime<'deployment> {
    pub values: &'deployment BTreeMap<Id<{ Kind::App }>, Vec<(VariableName, SecretString)>>,
    pub images: &'deployment BTreeMap<Id<{ Kind::App }>, image::Runnable>,
    pub blocked: &'deployment BTreeSet<Id<{ Kind::App }>>,
    pub selected: &'deployment [Id<{ Kind::App }>],
    pub routed: &'deployment BTreeSet<ProcessReference>,
    pub protected: Option<&'deployment BTreeSet<String>>,
    pub origin: Option<IpAddr>,
    pub devices: &'deployment BTreeMap<(ProcessReference, NonZero<usize>), bollard::models::DeviceRequest>,
    pub release: Revision,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn launched(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    (document, input): (&Document, Option<&image::BuildInput>),
    host: &Host,
    resources: &Resources,
    record: &Record,
    bound: NonZero<usize>,
) -> Result<Vec<Launch>, DeploymentError> {
    let (instances, dependencies) = (resources.instances.as_slice(), resources.dependencies(document));
    let proxy = instances.iter().find(|instance| instance.category == ServiceKind::ReverseProxy).map(Instance::name);
    let serving = crate::services::serving(record);
    let project = &project.clone().owned_by(session(EngineHome::User(&host.home), &host.engine.version, &project.name)?);
    docker.recover_replacements(project).await?;
    let mut requested = document
        .apps
        .iter()
        .filter_map(|app| {
            let rows = app.processes().filter(|(_, row)| !matches!(row.once, Once::Seed { .. })).map(|(name, row)| (name, row, None)).collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                let configuration = configuration::local((document, project), app, instances, &serving, proxy);
                (&app.id, AppRequest { app, rows, configuration })
            })
        })
        .collect::<BTreeMap<_, _>>();
    if !document.apps.is_empty() {
        docker.ensure_network(&project.namespace, project.network()).await?;
    }
    let image = async |app: &App| {
        let source = match app.source {
            Source::Image(_) => None,
            Source::Base(_) | Source::Files(_) => input,
        };
        Box::pin(image::image((docker, daemon), host, (&document.backend, project), app, source, &plain(app, None), (None, bound))).await
    };
    let (mut started, mut rejected) = (Vec::new(), Vec::new());
    for mut wave in dependencies.waves() {
        wave.retain(|app| match missing_producer(app, dependencies.producers(app), &started) {
            Some(failure) => {
                rejected.push(failure);
                false
            }
            None => true,
        });
        let seed_failures = seeds::run((docker, daemon, project), (document, host), instances, record, &image, &wave).await?;
        wave.retain(|app| !seed_failures.iter().any(|failed| failed.app == *app.name()));
        rejected.extend(seed_failures);
        let current = wave.iter().filter_map(|app| requested.remove(app)).collect();
        let (running, failures) = reconciled((docker, daemon, project), host, current, Mode::Session, &image, bound).await?;
        rejected.extend(failures);
        started.extend(running);
    }
    if let Some(rejected) = NEVec::try_from_vec(rejected) {
        return Err(DeploymentError::Applications(rejected));
    }
    retire(docker, project, &started, false, bound).await?;
    Ok(started)
}

pub(crate) async fn deployed(
    target: (&Docker, &Daemon, &Project),
    host: &Host,
    document: &Document,
    environment: &Environment,
    (machine, placement): (&Id<{ Kind::Machine }>, &Placement),
    runtime: &Runtime<'_>,
    bound: NonZero<usize>,
) -> Result<(Vec<Launch>, Vec<LaunchFailure>), DeploymentError> {
    let placement = placement.runs_on(machine).map(|(run, count)| (&run.process, count)).collect::<BTreeMap<_, _>>();
    let requests = document
        .apps
        .iter()
        .filter(|app| runtime.selected.contains(&app.id) && runtime.images.contains_key(&app.id) && !runtime.blocked.contains(&app.id))
        .filter_map(|app| {
            let rows = app
                .processes()
                .filter(|(_, row)| !row.once.is_task())
                .flat_map(|(name, row)| {
                    let reference = ProcessReference { app: app.id.clone(), process: name.clone() };
                    let copies = placement.get(&reference).map_or(0, |copies| copies.get());
                    (1..=copies).map(move |replica| (name, row, NonZero::new(replica)))
                })
                .collect::<Vec<_>>();
            (!rows.is_empty()).then(|| {
                let configuration = configuration::deployed(app, environment, runtime.values.get(&app.id).cloned().unwrap_or_default());
                AppRequest { app, rows, configuration }
            })
        })
        .collect();
    let mode = Mode::Release { runtime, document, environment };
    let image = async |app: &App| Ok(runtime.images.get(&app.id).cloned().ok_or_else(|| DockerError::Missing { subject: app.id.to_string() })?);
    reconciled(target, host, requests, mode, image, bound).await
}

pub(crate) fn missing_producer<'called>(app: &Id<{ Kind::App }>, needed: impl Iterator<Item = &'called ProcessReference>, started: &[Launch]) -> Option<LaunchFailure> {
    let missing = needed.filter(|need| !started.iter().any(|process| process.continuous() && process.reference == **need)).collect::<Vec<_>>();
    (!missing.is_empty()).then(|| {
        let app = app.name();
        let reason = format!("has no ready producer for {}", missing.iter().format(", "));
        LaunchFailure { app: app.clone(), source: Box::new(DeploymentError::AppOption { app: app.clone(), reason }) }
    })
}

pub(crate) async fn ready_bridge(docker: &Docker, project: &Project) -> Result<(), DeploymentError> { Ok(docker.ensure_network(&project.namespace, project.network()).await.map(drop)?) }

async fn reconciled(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    host: &Host,
    requested: Vec<AppRequest<'_>>,
    mode: Mode<'_>,
    image: impl AsyncFn(&App) -> Result<image::Runnable, DeploymentError>,
    bound: NonZero<usize>,
) -> Result<(Vec<Launch>, Vec<LaunchFailure>), DeploymentError> {
    let desired = requested.iter().flat_map(|AppRequest { app, rows, .. }| rows.iter().map(move |(name, _, replica)| process_name(project, app.id.name(), name, *replica))).collect();
    if requested.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let serving = match mode {
        Mode::Release { runtime, .. } => runtime.protected.cloned().unwrap_or_default(),
        _ => BTreeSet::new(),
    };
    let seen = docker.observe_project(project, bound).await?;
    let ended = seen.containers.iter().filter(|held| has_ended(held)).filter_map(|held| held.id.clone()).collect();
    let observed = Observation { retain_others: true, network_members: BTreeMap::new(), serving, pending_restart: ended, ..seen };
    let (launcher, loading) = (Launcher { docker, home: &host.home, observed, desired }, Semaphore::new(bound.get()));
    let launching = requested.into_iter().map(async |AppRequest { app, rows, configuration }| {
        let attempt = async {
            let rows = rows.into_iter().map(|(name, row, replica)| ProcessSettings::new(app, (name, row)).map(|settings| ((name, row, settings), replica))).collect::<Result<Vec<_>, _>>()?;
            let configuration = configuration?;
            let slot = loading.acquire().await.map_err(std::io::Error::other)?;
            let image = image(app).await?;
            drop(slot);
            let copies = rows.iter().map(|((name, ..), _)| *name).counts();
            let containers = rows.into_iter().map(|(row, replica)| {
                let copies = copies.get(row.0).copied().unwrap_or(1);
                ProcessContainer::new((project, daemon), app, row, (mode, replica, copies), &image, &configuration)
            });
            let (once, continuous): (Vec<_>, Vec<_>) = containers.collect::<Result<Vec<_>, _>>()?.into_iter().partition(|process| process.once);
            let mut answers = Vec::new();
            for process in once {
                answers.push(Ok(Box::pin(launcher.launch(process)).await?));
            }
            answers.extend(join_all(continuous.into_iter().map(|process| Box::pin(launcher.launch(process)))).await);
            Ok::<_, DeploymentError>(answers)
        };
        let failed = |source| LaunchFailure { app: app.id.name().clone(), source: Box::new(source) };
        match Box::pin(attempt).await {
            Ok(outcomes) => outcomes.into_iter().map(|outcome| outcome.map_err(failed)).collect(),
            Err(source) => vec![Err(failed(source))],
        }
    });
    Ok(join_all(launching).await.into_iter().flatten().partition_result())
}

fn has_ended(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    let started = held.state.as_ref().and_then(|state| state.started_at.as_deref()).is_some_and(|at| !at.starts_with("0001"));
    matches!(policy, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY)) && started && !is_running(held) && !is_completed(held)
}

pub(crate) async fn promote(docker: &Docker, project: &Project, launched: &[Launch], bound: NonZero<usize>) -> Result<Vec<ContainerSummary>, DeploymentError> {
    let handovers = stream::iter(launched.iter().filter(|launch| launch.continuous())).map(async |launch| docker.settle(project, &launch.name, Handover::Archive).await);
    let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
    NEVec::try_from_vec(failures.into_iter().flatten().collect()).map_or(Ok(()), |failures: NEVec<DockerError>| Err(DeploymentError::from(failures)))?;
    retire(docker, project, launched, true, bound).await
}

async fn retire(docker: &Docker, project: &Project, launched: &[Launch], retain: bool, bound: NonZero<usize>) -> Result<Vec<ContainerSummary>, DeploymentError> {
    let wanted = launched.iter().filter(|launch| launch.continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
    let owner = project.labels();
    let containers = docker.project_containers(project).await?;
    let obsolete = containers.iter().filter(|held| {
        let labels = held.labels.as_ref();
        labelled(labels, WorkloadLabel::Application).is_some()
            && has_same_owner(labels, Some(&owner))
            && project.runs_currently(held)
            && !held.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/')))
    });
    let removed = stream::iter(obsolete)
        .map(async |held| {
            let id = held.id.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            if retain {
                let name = labelled(held.labels.as_ref(), zirbana_docker::Label::Name).ok_or_else(|| DockerError::Missing { subject: id.clone() })?;
                docker.settle(project, name, Handover::Archive).await?;
                Ok::<_, NEVec<DockerError>>(docker.retain(project, id).await?)
            } else {
                Ok(docker.stop_and_remove(id).await?)
            }
        })
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(removed.into_iter().flatten().collect()).map_or(Ok(containers), |failures: NEVec<DockerError>| Err(failures.into()))
}

pub(crate) fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }
