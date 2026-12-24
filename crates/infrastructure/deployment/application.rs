use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerInspectResponse, ContainerSummary, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use tokio::sync::Semaphore;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::Source;
use zirbana::environment::Environment;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference, Segment};
use zirbana_docker::containers::{is_completed, is_running};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Project};
use zirbana_placement::resources::Resources;
use zirbana_state::records::Revision;

use self::configuration::Configuration;
use self::container::{Mode, ProcessContainer, ProcessSettings, process_name};
use self::process::{Launch, Launcher};
use crate::DeploymentError;
use crate::host::Host;
use crate::host::paths::EngineHome;
use crate::ownership::{WorkloadLabel, has_same_owner, labelled, session};
use crate::record::Record;
use crate::state::Claim;

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod configuration;
pub(crate) mod container;
pub(crate) mod image;
pub(crate) mod process;
pub(crate) mod seeds;
pub(crate) mod task;

// --- [TYPES] ---------------------------------------------------------------------------

struct AppRequest<'document> {
    app: &'document App,
    rows: Vec<(&'document Name, &'document Process, Option<NonZero<usize>>)>,
    configuration: Result<Configuration, DeploymentError>,
}

pub(crate) struct Runtime<'deployment> {
    pub is_routed: bool,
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
    (claim, record): (&Claim, &Record),
    bound: NonZero<usize>,
) -> Result<Vec<Launch>, DeploymentError> {
    let (instances, dependencies) = (resources.instances.as_slice(), resources.dependencies(document));
    let project = &project.clone().owned_by(session(EngineHome::User(&host.home), &host.engine.version, &project.name)?);
    docker.recover_replacements(project, |_| true).await?;
    let mut requested = document
        .apps
        .iter()
        .filter_map(|app| {
            let rows = app.processes().filter(|(_, row)| !matches!(row.run, Trigger::Seed(_))).map(|(name, row)| (name, row, None)).collect::<Vec<_>>();
            (!rows.is_empty()).then(|| (&app.id, AppRequest { app, rows, configuration: configuration::local((document, project), app, instances, record) }))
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
        Box::pin(image::image((docker, daemon), host, (&document.backend, project), app, source, bound)).await
    };
    let (mut started, mut rejected) = (Vec::new(), Vec::new());
    for mut wave in dependencies.waves() {
        wave.retain(|app| match missing_producer(app, &dependencies.producers(app), &started) {
            Some(failure) => {
                rejected.push(failure);
                false
            }
            None => true,
        });
        let seed_failures = seeds::run((docker, daemon, project), (document, instances), (claim, record), &image, &wave).await?;
        wave.retain(|app| !seed_failures.iter().any(|(failed, _)| failed == app.name()));
        rejected.extend(seed_failures);
        let current = wave.iter().filter_map(|app| requested.remove(app)).collect();
        let (running, failures) = reconciled((docker, daemon, project), host, current, Mode::Session, &image, bound).await?;
        rejected.extend(failures);
        started.extend(running);
    }
    DeploymentError::each(Segment::App, rejected)?;
    retire(docker, project, &started.iter().collect::<Vec<_>>(), &docker.project_containers(project).await?, false, bound).await?;
    Ok(started)
}

pub(crate) async fn deployed(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    (document, environment, host): (&Document, &Environment, &Host),
    (app, name, copies): (&App, &Name, NonZero<usize>),
    (image, configuration): (&image::Runnable, &Configuration),
    (observed, desired): (&Observation, &BTreeSet<String>),
    runtime: &Runtime<'_>,
) -> Result<(Vec<Launch>, Vec<DeploymentError>), DeploymentError> {
    let (name, row) = app.processes().find(|(held, _)| *held == name).ok_or_else(|| DockerError::Missing { subject: name.to_string() })?;
    let launcher = Launcher { docker, home: &host.home, observed, desired };
    let mode = Mode::Release { runtime, document, environment };
    let containers = (1..=copies.get()).filter_map(NonZero::new).map(|replica| {
        let settings = ProcessSettings::new(app, (name, row))?;
        ProcessContainer::new((project, daemon), app, (name, row, settings), (mode, Some(replica), copies.get()), image, configuration)
    });
    let containers = containers.collect::<Result<Vec<_>, _>>()?;
    Ok(join_all(containers.into_iter().map(|process| Box::pin(launcher.launch(process)))).await.into_iter().partition_result())
}

pub(crate) fn launching(seen: Observation, serving: BTreeSet<String>) -> Observation {
    let ended = seen.containers.iter().filter(|held| has_ended(held)).filter_map(|held| held.id.clone()).collect();
    Observation { retain_others: true, network_members: BTreeMap::new(), serving, pending_restart: ended, ..seen }
}

pub(crate) fn missing_producer(app: &Id<{ Kind::App }>, needed: &[ProcessReference], started: &[Launch]) -> Option<(Name, DeploymentError)> {
    let missing = needed.iter().filter(|need| !started.iter().any(|process| process.continuous() && process.reference == **need)).collect::<Vec<_>>();
    (!missing.is_empty()).then(|| {
        let app = app.name();
        let reason = format!("has no ready producer for {}", missing.iter().format(", "));
        (app.clone(), DeploymentError::Unsupported { target: app.clone(), reason })
    })
}

async fn reconciled(
    (docker, daemon, project): (&Docker, &Daemon, &Project),
    host: &Host,
    requested: Vec<AppRequest<'_>>,
    mode: Mode<'_>,
    image: impl AsyncFn(&App) -> Result<image::Runnable, DeploymentError>,
    bound: NonZero<usize>,
) -> Result<(Vec<Launch>, Vec<(Name, DeploymentError)>), DeploymentError> {
    let desired = requested.iter().flat_map(|AppRequest { app, rows, .. }| rows.iter().map(move |(name, _, replica)| process_name(project, app.id.name(), name, *replica))).collect();
    if requested.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let observed = launching(docker.observe_project(project, bound).await?, BTreeSet::new());
    let (launcher, loading) = (Launcher { docker, home: &host.home, observed: &observed, desired: &desired }, Semaphore::new(bound.get()));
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
        let outcomes = Box::pin(attempt).await.unwrap_or_else(|failure| vec![Err(failure)]);
        outcomes.into_iter().map(|outcome| (app.id.name().clone(), outcome))
    });
    Ok(join_all(launching).await.into_iter().flatten().partition_map(|(app, outcome)| match outcome {
        Ok(launch) => Either::Left(launch),
        Err(failure) => Either::Right((app, failure)),
    }))
}

fn has_ended(held: &ContainerInspectResponse) -> bool {
    let policy = held.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()?.name);
    let started = held.state.as_ref().and_then(|state| state.started_at.as_deref()).is_some_and(|at| !at.starts_with("0001"));
    matches!(policy, None | Some(RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY)) && started && !is_running(held) && !is_completed(held)
}

pub(crate) async fn finish((docker, project): (&Docker, &Project), names: &BTreeSet<Name>, launched: &[&Launch], observed: &Observation, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let handovers = stream::iter(launched.iter().filter(|launch| launch.predecessor.is_some())).map(async |launch| docker.settle(project, &launch.name, Handover::Archive).await);
    let failures = handovers.buffer_unordered(bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await;
    DeploymentError::all(failures.into_iter().map(DeploymentError::from))?;
    let running = observed.listed.iter().filter(|held| application(held).is_some_and(|app| names.contains(&app)));
    retire(docker, project, launched, running, true, bound).await
}

pub(crate) async fn withdraw((docker, project): (&Docker, &Project), names: &[String], (observed, is_serving): (&Observation, bool)) -> Result<(), DeploymentError> {
    let withdrawn = join_all(names.iter().map(async |name| {
        if !docker.predecessors(project, name).await?.is_empty() {
            return docker.settle(project, name, Handover::RollBack).await.map_err(DeploymentError::from);
        }
        let started = docker.container(name).await?.and_then(|held| held.id).filter(|id| is_serving && !observed.listed.iter().any(|held| held.id.as_ref() == Some(id)));
        Ok(OptionFuture::from(started.map(async |id| docker.stop_and_remove(&id).await)).await.transpose().map(drop)?)
    }));
    DeploymentError::all(withdrawn.await.into_iter().filter_map(Result::err))
}

pub(crate) fn application(held: &ContainerSummary) -> Option<Name> { ProcessReference::from_hostname(labelled(held.labels.as_ref(), WorkloadLabel::Application)?).ok().map(|process| process.app.name().clone()) }

async fn retire<'held>(
    docker: &Docker,
    project: &Project,
    launched: &[&Launch],
    containers: impl IntoIterator<Item = &'held ContainerSummary>,
    retain: bool,
    bound: NonZero<usize>,
) -> Result<(), DeploymentError> {
    let wanted = launched.iter().filter(|launch| launch.continuous()).map(|launch| launch.name.as_str()).collect::<BTreeSet<_>>();
    let owner = project.labels();
    let obsolete = containers.into_iter().filter(|held| {
        let labels = held.labels.as_ref();
        labelled(labels, WorkloadLabel::Application).is_some()
            && has_same_owner(labels, Some(&owner))
            && project.runs_currently(held)
            && !held.names.iter().flatten().any(|name| wanted.contains(name.trim_start_matches('/')))
            && !launched.iter().any(|launch| launch.predecessor == held.id)
    });
    let removed = stream::iter(obsolete)
        .map(async |held| {
            let id = held.id.as_ref().ok_or_else(|| DockerError::Missing { subject: project.to_string() })?;
            if retain {
                let name = labelled(held.labels.as_ref(), zirbana_docker::Label::Name).ok_or_else(|| DockerError::Missing { subject: id.clone() })?;
                docker.settle(project, name, Handover::Archive).await?;
                match docker.retain(project, id).await {
                    Ok(()) | Err(DockerError::Missing { .. }) => Ok::<_, NEVec<DockerError>>(()),
                    Err(error) => Err(error.into()),
                }
            } else {
                Ok(docker.stop_and_remove(id).await?)
            }
        })
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(removed.into_iter().flatten().collect()).map_or(Ok(()), |failures: NEVec<DockerError>| Err(failures.into()))
}

pub(crate) fn fingerprint(value: &impl serde::Serialize) -> Result<String, DeploymentError> { Ok(hex::encode(hmac_sha256::Hash::hash(&serde_jcs::to_vec(value)?))) }
