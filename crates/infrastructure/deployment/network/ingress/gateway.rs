use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, HostConfig, Mount, MountType, NetworkConnectRequest, NetworkDisconnectRequest, Volume, VolumeCreateRequest};
use futures::future::OptionFuture;
use serde_json::Value;
use zirbana::reference::{Id, Kind};
use zirbana::route::Ingress;
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::ports::publish;
use zirbana_docker::containers::{id_of, is_running, labels, name_of};
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::projects::replacement::{Handover, Retention};
use zirbana_docker::{ContainerSpec, Docker, Label, Project, projects};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{Resolver, Startup};
use zirbana_reverse_proxy::traefik::{Administration, LoadedConfiguration, Proxy};

use super::exposure::{Entry, Exposure};
use super::{LOADS_WITHIN, refused};
use crate::DeploymentError;
use crate::changes::{ObservedState, ResourceObservation};
use crate::containers::pinned;
use crate::host::ownership::{Component, NAMESPACE, ingress_project, labelled};
use crate::host::paths::RESOURCE_PREFIX;
use crate::host::processors;
use crate::state::Snapshot;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/var/lib/traefik";

pub(super) const RESOLVER: &str = "public";

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Gateway<'deployment> {
    pub docker: &'deployment Docker,
    pub project: &'deployment Project,
    pub owner: &'deployment Id<{ Kind::Machine }>,
    pub name: String,
    frontend: Cow<'deployment, Project>,
}

impl<'deployment> Gateway<'deployment> {
    pub(crate) fn new(docker: &'deployment Docker, project: &'deployment Project, owner: &'deployment Id<{ Kind::Machine }>) -> Self {
        let frontend = ingress_project(project);
        Self { docker, project, owner, name: proxy_name(&frontend), frontend }
    }

    const fn shared(&self) -> Option<&Project> {
        match &self.frontend {
            Cow::Owned(project) => Some(project),
            Cow::Borrowed(_) => None,
        }
    }

    // --- [OBSERVATION]

    async fn observe<'seen>(&self, observed: &'seen projects::Observation, bound: NonZero<usize>) -> Result<Cow<'seen, projects::Observation>, DeploymentError> {
        match self.shared() {
            None => Ok(Cow::Borrowed(observed)),
            Some(project) => Ok(Cow::Owned(projects::Observation { retain_others: true, ..self.docker.observe_project(project, bound).await? })),
        }
    }

    fn installed<'observed>(&self, observed: &'observed projects::Observation) -> Option<&'observed ContainerInspectResponse> {
        observed.containers.iter().find(|container| name_of(container) == Some(&self.name))
    }

    fn is_joined(&self, proxy: &ContainerInspectResponse) -> bool { self.shared().is_none_or(|frontend| bridges(proxy, frontend).contains(self.project.network().name.as_str())) }

    fn serves_others(&self, proxy: &ContainerInspectResponse) -> bool { self.shared().is_some_and(|frontend| bridges(proxy, frontend).iter().any(|name| *name != self.project.network().name)) }

    // --- [CONTAINERS]

    pub(super) async fn open(
        &self,
        observed: &projects::Observation,
        exposure: &Exposure,
        public: Option<&Ingress>,
        account: Option<&[u8]>,
        keeps: bool,
        bound: NonZero<usize>,
    ) -> Result<(Proxy<Container<'deployment>>, LoadedConfiguration), DeploymentError> {
        let observation = self.observe(observed, bound).await?;
        let installed = self.installed(&observation);
        let is_kept = |proxy: &&ContainerInspectResponse| is_running(proxy) && (keeps || public.is_none() && self.serves_others(proxy));
        let converged = match installed.filter(is_kept).and_then(|proxy| proxy.id.clone()) {
            Some(id) => Ok(id),
            None => Box::pin(self.converge(&observation, exposure, public, bound)).await,
        };
        let before = installed.and_then(|proxy| proxy.id.as_ref());
        let replaced = match &converged {
            Ok(id) => Some(id).filter(|id| before != Some(*id)),
            Err(_) => before,
        }
        .cloned();
        let answering = async {
            let proxy = serving(self.docker, converged?);
            if let Some(account) = account.filter(|_| self.shared().is_none() && public.is_some_and(|public| public.certificates.is_some()))
                && proxy.account().await?.is_none()
            {
                proxy.import_account(account).await?;
            }
            let current = installed.filter(|container| container.id.as_ref() == Some(&proxy.host.id));
            let is_joining = self.shared().is_some() && current.is_none_or(|container| !self.is_joined(container));
            let answer = async || Ok::<_, DeploymentError>(proxy.answering(LOADS_WITHIN).await?);
            let loaded = if is_joining { self.joined(&proxy.host.id, answer).await } else { answer().await }?;
            Ok::<_, DeploymentError>((proxy, loaded))
        };
        match Box::pin(answering).await {
            Ok((proxy, loaded)) => Ok(self.docker.settle(&self.frontend, &proxy.host.id, Handover::Complete).await.map(|()| (proxy, loaded))?),
            Err(error) => {
                let undone = OptionFuture::from(replaced.as_deref().map(|id| Box::pin(self.docker.settle(&self.frontend, id, Handover::RollBack)))).await.transpose();
                DeploymentError::cleaned(Err(error), undone.map(drop).map_err(DeploymentError::from))
            }
        }
    }

    async fn joined<T>(&self, proxy: &str, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let network = self.docker.ensure_network(&self.project.namespace, self.project.network()).await?;
        self.docker.api().connect_network(&network, NetworkConnectRequest { container: proxy.to_owned(), endpoint_config: None }).await?;
        match work().await {
            Ok(done) => Ok(done),
            Err(error) => DeploymentError::cleaned(Err(error), leave(self.docker, &network, proxy).await),
        }
    }

    async fn converge(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>, bound: NonZero<usize>) -> Result<String, DeploymentError> {
        let volume = state_volume(&self.name);
        if !observed.volumes.iter().any(|existing| existing.name == volume && owns_state(&self.frontend, existing, &self.name)) {
            self.installed(observed).is_none().ok_or_else(|| refused(self.owner.name(), format!("retained ingress state {volume} is missing")))?;
            let marks = [(NAMESPACE.key(Label::Name), self.name.clone()), Component::Ingress.label()];
            let labels = self.frontend.labels().into_iter().chain(marks).collect();
            self.docker.ensure_volume(&self.project.namespace, VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        }
        let plan = self.plan(observed, exposure, public)?;
        let mut started = self.docker.apply_plan(&self.frontend, plan, bound).await?;
        started.remove(&projects::plan::Resource::Container(self.name.clone())).ok_or_else(|| refused(self.owner.name(), format!("proxy {} did not start", self.name)))
    }

    fn plan(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>) -> Result<Plan, DeploymentError> {
        let plan = Plan::new(&self.frontend, &[self.spec(exposure, public)], &[], observed)?;
        let conflicts = self.installed(observed).is_some_and(|proxy| self.serves_others(proxy)) && plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        (!conflicts)
            .then_some(plan)
            .ok_or_else(|| refused(self.owner.name(), "the active previews on this machine use a different ingress configuration. Keep the same ports and ACME account or retire them first"))
    }

    pub(crate) async fn planned(&self, observed: &projects::Observation, exposure: &Exposure, public: Option<&Ingress>, bound: NonZero<usize>) -> Result<ResourceObservation, DeploymentError> {
        let observation = self.observe(observed, bound).await?;
        let installed = self.installed(&observation);
        let is_reused = public.is_none() && installed.is_some_and(|proxy| is_running(proxy) && self.serves_others(proxy));
        let plan = (!is_reused).then(|| self.plan(&observation, exposure, public)).transpose()?;
        let replacing = plan.into_iter().flat_map(|plan| plan.steps).find_map(|step| if let Change::Install(members) = step.change { Some(members) } else { None });
        let (status, interruption) = match (installed, replacing) {
            (None, _) => (ObservedState::Absent, Interruption::None),
            (Some(proxy), _) if !is_running(proxy) => (ObservedState::Differs(BTreeSet::from(["State.Status".to_owned()])), Interruption::None),
            (Some(_), Some(members)) => (ObservedState::Differs(members.iter().flat_map(|member| &member.reasons).map(ToString::to_string).collect()), Interruption::Service),
            (Some(proxy), None) if !self.is_joined(proxy) => (ObservedState::Absent, Interruption::None),
            (Some(_), None) => (ObservedState::Same, Interruption::None),
        };
        Ok(ResourceObservation { status, effects: (interruption, DataEffect::Retained), shown: Value::Null, .. })
    }

    fn spec(&self, exposure: &Exposure, public: Option<&Ingress>) -> ContainerSpec {
        let certificates = public.and_then(|public| public.certificates.as_ref());
        let open = [public.map(|_| Entry::Public), certificates.map(|_| Entry::Tls)].into_iter().flatten().collect::<Vec<_>>();
        let directory = certificates.and_then(|account| account.directory.as_ref()).map(|directory| directory.as_ref().to_string());
        let startup = Startup {
            routes: DIRECTORY,
            entry_points: &[Entry::Private, Entry::Edge].iter().chain(&open).map(|entry| entry.point()).collect::<Vec<_>>(),
            resolver: certificates.map(|account| Resolver { name: RESOLVER, email: account.email.as_ref(), directory: directory.as_deref(), http: Entry::Public.into(), https: Entry::Tls.into() }),
            metrics: true,
            ..
        };
        let body = ContainerCreateBody {
            cmd: Some(startup.command().into()),
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(state_volume(&self.name)), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
                port_bindings: Some(publish(exposure.ports(&open))),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(startup.healthcheck())), within: LOADS_WITHIN, .. };
        let service = Self::service(&self.frontend, &Component::Ingress, &self.name, ServiceEngine::Traefik, probe, body);
        ContainerSpec { retention: Retention::Keep, allow_extra_networks: self.shared().is_some(), ..service }
    }

    pub(super) fn service(project: &Project, component: &Component, name: &str, engine: ServiceEngine, probe: Probe, body: ContainerCreateBody) -> ContainerSpec {
        let labels = Some(HashMap::from([component.label(), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let service = ContainerSpec::service(project, name, pinned(engine.image()), &[], ContainerCreateBody { labels, ..body });
        ContainerSpec { name: name.to_owned(), probe, ..service }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CERTIFICATES]

pub(crate) async fn account(docker: &Docker, project: &Project) -> Result<Option<Vec<u8>>, DeploymentError> {
    let Some((proxy, _)) = retained_proxy(docker, project).await? else { return Ok(None) };
    Ok(proxy.account().await?)
}

// --- [PROXIES]

fn bridges<'container>(container: &'container ContainerInspectResponse, frontend: &Project) -> BTreeSet<&'container str> {
    let primary = frontend.network().name;
    container.network_settings.iter().flat_map(|settings| &settings.networks).flat_map(HashMap::keys).map(String::as_str).filter(|name| *name != primary).collect()
}

fn is_proxy(container: &ContainerInspectResponse, frontend: &Project) -> bool { frontend.owns(labels(container)) && Component::read(labels(container)) == Some(Component::Ingress) }

fn owns_state(frontend: &Project, volume: &Volume, name: &str) -> bool { frontend.owns_volume(volume, None) && labelled(Some(&volume.labels), Label::Name) == Some(name) }

pub(crate) async fn close(docker: &Docker, project: &Project, machine: &Id<{ Kind::Machine }>, state: &Snapshot, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let frontend = ingress_project(project);
    let (name, network) = (proxy_name(&frontend), project.network().name);
    let shared = match &frontend {
        Cow::Owned(_) => docker.container(&name).await?,
        Cow::Borrowed(_) => None,
    };
    shared.as_ref().is_none_or(|proxy| is_proxy(proxy, &frontend)).ok_or_else(|| refused(machine.name(), format!("cannot identify preview proxy {name}")))?;
    let serving_others = shared.filter(|proxy| bridges(proxy, &frontend).iter().any(|bridge| *bridge != network));
    if serving_others.as_ref().is_some_and(|proxy| !is_running(proxy)) {
        docker.restart(&name).await?;
    }
    super::detach(project, docker, machine, state).await?;
    remove(docker, project, bound).await?;
    match serving_others {
        Some(proxy) if bridges(&proxy, &frontend).contains(network.as_str()) => leave(docker, &network, id_of(&proxy)?).await,
        Some(_) => Ok(()),
        None => {
            if let Cow::Owned(previews) = &frontend {
                remove(docker, previews, bound).await?;
                docker.remove_owned_network(previews, &previews.network().name).await?;
            }
            remove_state(docker, &frontend, machine, &name).await
        }
    }
}

async fn leave(docker: &Docker, network: &str, proxy: &str) -> Result<(), DeploymentError> {
    Ok(docker.api().disconnect_network(network, NetworkDisconnectRequest { container: proxy.to_owned(), force: None }).await?)
}

async fn remove(docker: &Docker, project: &Project, bound: NonZero<usize>) -> Result<(), DeploymentError> {
    let containers = docker.project_containers(project).await?;
    let ingress =
        containers.iter().filter(|container| matches!(Component::read(container.labels.as_ref()), Some(Component::Ingress | Component::Tunnel(_)))).filter_map(|container| container.id.as_deref());
    Ok(docker.remove_each(project, ingress, bound).await?)
}

async fn remove_state(docker: &Docker, frontend: &Project, machine: &Id<{ Kind::Machine }>, proxy: &str) -> Result<(), DeploymentError> {
    let name = state_volume(proxy);
    let Some(volume) = docker.volume(&name).await? else { return Ok(()) };
    owns_state(frontend, &volume, proxy).ok_or_else(|| refused(machine.name(), format!("the proxy does not own volume {name}")))?;
    Ok(docker.remove_volume(&name).await?)
}

fn state_volume(proxy: &str) -> String { format!("{proxy}.state") }

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

pub(crate) async fn retained_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<(Proxy<Container<'docker>>, bool)>, DeploymentError> {
    let frontend = ingress_project(project);
    let name = proxy_name(&frontend);
    let Some(container) = docker.container(&name).await? else { return Ok(None) };
    if !is_proxy(&container, &frontend) {
        return Err(DeploymentError::Destination { name, reason: "the native ingress identity could not be confirmed".to_owned() });
    }
    let is_stopped = container.state.as_ref().and_then(|state| state.running) == Some(false);
    Ok(Some((serving(docker, id_of(&container)?.to_owned()), is_stopped)))
}

pub(crate) async fn running_proxy<'docker>(docker: &'docker Docker, project: &Project) -> Result<Option<Proxy<Container<'docker>>>, DeploymentError> {
    Ok(retained_proxy(docker, project).await?.filter(|(_, is_stopped)| !is_stopped).map(|(proxy, _)| proxy))
}

fn serving(docker: &Docker, id: String) -> Proxy<Container<'_>> {
    let host = Container { docker, namespace: NAMESPACE, id, concurrency: processors() };
    Proxy { host, administration: Administration { .. }, directory: DIRECTORY.to_owned() }
}
