use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{
    ContainerInspectResponse, ContainerStateStatusEnum, ContainerSummary, ContainerUpdateBody, Mount, MountType, NetworkConnectRequest, NetworkDisconnectRequest, RestartPolicy, RestartPolicyNameEnum,
    Volume, VolumeCreateRequest,
};
use bollard::query_parameters::ListContainersOptions;
use futures::{StreamExt, stream};
use nonempty_collections::{NEVec, nev};
use zirbana_docker::container::Wanted;
use zirbana_docker::endpoint::Docker;
use zirbana_docker::error::{DockerError, Held, Holder};
use zirbana_docker::project::{Label, Project, belongs, labelled, labels};
use zirbana_docker::readiness::ready_existing;
use zirbana_docker::replacement::{can_overlap, can_stage, replacement_body};
use zirbana_docker::rollout::{create, discarded, gone, inspect_container};
use zirbana_plan::folder::OWN;

use crate::error::DeploymentError;

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Stored {
    name: String,
    labels: HashMap<String, String>,
}

impl Stored {
    pub(super) fn mounted(project: &Project, application: &str, container: &str, target: &str) -> Result<(Self, Mount), DeploymentError> {
        let id = super::fingerprint(&(container, target, Option::<&str>::None))?;
        let name = format!("{OWN}{id}");
        let mut ownership = labels(project);
        ownership.extend([(Label::Application.to_string(), application.to_owned()), (Label::Name.to_string(), container.to_owned())]);
        let storage = Self { name, labels: ownership };
        let mount = Mount { typ: Some(MountType::VOLUME), source: Some(storage.name.clone()), target: Some(target.to_owned()), ..Mount::default() };
        Ok((storage, mount))
    }

    async fn found(&self, docker: &Docker) -> Result<bool, DockerError> {
        gone(docker.inspect_volume(&self.name).await)?.map(|volume| self.accepted(&volume)).transpose().map(|volume| volume.is_some())
    }

    pub(super) async fn kept(&self, docker: &Docker) -> Result<(), DockerError> {
        if self.found(docker).await? {
            Ok(())
        } else {
            let request = VolumeCreateRequest { name: Some(self.name.clone()), labels: Some(self.labels.clone()), ..VolumeCreateRequest::default() };
            self.accepted(&docker.create_volume(request).await?)
        }
    }

    fn accepted(&self, volume: &Volume) -> Result<(), DockerError> {
        self.labels.iter().all(|(key, value)| volume.labels.get(key) == Some(value)).then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: self.name.clone(), holder: Holder::Volume }]))
    }
}

// --- [REPLACEMENT] ---------------------------------------------------------------------

pub(super) struct Replacement {
    incoming: String,
    previous: String,
}

const INCOMING: &str = "incoming.";
const PREVIOUS: &str = "previous.";
const RETAINED: &str = "release.";

impl Replacement {
    pub(super) fn new(name: &str) -> Result<Self, DeploymentError> { Ok(Self::at(&super::fingerprint(&name)?)) }

    fn at(key: &str) -> Self { Self { incoming: format!("{OWN}{INCOMING}{key}"), previous: format!("{OWN}{PREVIOUS}{key}") } }

    pub(super) async fn current(&self, docker: &Docker, desired: &Wanted, reusable: impl Fn(&ContainerInspectResponse) -> bool) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let observed = self.owned(docker, &desired.name, desired).await?;
        let previous = self.owned(docker, &self.previous, desired).await?;
        match (previous, observed.as_ref().is_some_and(reusable)) {
            (Some(previous), false) if observed.as_ref().is_some_and(running) => {
                retired(docker, &identified(previous, &self.previous)?).await?;
                Ok(observed)
            }
            (Some(previous), false) => {
                let active = observed.map(|container| identified(container, &desired.name)).transpose()?;
                let staged = self.staged(docker, desired).await?;
                restored(docker, previous, active.as_deref(), staged.as_deref()).await?;
                self.owned(docker, &desired.name, desired).await
            }
            (Some(_), true) | (None, _) => Ok(observed),
        }
    }

    pub(super) async fn replaced(
        &self,
        docker: &Docker,
        desired: &Wanted,
        (previous, desired_names): (Option<ContainerInspectResponse>, &BTreeSet<String>),
        once: bool,
        (prepare, ready): (impl AsyncFnOnce(&str) -> Result<(), DeploymentError>, impl AsyncFnOnce(&str) -> Result<(), DeploymentError>),
    ) -> Result<String, DeploymentError> {
        let configuration = desired.body.host_config.as_ref();
        let ports = configuration
            .and_then(|config| config.port_bindings.as_ref())
            .into_iter()
            .flat_map(|bindings| bindings.values().flatten().flatten())
            .filter_map(|binding| binding.host_port.as_ref()?.parse::<u16>().ok())
            .collect::<BTreeSet<_>>();
        let previous = match previous {
            None if !ports.is_empty() => predecessor(docker, desired, desired_names, &ports).await?,
            previous => previous,
        };
        let live = previous.as_ref().is_some_and(running);
        let mounts = previous.as_ref().and_then(|container| container.mounts.as_deref()).unwrap_or_default();
        let same_process = previous.as_ref().is_some_and(|container| canonical(container.config.as_ref().and_then(|config| config.labels.as_ref())).as_deref() == Some(desired.name.as_str()));
        let mut staged = replacement_body(docker, desired, if same_process { mounts } else { &[] }).await?;
        let overlap = previous.as_ref().is_some_and(|held| can_stage(&staged, held));
        let old = previous.map(|container| identified(container, &desired.name)).transpose()?;
        staged.host_config.iter_mut().for_each(|config| config.restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() }));
        for endpoint in staged.networking_config.iter_mut().flat_map(|net| net.endpoints_config.iter_mut()).flat_map(HashMap::values_mut) {
            endpoint.aliases = None;
        }
        let candidate = create(docker, &self.incoming, *staged).await?;
        prepare(&candidate).await?;
        if let Some(id) = old.as_deref().filter(|_| !overlap) {
            if live {
                renamed(docker, id, &self.previous).await?;
            }
            gone(docker.stop_container(id, None).await)?;
        }
        if !once {
            docker.start_container(&candidate, None).await.map_err(DockerError::from)?;
            ready(&candidate).await?;
        }
        if !once {
            let networks = desired.body.networking_config.iter().flat_map(|config| config.endpoints_config.iter()).flat_map(HashMap::iter);
            for (network, endpoint) in networks.filter(|(_, endpoint)| endpoint.aliases.is_some()) {
                docker.disconnect_network(network, NetworkDisconnectRequest { container: candidate.clone(), force: None }).await.map_err(DockerError::from)?;
                docker.connect_network(network, NetworkConnectRequest { container: candidate.clone(), endpoint_config: Some(endpoint.clone()) }).await.map_err(DockerError::from)?;
            }
        }
        match old.as_deref() {
            Some(id) if overlap => renamed(docker, id, &self.previous).await?,
            Some(id) if !live => retired(docker, id).await?,
            Some(_) | None => {}
        }
        if !once {
            let restart_policy = configuration.and_then(|config| config.restart_policy.clone());
            docker.update_container(&candidate, ContainerUpdateBody { restart_policy, ..ContainerUpdateBody::default() }).await.map_err(DockerError::from)?;
        }
        renamed(docker, &candidate, &desired.name).await?;
        Ok(candidate)
    }

    pub(super) async fn committed(&self, docker: &Docker, desired: &Wanted) -> Result<(), DockerError> {
        match self.owned(docker, &self.previous, desired).await? {
            Some(previous) => retired(docker, &identified(previous, &self.previous)?).await,
            None => Ok(()),
        }
    }

    pub(super) async fn predecessor(&self, docker: &Docker, candidate: &str) -> Result<Option<String>, DockerError> {
        let Some(previous) = inspect_container(docker, &self.previous).await? else { return Ok(None) };
        let active = inspect_container(docker, candidate).await?.filter(running).ok_or_else(|| DockerError::Unanswered { subject: candidate.to_owned() })?;
        let actual = previous.config.as_ref().and_then(|config| config.labels.as_ref());
        let expected = active.config.as_ref().and_then(|config| config.labels.as_ref());
        let owned = labelled(actual, Label::Project) == labelled(expected, Label::Project)
            && session_scope(actual, expected)
            && application(expected).is_some_and(|app| application(actual) == Some(app))
            && canonical(actual).is_some();
        match owned {
            true => identified(previous, &self.previous).map(Some),
            false => Err(DockerError::Held(nev![Held { name: self.previous.clone(), holder: Holder::Container(previous.id) }])),
        }
    }

    pub(super) async fn reversed(&self, docker: &Docker, desired: &Wanted, activated: Option<&str>, once: bool) -> Result<(), DockerError> {
        let previous = self.owned(docker, &self.previous, desired).await?;
        let observed = match (previous.is_some(), once) {
            (false, false) => None,
            _ => self.owned(docker, &desired.name, desired).await?,
        };
        let staged = self.staged(docker, desired).await?;
        let holds_task = once
            && observed.as_ref().is_some_and(|container| {
                let actual = container.config.as_ref().and_then(|config| config.labels.as_ref());
                labelled(actual, Label::ConfigHash) == labelled(desired.body.labels.as_ref(), Label::ConfigHash) && (running(container) || completed(container))
            });
        match previous {
            Some(previous) if !holds_task => {
                let active = observed.map(|container| identified(container, &desired.name)).transpose()?;
                restored(docker, previous, active.as_deref(), staged.as_deref()).await
            }
            _ => {
                if let Some(staged) = staged {
                    retired(docker, &staged).await?;
                }
                if let Some(candidate) = activated.filter(|_| !holds_task) {
                    retired(docker, candidate).await?;
                }
                Ok(())
            }
        }
    }

    async fn staged(&self, docker: &Docker, desired: &Wanted) -> Result<Option<String>, DockerError> {
        self.owned(docker, &self.incoming, desired).await?.map(|container| identified(container, &self.incoming)).transpose()
    }

    async fn owned(&self, docker: &Docker, name: &str, desired: &Wanted) -> Result<Option<ContainerInspectResponse>, DockerError> {
        let observed = inspect_container(docker, name).await?;
        observed
            .map(|held| {
                let actual = held.config.as_ref().and_then(|config| config.labels.as_ref());
                let expected = desired.body.labels.as_ref();
                let same_application = application(expected).is_some_and(|app| application(actual) == Some(app));
                let address = canonical(actual);
                let owns = labelled(actual, Label::Project) == labelled(expected, Label::Project)
                    && session_scope(actual, expected)
                    && ((address.as_deref() == Some(desired.name.as_str()) && labelled(actual, Label::Application) == labelled(expected, Label::Application))
                        || (name == self.previous && same_application && address.is_some()));
                if owns { Ok(held) } else { Err(DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Container(held.id) }])) }
            })
            .transpose()
    }
}

pub(crate) async fn retain(docker: &Docker, project: &Project, id: &str) -> Result<(), DockerError> {
    let staged = retained_name(id);
    let held = inspect_container(docker, id).await?.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let labels = held.config.as_ref().and_then(|config| config.labels.as_ref());
    let owned = held.id.as_deref() == Some(id)
        && belongs(labels, project)
        && application(labels).is_some()
        && session_scope(labels, None)
        && held.host_config.as_ref().is_some_and(|host| host.auto_remove != Some(true));
    if !owned {
        return Err(DockerError::Held(nev![Held { name: staged, holder: Holder::Container(held.id) }]));
    }
    if running(&held) {
        docker.stop_container(id, None).await?;
    }
    match held.name.as_deref().map(|name| name.trim_start_matches('/')) {
        Some(name) if name == staged => Ok(()),
        _ => renamed(docker, id, &staged).await,
    }
}

pub(crate) async fn historical(docker: &Docker, project: &Project, name: &str, process: &str, id: &str) -> Result<ContainerInspectResponse, DockerError> {
    let held = inspect_container(docker, id).await?.ok_or_else(|| DockerError::Unanswered { subject: id.to_owned() })?;
    let labels = held.config.as_ref().and_then(|config| config.labels.as_ref());
    let owned = held.id.as_deref() == Some(id)
        && belongs(labels, project)
        && session_scope(labels, None)
        && canonical(labels).as_deref() == Some(name)
        && labelled(labels, Label::Application) == Some(process)
        && held.image.as_ref().is_some_and(|image| !image.is_empty())
        && held.host_config.as_ref().is_some_and(|host| host.auto_remove != Some(true));
    owned.then_some(()).ok_or_else(|| DockerError::Held(nev![Held { name: name.to_owned(), holder: Holder::Container(held.id.clone()) }]))?;
    Ok(held)
}

pub(crate) fn interrupts(current: Option<&ContainerInspectResponse>, retained: Option<&ContainerInspectResponse>) -> bool {
    current.zip(retained).is_some_and(|(current, retained)| {
        let holds_resources = current.state.as_ref().is_some_and(|state| state.running == Some(true) || state.restarting == Some(true));
        current.id != retained.id && holds_resources && !can_overlap(current, retained)
    })
}

pub(crate) async fn restage(docker: &Docker, current: Option<&ContainerInspectResponse>, retained: &ContainerInspectResponse, name: &str) -> Result<(), NEVec<DockerError>> {
    let prior = retained.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() })?;
    let stopped = current.filter(|_| interrupts(current, Some(retained))).and_then(|held| held.id.as_deref());
    if let Some(current) = stopped {
        docker.stop_container(current, None).await.map_err(DockerError::from)?;
    }
    let start = !running(retained);
    let started = async {
        if start {
            docker.start_container(prior, None).await.map_err(DockerError::from)?;
        }
        ready_existing(docker, retained).await
    }
    .await;
    match started {
        Ok(()) => Ok(()),
        Err(mut failures) => {
            let recovered = async {
                if start {
                    gone(docker.stop_container(prior, None).await)?;
                }
                if let Some(current) = stopped {
                    docker.start_container(current, None).await.map_err(DockerError::from)?;
                }
                Ok::<_, DockerError>(())
            }
            .await;
            failures.extend(recovered.err());
            Err(failures)
        }
    }
}

fn retained_name(id: &str) -> String { format!("{OWN}{RETAINED}{id}") }

pub(super) fn retained(container: &ContainerSummary) -> bool {
    container.names.iter().flatten().any(|name| name.trim_start_matches('/').strip_prefix(OWN).is_some_and(|name| name.starts_with(RETAINED)))
}

pub(super) async fn listed(docker: &Docker, project: &Project, scope: Option<&HashMap<String, String>>) -> Result<Vec<ContainerSummary>, DockerError> {
    let containers = docker.project_containers(project).await?;
    Ok(containers
        .into_iter()
        .filter(|container| {
            let labels = container.labels.as_ref();
            labelled(labels, Label::Application).is_some() && session_scope(labels, scope)
        })
        .collect())
}

pub(crate) async fn recover(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<(), DeploymentError> { recovering(docker, project, None, bound).await }

pub(super) async fn recovering(docker: &Docker, project: &Project, scope: Option<&HashMap<String, String>>, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let containers = listed(docker, project, scope).await?;
    let physical = containers.iter().flat_map(|container| container.names.iter().flatten().map(move |name| (name.trim_start_matches('/'), container))).collect::<HashMap<_, _>>();
    let slots = physical
        .keys()
        .filter_map(|name| {
            let stage = name.strip_prefix(OWN)?;
            stage.strip_prefix(INCOMING).or_else(|| stage.strip_prefix(PREVIOUS))
        })
        .collect::<BTreeSet<_>>();
    if slots.is_empty() {
        return Ok(());
    }
    let active = physical
        .iter()
        .filter(|&(&name, held)| canonical(held.labels.as_ref()).as_deref() == Some(name))
        .map(|(&name, held)| super::fingerprint(&name).map(|key| (key, *held)))
        .collect::<Result<HashMap<_, _>, _>>()?;
    let failures = stream::iter(slots)
        .map(async |key| {
            let Replacement { incoming, previous } = Replacement::at(key);
            let staged = physical.get(incoming.as_str()).map(|held| held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: incoming.clone() })).transpose()?;
            let observant = active.get(key).map(|held| held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: key.to_owned() })).transpose()?;
            let previous_id = physical.get(previous.as_str()).map(|held| held.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: previous.clone() })).transpose()?;
            let prior = match previous_id {
                Some(id) => inspect_container(docker, id).await?,
                None => None,
            };
            let deployed = match (prior.as_ref(), observant) {
                (Some(_), Some(id)) => inspect_container(docker, id).await?,
                _ => None,
            };
            match (prior, deployed.as_ref().is_some_and(|held| running(held) || successful_task(held))) {
                (Some(prior), false) => restored(docker, prior, observant, staged).await,
                _ => match staged {
                    Some(staged) => retired(docker, staged).await,
                    None => Ok(()),
                },
            }
        })
        .buffer_unordered(bound.get())
        .filter_map(async |result| result.err())
        .collect::<Vec<_>>()
        .await;
    NEVec::try_from_vec(failures).map_or(Ok(()), |failures| Err(failures.into()))
}

async fn restored(docker: &Docker, previous: ContainerInspectResponse, active: Option<&str>, staged: Option<&str>) -> Result<(), DockerError> {
    let stopped = !running(&previous);
    let address = previous.name.as_deref().unwrap_or_default();
    let name = canonical(previous.config.as_ref().and_then(|config| config.labels.as_ref())).ok_or_else(|| DockerError::Unanswered { subject: address.to_owned() })?;
    let old = previous.id.as_deref().ok_or_else(|| DockerError::Unanswered { subject: address.to_owned() })?;
    if let Some(staged) = staged {
        gone(docker.stop_container(staged, None).await)?;
    }
    let restored = async {
        if let Some(candidate) = active {
            gone(docker.stop_container(candidate, None).await)?;
        }
        if stopped {
            docker.start_container(old, None).await?;
        }
        if let Some(candidate) = active {
            discarded(docker, candidate).await?;
        }
        renamed(docker, old, &name).await
    }
    .await;
    let removed = match staged {
        Some(staged) => discarded(docker, staged).await,
        None => Ok(()),
    };
    restored.and(removed)
}

async fn predecessor(docker: &Docker, desired: &Wanted, desired_names: &BTreeSet<String>, ports: &BTreeSet<u16>) -> Result<Option<ContainerInspectResponse>, DockerError> {
    let expected = desired.body.labels.as_ref();
    let (project, app) = labelled(expected, Label::Project).zip(application(expected)).ok_or_else(|| DockerError::Unanswered { subject: desired.name.clone() })?;
    let filters = HashMap::from([("label".to_owned(), vec![format!("{}={project}", Label::Project), Label::Application.to_string()])]);
    let containers = docker.list_containers(Some(ListContainersOptions { filters: Some(filters), ..ListContainersOptions::default() })).await?;
    let old = containers.into_iter().find_map(|container| {
        let labels = container.labels.as_ref();
        let name = canonical(labels)?;
        let named = container.names.iter().flatten().any(|physical| physical.trim_start_matches('/') == name.as_ref());
        let publishes = container.ports.iter().flatten().any(|port| port.public_port.is_some_and(|port| ports.contains(&port)));
        (named && publishes && !desired_names.contains(name.as_ref()) && session_scope(labels, expected) && labelled(labels, Label::Project) == Some(project) && application(labels) == Some(app))
            .then_some(container.id)
            .flatten()
    });
    match old {
        Some(id) => inspect_container(docker, &id).await,
        None => Ok(None),
    }
}

fn application(labels: Option<&HashMap<String, String>>) -> Option<&str> { labelled(labels, Label::Application)?.split_once('.').map(|(app, _)| app) }

fn canonical(labels: Option<&HashMap<String, String>>) -> Option<Cow<'_, str>> {
    let name = labelled(labels, Label::Name)?;
    if labelled(labels, Label::Session).is_some() && !name.starts_with(OWN) {
        let project = labelled(labels, Label::Project)?;
        let process = labelled(labels, Label::Application)?;
        Some(Cow::Owned(format!("{OWN}{project}.app.{process}")))
    } else {
        Some(Cow::Borrowed(name))
    }
}

fn session_scope(actual: Option<&HashMap<String, String>>, expected: Option<&HashMap<String, String>>) -> bool {
    [Label::Session, Label::Home, Label::Engine].into_iter().all(|key| labelled(actual, key) == labelled(expected, key))
}

pub(super) fn running(container: &ContainerInspectResponse) -> bool {
    container.state.as_ref().is_some_and(|state| state.running == Some(true) && state.restarting != Some(true) && state.paused != Some(true))
}

pub(super) fn completed(container: &ContainerInspectResponse) -> bool {
    container.state.as_ref().is_some_and(|state| state.status == Some(ContainerStateStatusEnum::EXITED) && state.exit_code == Some(0))
}

fn successful_task(container: &ContainerInspectResponse) -> bool {
    let policy = container.host_config.as_ref().and_then(|host| host.restart_policy.as_ref()).and_then(|restart| restart.name);
    policy == Some(RestartPolicyNameEnum::NO) && completed(container)
}

fn identified(container: ContainerInspectResponse, name: &str) -> Result<String, DockerError> { container.id.ok_or_else(|| DockerError::Unanswered { subject: name.to_owned() }) }

pub(crate) async fn renamed(docker: &Docker, id: &str, name: &str) -> Result<(), DockerError> {
    match docker.rename_container(id, bollard::query_parameters::RenameContainerOptions { name: name.to_owned() }).await {
        Ok(()) => Ok(()),
        Err(_)
            if inspect_container(docker, id)
                .await
                .is_ok_and(|held| held.is_some_and(|held| held.id.as_deref() == Some(id) && held.name.as_deref().is_some_and(|actual| actual.trim_start_matches('/') == name))) =>
            Ok(()),
        Err(source) => Err(source.into()),
    }
}

pub(super) async fn retired(docker: &Docker, id: &str) -> Result<(), DockerError> {
    gone(docker.stop_container(id, None).await)?;
    discarded(docker, id).await
}
