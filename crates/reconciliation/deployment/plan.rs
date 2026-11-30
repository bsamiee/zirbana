use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::os::unix::process::CommandExt as _;
use std::path::PathBuf;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use itertools::Itertools as _;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use oci_spec::distribution::Reference;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_docker::{
    Docker, DockerError, Gateway, Guest, Project, ProjectObservation, Steps, Wanted, accessed, endpoint, observe_daemon, observe_guest, observe_project, planned, project, running, wanted,
};
use zirbana_document::{Container, Daemon, DockerStart, Document, Environment, Form, LOCAL, Name, Os, Refusal, SYSTEM, Scope, Served, Slot, Source, Subject, literal};
use zirbana_image::{AuthConfig, AuthConfigError, Image, read_manifests, resolve_images, select_acquisitions};
use zirbana_plan::{EngineHome, Keep, OWN, Own, Resources, kept, resolved, unheld};
use zirbana_supervisor::{Change, Endpoint, Install, Status, contents, digested, filed, housekeeping, installed, located, own, prefixed, timed, timer};
use zirbana_vendors::doppler::{Secrets, download_secrets};

use crate::apply::carried_guest;
use crate::host::{Host, Run, locked, printed, processors};
use crate::housekeeping::tended;
use crate::report::{Local, Plan};
use crate::{DeploymentError, Operation, Printed, Unbucketed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub(crate) enum Mode {
    Plan,
    Apply,
}

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum Target {
    Local,
    Named(Name),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn local(document: &Document, host: &Host, bound: NonZero<usize>, mode: Mode) -> Result<(Local, Option<Docker>), DeploymentError> {
    let (home, environment, refused) = (&host.home, literal!(Name, LOCAL), |refusals| DeploymentError::Refused { refusals, environment: None });
    let Resources { containers, daemons: stated, instances: _ } = resolved(document, SYSTEM).map_err(refused)?;
    let found = zirbana_supervisor::found(Endpoint::Here(SYSTEM), SYSTEM.default_path(), &stated, bound).await?;
    let supervised = located(stated, &found, &Subject::Local).map_err(refused)?;
    let install = install(host, &supervised).await?;
    let applying = matches!(mode, Mode::Apply);
    if applying {
        tended(home, bound).await;
    }
    let guarding = applying && matches!(SYSTEM, Os::Macos);
    let lock = if guarding { Some(locked(kept(EngineHome::User(home), Own::GuestLock), fs_err::File::lock).await?) } else { None };
    let guest = needed(document, host, !containers.is_empty()).await?;
    let restarting = matches!(guest, Some(Guest::Made { running: true, edits: Some(_) }));
    let held = if restarting { docker(host).await? } else { None };
    let restarted = match &held {
        Some((docker, _)) => running(docker).await?,
        None => Vec::new(),
    };
    let opening = Local { guest, restarted, install, acquisitions: Vec::new(), containers: None, daemons: Vec::new() };
    if applying {
        printed(Printed::Plan, opening.to_string().as_bytes())?;
        carried_guest(document, host, opening.guest.as_ref()).await?;
    }
    drop(lock);
    let reach = match (SYSTEM, mode, &opening.guest) {
        (Os::Linux, Mode::Plan | Mode::Apply, _) | (Os::Macos, Mode::Plan, Some(Guest::Made { running: true, edits: _ })) | (Os::Macos, Mode::Apply, Some(_)) => true,
        (Os::Macos, Mode::Plan, Some(Guest::Make | Guest::Made { running: false, edits: _ }) | None) | (Os::Macos, Mode::Apply, None) => false,
    };
    let reached = match (mode, held) {
        (Mode::Plan, Some(answered)) => Some(answered),
        (Mode::Plan, None) | (Mode::Apply, _) if reach => docker(host).await?,
        (Mode::Plan | Mode::Apply, _) => None,
    };
    let (acquisitions, containers) = match (&reached, containers.is_empty()) {
        (Some((docker, daemon)), _) => {
            let named = project(&document.backend, &environment);
            let seen = observe_project(docker, &named, bound).await?;
            let (pulled, stepped) = steps(host, &named, &containers, &[], &seen, daemon.gateway, bound).await?;
            (select_acquisitions(&stepped, &pulled), Some(stepped))
        }
        (None, true) => (Vec::new(), Some(Steps::default())),
        (None, false) => (Vec::new(), None),
    };
    let daemons = iter::chain(changes(refused, host, document, &environment, &supervised, bound).await?, agent(host, document.local.docker.start).await?).collect();
    Ok((Local { acquisitions, containers, daemons, ..opening }, reached.map(|(docker, _)| docker)))
}

pub async fn plan(run: &mut Run, document: &Document, environment: &Target, json: bool, host: &Host) -> Result<(), DeploymentError> {
    async fn placed(document: &Document, named: &Environment, host: &Host, bound: NonZero<usize>) -> Result<Plan, DeploymentError> {
        let refused = |refusals| DeploymentError::Refused { refusals, environment: Some(named.id.name().clone()) };
        let placement = zirbana_plan::placed(document, named).map_err(refused)?;
        let cloudflare = match (document.bucketed(), &host.cloudflare_token) {
            (true, Some(token)) => Some(token),
            (true, None) => return Err(DeploymentError::Bucket { backend: document.backend.clone(), fault: Unbucketed::Tokenless }),
            (false, _) => None,
        };
        let wanted = zirbana_plan::secrets(document, named, &placement);
        let doppler = matches!(zirbana_plan::form(document, named, Served::Slot(Slot::SecretStore)), Some(Form::DopplerProject));
        let (held, within) = if doppler && !wanted.is_empty() {
            let (project, config) = (&document.backend, named.id.name());
            let token = host.doppler_token.as_ref().ok_or_else(|| DeploymentError::Secretless { project: project.clone(), config: config.clone() })?;
            (download_secrets(project, config, token).await?, Subject::Config { project: project.clone(), config: config.clone() })
        } else {
            (Secrets { docker_auth_config: None, names: BTreeMap::new() }, Subject::Backend)
        };
        unheld(wanted, &held.names.keys().cloned().collect(), &within).map_err(refused)?;
        if let Some(token) = cloudflare {
            crate::bootstrap::r2(document.backend.clone(), token).await?.check().await?;
        }
        let running = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let apps = document.apps.iter().filter(|app| running.contains(&app.id)).filter_map(|app| match &app.source {
            Source::Image(zirbana_document::Image { reference }) => Some(reference),
            Source::Base(_) | Source::Files(_) => None,
        });
        let references = iter::chain(placement.resources.containers.iter().map(|container| &container.image), apps);
        let images = pulls(references, held.docker_auth_config.as_ref(), bound).await?.into_values().collect();
        Ok(Plan::Placed { placement, images })
    }
    let bound = processors()?;
    let plan = match environment {
        Target::Local => Plan::Local(run.bounded(async || local(document, host, bound, Mode::Plan).await).await?.0),
        Target::Named(name) => match document.environment(name) {
            Some(named) => run.bounded(async || placed(document, named, host, bound).await).await?,
            None => return Err(DeploymentError::Absent { environment: name.clone(), held: document.environments.iter().map(|held| held.id.name().clone()).collect() }),
        },
    };
    let text = if json { format!("{}\n", serde_json::to_string(&plan)?) } else { plan.to_string() };
    printed(Printed::Plan, text.as_bytes())
}

pub(crate) async fn needed(document: &Document, host: &Host, needs: bool) -> Result<Option<Guest>, DeploymentError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(None);
    }
    let home = fs_err::tokio::canonicalize(&host.home).await?;
    let listed = observe_guest(&host.home, &host.path).await?;
    Ok(zirbana_docker::guest(&document.local.docker, &home, listed.as_deref(), needs)?)
}

pub(crate) async fn docker(host: &Host) -> Result<Option<(Docker, zirbana_docker::Daemon)>, DeploymentError> {
    let accessing = match SYSTEM {
        Os::Linux => Some(accessed(&host.home, &endpoint(SYSTEM, EngineHome::User(&host.home))).await),
        Os::Macos => None,
    };
    if let Some(Err(DockerError::Stopped { socket: _ })) = accessing {
        return Ok(None);
    }
    if let Some(mut again) = accessing.transpose()?.flatten() {
        return Err(DeploymentError::Io { operation: Operation::Regroup, source: again.env(crate::host::STARTED, host.started.to_string()).exec() });
    }
    let Some(docker) = zirbana_docker::local(SYSTEM, EngineHome::User(&host.home)).await? else { return Ok(None) };
    let daemon = observe_daemon(&docker).await?;
    Ok(Some((docker, daemon)))
}

pub(crate) async fn steps(
    host: &Host,
    project: &Project,
    containers: &[Container<Keep>],
    parts: &[NEVec<Wanted>],
    observed: &ProjectObservation,
    gateway: Gateway,
    bound: NonZero<usize>,
) -> Result<(Vec<Image>, Steps), DeploymentError> {
    let ProjectObservation { containers: held, networks: _, listed: _, volumes: _ } = observed;
    let ids = held.iter().filter_map(|container| container.id.as_deref());
    let (records, unread): (Vec<_>, Vec<_>) = stream::iter(ids)
        .map(async |id| zirbana_docker::held(&kept(EngineHome::User(&host.home), Own::Deadline { id })).await.map(|stored| stored.map(|record| (id.to_owned(), record))))
        .buffer_unordered(bound.get())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .partition_result();
    let records = NEVec::try_from_vec(unread).map_or(Ok(records), Err)?.into_iter().flatten().collect::<BTreeMap<_, _>>();
    let answered = pulls(containers.iter().map(|container| &container.image), host.auth_config.as_ref(), bound).await?;
    let now = Timestamp::now();
    #[expect(clippy::indexing_slicing, reason = "`pulls` answers an image of every reference it reads, and it read each container's")]
    let wanted = containers.iter().map(|container| wanted(project, container, gateway, &answered[&container.image].selector(), now, held, &records)).collect::<Result<Vec<_>, _>>()?;
    let steps = planned(project, &wanted, parts, observed)?;
    Ok((answered.into_values().collect(), steps))
}

pub(crate) async fn pulls<'read, I>(references: I, held: Option<&SecretString>, bound: NonZero<usize>) -> Result<HashMap<&'read Reference, Image>, DeploymentError>
where I: IntoIterator<Item = &'read Reference> {
    let decoded = held.map_or_else(|| Ok(AuthConfig::default()), |text| text.expose_secret().parse::<AuthConfig>());
    let anonymous = AuthConfig::default();
    let config = match &decoded {
        Ok(config) => config,
        Err(AuthConfigError::Unread { path: _, category: _ } | AuthConfigError::Refused(_)) => &anonymous,
    };
    let answers = read_manifests(references, config, bound).await?;
    Ok(resolve_images(answers.iter().map(|(reference, pull)| (*reference, pull)), decoded)?)
}

pub(crate) async fn install(host: &Host, daemons: &[Daemon<Keep, Scope>]) -> Result<Vec<Install>, DeploymentError> {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    let (home, running) = (&host.home, env::current_exe()?);
    let system = daemons.iter().any(|daemon| matches!(daemon.scope, Scope::System)).then_some(Scope::System);
    stream::iter(iter::chain([Scope::User], system))
        .then(async |scope| {
            let home = EngineHome::new(scope, home);
            let copy = kept(home, Own::Engine { version: VERSION });
            let differs = digested(Endpoint::Here(SYSTEM), &running).await? != digested(Endpoint::Here(SYSTEM), &copy).await?;
            let files = timer(SYSTEM, home)?;
            let held = contents(Endpoint::Here(SYSTEM), files.keys().map(PathBuf::as_path)).await?;
            let state = timed(Endpoint::Here(SYSTEM), scope, &housekeeping(home)).await?;
            Ok::<_, DeploymentError>(installed(home, differs, files, &held, state))
        })
        .try_collect()
        .await
}

pub(crate) async fn changes(
    refused: impl FnOnce(NEVec<Refusal>) -> DeploymentError,
    host: &Host,
    document: &Document,
    local: &Name,
    daemons: &[Daemon<Keep, Scope>],
    bound: NonZero<usize>,
) -> Result<Vec<Vec<Change>>, DeploymentError> {
    let observed = zirbana_supervisor::observed(Endpoint::Here(SYSTEM), &host.home, &document.backend, local, daemons, bound).await?;
    zirbana_supervisor::planned(SYSTEM, &prefixed(&document.backend, local), &host.home, daemons, &observed, &Subject::Local).map_err(|errors| {
        if let zirbana_supervisor::SupervisorError::Refused(refusals) = errors.first() {
            return refused(refusals.clone());
        }
        DeploymentError::from(errors)
    })
}

pub(crate) async fn agent(host: &Host, start: Option<DockerStart>) -> Result<Vec<Vec<Change>>, DeploymentError> {
    if matches!(SYSTEM, Os::Linux) {
        return Ok(Vec::new());
    }
    let home = &host.home;
    let daemon = zirbana_docker::agent(home)?;
    let name = own(daemon.id.name().as_ref());
    let held = contents(Endpoint::Here(SYSTEM), [filed(SYSTEM, EngineHome::User(home), &name, daemon.keep.start).as_path()]).await?;
    let shown = zirbana_supervisor::read_status(Endpoint::Here(SYSTEM), Scope::User, &name).await?;
    let loaded = match shown.status {
        Status::Unloaded => BTreeMap::new(),
        Status::Running { pid: _ } | Status::Exited { code: _ } | Status::Signalled { signal: _ } => BTreeMap::from([((name, Scope::User), shown)]),
    };
    let wanted = matches!(start, Some(DockerStart::Login)).then_some(daemon);
    let observed = zirbana_supervisor::Observed { held, loaded, ..Default::default() };
    Ok(zirbana_supervisor::planned(SYSTEM, OWN, home, wanted.as_slice(), &observed, &Subject::Local)?)
}
