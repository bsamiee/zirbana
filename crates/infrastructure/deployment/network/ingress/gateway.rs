use core::{iter, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::error::Report;

use bollard::errors::Error;
use bollard::models::{
    ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountType, NetworkConnectRequest, NetworkCreateRequest, NetworkDisconnectRequest, NetworkingConfig, Volume, VolumeCreateRequest,
};
use bollard::query_parameters::KillContainerOptions;
use futures::future::OptionFuture;
use ipnet::IpNet;
use nonempty_collections::NEBTreeSet;
use secrecy::SecretSlice;
use tokio::time::{Instant, sleep, timeout};
use zirbana::names::Hostname;
use zirbana::reference::{Id, Kind};
use zirbana::route::{Acme, Ingress};
use zirbana_certificates::{ExternalAccountKey, SubjectName};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::containers::{self, Signal};
use zirbana_docker::ports::publish;
use zirbana_docker::projects::plan::{Adjustment, Desired, Plan, Step, at_once};
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{ContainerSpec, Docker, Label, Project, ProjectClient, Resource, projects};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::desired::ObservedState;
use zirbana_provisioning::graph::{DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_reverse_proxy::traefik::docker::Container;
use zirbana_reverse_proxy::traefik::startup::{Authority, EntryPoint, Metrics, Profile, Resolver, Shutdown, Startup};
use zirbana_reverse_proxy::traefik::{Endpoint, LoadedConfiguration, Proxy, Routes};

use super::exposure::Entry;
use super::tls::CertificateFiles;
use super::{LOADS_WITHIN, edge, is_own};
use crate::DeploymentError;
use crate::changes::observation::ResourceObservation;
use crate::errors::refused;
use crate::host::ownership::{Component, NAMESPACE, labelled};
use crate::host::paths::RESOURCE_PREFIX;
use crate::network::connectivity::private_routes::private_only;
use crate::operator::Operator;
use crate::state::work::routes::Exposure;

// --- [VALUES] --------------------------------------------------------------------------

const DIRECTORY: &str = "/var/lib/traefik";

const PROFILE_LIFETIME: Duration = Duration::from_hours(6 * 24);

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Gateway<'deployment> {
    docker: &'deployment ProjectClient,
    pub(super) owner: &'deployment Id<{ Kind::Machine }>,
    name: String,
    frontend: Cow<'deployment, ProjectClient>,
    observed: Cow<'deployment, projects::Observation>,
    pub(super) exposure: Exposure,
    public: Option<&'deployment Ingress>,
    account: Option<(&'deployment Acme, Option<ExternalAccountKey>)>,
    private: BTreeSet<&'deployment Hostname>,
}

impl Operator<'_> {
    pub(crate) async fn gateway<'deployment>(
        &'deployment self,
        docker: &'deployment ProjectClient,
        owner: &'deployment Id<{ Kind::Machine }>,
        observed: &'deployment projects::Observation,
        exposure: Exposure,
    ) -> Result<Gateway<'deployment>, DeploymentError> {
        let frontend = frontend(docker, &self.entrance());
        let observed = match &frontend {
            Cow::Borrowed(_) => Cow::Borrowed(observed),
            Cow::Owned(shared) => Cow::Owned(shared.observe().await?),
        };
        let public = self.public_ingress();
        let account = public.and_then(|public| public.certificates.as_ref());
        let external = account.and_then(|account| account.authority.as_ref()?.external_account.as_ref()).map(|declared| self.accounts.external_account(declared));
        let external = OptionFuture::from(external).await.transpose()?;
        let private = private_only(self.view.routes()).map(|routed| &routed.hostname).collect();
        Ok(Gateway { docker, owner, name: proxy_name(&frontend.project), frontend, observed, exposure, public, account: account.map(|account| (account, external)), private })
    }
}

impl Gateway<'_> {
    fn endpoint(&self, name: Option<&str>) -> EndpointSettings {
        let aliases = iter::chain(name.map(str::to_owned), self.private.iter().map(ToString::to_string));
        EndpointSettings { aliases: Some(aliases.collect()), ..EndpointSettings::default() }
    }

    const fn shared(&self) -> Option<&ProjectClient> {
        match &self.frontend {
            Cow::Owned(frontend) => Some(frontend),
            Cow::Borrowed(_) => None,
        }
    }

    fn installed(&self) -> Option<&containers::Container> { self.observed.containers.iter().find(|container| container.name == self.name) }

    fn is_joined(&self, proxy: &containers::Container) -> bool { self.shared().is_none_or(|frontend| bridges(proxy, &frontend.project).contains(self.docker.project.network().name.as_str())) }

    fn serves_others(&self, proxy: &containers::Container) -> bool {
        self.shared().is_some_and(|frontend| bridges(proxy, &frontend.project).iter().any(|name| *name != self.docker.project.network().name))
    }

    fn kept(&self, keeps: bool) -> Option<&containers::Container> { self.installed().filter(|proxy| proxy.is_running() && (keeps || self.public.is_none() && self.serves_others(proxy))) }

    // --- [CONTAINERS]

    pub(super) async fn open(&self, account: Option<&SecretSlice<u8>>, keeps: bool) -> Result<(Proxy<Container>, LoadedConfiguration), DeploymentError> {
        let installed = self.installed();
        let converged = match self.kept(keeps).map(|proxy| proxy.id.clone()) {
            Some(id) => Ok(id),
            None => Box::pin(self.converge()).await,
        };
        let before = installed.map(|proxy| &proxy.id);
        let replaced = converged.as_ref().map_or(before, |id| Some(id).filter(|id| before != Some(*id))).cloned();
        let answering = async {
            let proxy = serving(self.docker, converged?);
            if let Some(account) = account.filter(|_| self.shared().is_none() && self.account.is_some())
                && proxy.account().await?.is_none()
            {
                proxy.import_account(account).await?;
            }
            let current = installed.filter(|container| container.id == proxy.host.id);
            let is_joining = self.shared().is_some() && current.is_none_or(|container| !self.is_joined(container));
            let answer = async || Ok::<_, DeploymentError>(proxy.answering(LOADS_WITHIN).await?);
            let loaded = if is_joining { self.joined(&proxy.host.id, answer).await } else { answer().await }?;
            Ok::<_, DeploymentError>((proxy, loaded))
        };
        match Box::pin(answering).await {
            Ok((proxy, loaded)) => Ok(self.frontend.settle(&proxy.host.id, Handover::Complete).await.map(|()| (proxy, loaded))?),
            Err(error) => {
                let undone = OptionFuture::from(replaced.as_deref().map(|id| Box::pin(self.frontend.settle(id, Handover::RollBack)))).await.transpose();
                DeploymentError::cleaned(Err(error), undone.map(drop).map_err(DeploymentError::from))
            }
        }
    }

    async fn joined<T>(&self, proxy: &str, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let network = self.docker.ensure_network(self.docker.project.network()).await?;
        self.docker.api().connect_network(&network, NetworkConnectRequest { container: proxy.to_owned(), endpoint_config: Some(self.endpoint(None)) }).await?;
        match work().await {
            Ok(done) => Ok(done),
            Err(error) => DeploymentError::cleaned(Err(error), leave(self.docker, &network, proxy).await),
        }
    }

    async fn converge(&self) -> Result<String, DeploymentError> {
        let volume = state_volume(&self.name);
        if !self.observed.volumes.iter().any(|existing| existing.name == volume && owns_state(&self.frontend.project, existing, &self.name)) {
            self.installed().is_none().ok_or_else(|| refused(&self.owner.into(), format!("retained ingress state {volume} is missing")))?;
            let marks = [(NAMESPACE.key(Label::Name), self.name.clone()), Component::Ingress.label()];
            let labels = self.frontend.project.labels().into_iter().chain(marks).collect();
            self.docker.ensure_volume(VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        }
        self.docker.ensure_network(NetworkCreateRequest { name: edge_network(&self.frontend.project), ..self.frontend.project.network() }).await?;
        let plan = self.plan(&self.edge_ranges().await?)?;
        let mut started = self.frontend.apply(plan, at_once).await.into_result()?;
        started.remove(&Resource::Container(self.name.clone())).ok_or_else(|| refused(&self.owner.into(), format!("proxy {} did not start", self.name)))
    }

    async fn edge_ranges(&self) -> Result<Vec<IpNet>, DeploymentError> {
        let network = self.docker.network(&edge_network(&self.frontend.project)).await?;
        Ok(network.and_then(|network| network.ipam?.config).into_iter().flatten().filter_map(|assigned| assigned.subnet?.parse().ok()).collect())
    }

    fn plan(&self, edge: &[IpNet]) -> Result<Plan, DeploymentError> {
        let ended = self.installed().filter(|proxy| self.shared().is_none() && proxy.has_ended() && !proxy.is_completed());
        let desired = Desired { restarting: ended.map(|proxy| proxy.id.clone()).into_iter().collect(), keeps_undeclared: true, ..self.spec(edge).into() };
        let plan = self.frontend.plan(&desired, &self.observed)?;
        let conflicts = self.installed().is_some_and(|proxy| self.serves_others(proxy)) && plan.installed().next().is_some();
        (!conflicts)
            .then_some(plan)
            .ok_or_else(|| refused(&self.owner.into(), "the active previews on this machine use a different ingress configuration. Keep the same ports and ACME account or retire them first"))
    }

    pub(crate) async fn planned(&self, files: &CertificateFiles<'_>) -> Result<ResourceObservation, DeploymentError> {
        let installed = self.installed();
        let edge = self.edge_ranges().await?;
        let plan = self.kept(false).is_none().then(|| self.plan(&edge)).transpose()?;
        let steps = plan.map_or_default(|plan| plan.steps);
        let is_renamed = steps.iter().flat_map(Step::adjustments).any(|adjustment| matches!(adjustment, Adjustment::Networks(_)));
        let replacing = steps.iter().map(Step::members).find(|members| !members.is_empty());
        let (state, interruption) = match (installed, replacing) {
            (None, _) => (ObservedState::Absent, Interruption::None),
            (Some(proxy), _) if !proxy.is_running() => (ObservedState::Differs(NEBTreeSet::new("State.Status".to_owned())), Interruption::None),
            (Some(_), Some(members)) => (members.iter().flat_map(|member| &member.reasons).map(ToString::to_string).collect::<BTreeSet<_>>().into(), Interruption::Service),
            (Some(proxy), None) if !self.is_joined(proxy) => (ObservedState::Absent, Interruption::None),
            (Some(_), None) if is_renamed => (ObservedState::Differs(NEBTreeSet::new("hostnames".to_owned())), Interruption::Connections),
            (Some(_), None) if self.account.is_none() && files.is_empty() => (ObservedState::Current, Interruption::None),
            (Some(proxy), None) => {
                let compared = files.compare(&serving(self.docker, proxy.id.clone())).await;
                compared.unwrap_or_else(|unanswered| (ObservedState::Unread(Report::new(unanswered).to_string()), Interruption::Unknown))
            }
        };
        Ok(ResourceObservation { state, effects: Some((interruption, DataEffect::Retained)), .. })
    }

    fn spec(&self, edge: &[IpNet]) -> ContainerSpec {
        let Self { exposure, public, account, .. } = self;
        let open = [public.map(|_| Entry::Public), public.and_then(|public| public.certificates.as_ref()).map(|_| Entry::Tls)].into_iter().flatten().collect::<Vec<_>>();
        let tunnel = EntryPoint { forwarded_headers: edge, ..Entry::Edge.point() };
        let entry_points = [Entry::Private, Entry::PrivateTls].iter().chain(&open).map(|entry| entry.opened(*public)).chain([tunnel]).collect::<Vec<_>>();
        let directory = account.as_ref().and_then(|(account, _)| Some(account.authority.as_ref()?.directory.as_ref().to_string()));
        let resolver = account.as_ref().map(|(account, key)| Resolver {
            email: account.email.as_ref(),
            http: Entry::Public.point(),
            authority: directory.as_deref().map(|directory| Authority { directory, external_account: key.as_ref() }),
            profile: account.profile.as_ref().map(|profile| Profile { name: profile.as_ref(), lifetime: PROFILE_LIFETIME }),
        });
        let startup = Startup { directory: DIRECTORY, entry_points: &entry_points, resolver: resolver.as_ref(), metrics: Some(Metrics { .. }), .. };
        let named = EndpointSettings { aliases: Some(vec![self.name.clone()]), ..EndpointSettings::default() };
        let own = self.shared().map_or_else(|| self.endpoint(Some(&self.name)), |_| named.clone());
        let networks = HashMap::from([(self.frontend.project.network().name, own), (edge_network(&self.frontend.project), EndpointSettings { gw_priority: Some(-1), ..named })]);
        let body = ContainerCreateBody {
            cmd: Some(startup.command().into()),
            stop_timeout: i64::try_from((Shutdown { .. }).finishes_within.as_secs()).ok(),
            host_config: Some(HostConfig {
                mounts: Some(vec![Mount { typ: Some(MountType::VOLUME), source: Some(state_volume(&self.name)), target: Some(DIRECTORY.to_owned()), ..Mount::default() }]),
                port_bindings: Some(publish(exposure.ports(&open))),
                ..HostConfig::default()
            }),
            networking_config: Some(NetworkingConfig { endpoints_config: Some(networks) }),
            ..ContainerCreateBody::default()
        };
        let probe = Probe { check: Some(Check::Command(startup.healthcheck())), within: LOADS_WITHIN, .. };
        let service = Self::service(&self.frontend.project, &Component::Ingress, &self.name, ServiceEngine::Traefik, probe, body);
        ContainerSpec { keeps_predecessor: true, allow_extra_networks: self.shared().is_some(), ..service }
    }

    pub(super) fn service(project: &Project, component: &Component, name: &str, engine: ServiceEngine, probe: Probe, body: ContainerCreateBody) -> ContainerSpec {
        let labels = Some(HashMap::from([component.label(), (NAMESPACE.key(Label::Manager), "ingress".to_owned())]));
        let image = engine.image();
        let service = ContainerSpec::service(project, name, PinnedImage::new(&image.reference, image.digest.clone()), &[], ContainerCreateBody { labels, ..body });
        ContainerSpec { name: name.to_owned(), probe, ..service }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CERTIFICATES]

pub(crate) async fn account(docker: &ProjectClient, entrance: &Project) -> Result<Option<SecretSlice<u8>>, DeploymentError> {
    let Some(proxy) = installed(&frontend(docker, entrance)).await? else { return Ok(None) };
    Ok(serving(docker, proxy.id).account().await?)
}

// --- [PROXIES]

fn frontend<'docker>(docker: &'docker ProjectClient, entrance: &Project) -> Cow<'docker, ProjectClient> {
    if entrance.name == docker.project.name { Cow::Borrowed(docker) } else { Cow::Owned(docker.project(entrance, docker.concurrency)) }
}

fn bridges<'container>(container: &'container containers::Container, frontend: &Project) -> BTreeSet<&'container str> {
    let own = [frontend.network().name, edge_network(frontend)];
    container.inspection.network_settings.iter().flat_map(|settings| &settings.networks).flat_map(HashMap::keys).filter(|name| !own.contains(name)).map(String::as_str).collect()
}

async fn installed(frontend: &ProjectClient) -> Result<Option<containers::Container>, DeploymentError> {
    let name = proxy_name(&frontend.project);
    let container = frontend.container(&name).await?;
    let is_own = |container: &containers::Container| frontend.project.owns(container.labels()) && Component::read(container.labels()) == Some(Component::Ingress);
    let is_confirmed = container.as_ref().is_none_or(is_own);
    is_confirmed.then_some(container).ok_or_else(|| DeploymentError::refused(name, "the native ingress identity could not be confirmed"))
}

fn owns_state(frontend: &Project, volume: &Volume, name: &str) -> bool { frontend.owns_volume(volume, None) && labelled(Some(&volume.labels), Label::Name) == Some(name) }

pub(super) async fn close(operator: &Operator<'_>, docker: &ProjectClient, machine: &Id<{ Kind::Machine }>, names: &BTreeSet<SubjectName>, within: Duration) -> Result<(), DeploymentError> {
    let frontend = frontend(docker, &operator.entrance());
    let (name, network) = (proxy_name(&frontend.project), docker.project.network().name);
    let shared = match &frontend {
        Cow::Owned(previews) => installed(previews).await?,
        Cow::Borrowed(_) => None,
    };
    let serving_others = shared.filter(|proxy| bridges(proxy, &frontend.project).iter().any(|bridge| *bridge != network));
    if serving_others.as_ref().is_some_and(|proxy| !proxy.is_running()) {
        docker.restart(&name).await?;
    }
    let started = Instant::now();
    let left = || within.saturating_sub(started.elapsed());
    edge::end_connectors(docker, |_, _| true, left()).await?;
    detach(operator, docker).await?;
    match serving_others {
        Some(proxy) if bridges(&proxy, &frontend.project).contains(network.as_str()) => {
            answered(docker, &proxy, &network, left()).await?;
            leave(docker, &network, &proxy.id).await?;
            Ok(serving(docker, proxy.id).forget_certificates(names, LOADS_WITHIN).await?)
        }
        Some(_) => Ok(()),
        None => {
            finish(docker, &name, left(), async || false).await?;
            remove(docker).await?;
            if let Cow::Owned(previews) = &frontend {
                remove(previews).await?;
                previews.remove_owned_network(&previews.project.network().name).await?;
            }
            frontend.remove_owned_network(&edge_network(&frontend.project)).await?;
            remove_state(&frontend, machine, &name).await
        }
    }
}

pub(crate) async fn detach(operator: &Operator<'_>, docker: &ProjectClient) -> Result<(), DeploymentError> {
    let Some(proxy) = running_proxy(docker, &operator.entrance()).await? else { return Ok(()) };
    let (loaded, nothing) = (proxy.answering(LOADS_WITHIN).await?, Routes::default());
    let own = loaded.files().filter(|file| is_own(operator.preview(), file));
    proxy.install(own.map(|file| (file, &nothing)), LOADS_WITHIN).await?;
    Ok(CertificateFiles::new(operator.preview(), iter::empty(), None).install(&proxy, true).await?)
}

pub(crate) async fn finish(docker: &Docker, container: &str, within: Duration, is_idle: impl AsyncFn() -> bool) -> Result<(), DeploymentError> {
    let has_ended = async || Ok::<_, DeploymentError>(!docker.container(container).await?.is_some_and(|container| container.is_active()) || is_idle().await);
    match docker.api().kill_container(container, Some(KillContainerOptions { signal: Signal::Term.to_string() })).await {
        Err(Error::DockerResponseServerError { status_code: 404 | 409, .. }) => return Ok(()),
        asked => asked?,
    }
    until(within, has_ended).await?;
    Ok(docker.kill(container).await?)
}

async fn answered(docker: &ProjectClient, proxy: &containers::Container, network: &str, within: Duration) -> Result<(), DeploymentError> {
    let ranges = proxy.subnets().filter(|range| proxy.addresses(network).any(|address| range.contains(&address))).collect::<Vec<_>>();
    let is_quiet = async || Ok::<_, DeploymentError>(!docker.tcp_peers(&proxy.id).await?.iter().any(|peer| ranges.iter().any(|range| range.contains(&peer.ip()))));
    until(within, is_quiet).await
}

async fn until(within: Duration, is_over: impl AsyncFn() -> Result<bool, DeploymentError>) -> Result<(), DeploymentError> {
    const PAUSE: Duration = Duration::from_secs(1);
    let waiting = async {
        loop {
            sleep(PAUSE).await;
            if is_over().await? {
                break Ok(());
            }
        }
    };
    timeout(within, waiting).await.unwrap_or(Ok(()))
}

async fn leave(docker: &Docker, network: &str, proxy: &str) -> Result<(), DeploymentError> {
    Ok(docker.api().disconnect_network(network, NetworkDisconnectRequest { container: proxy.to_owned(), force: None }).await?)
}

pub(super) async fn members(docker: &ProjectClient, is_member: impl Fn(&Component, &str) -> bool) -> Result<Vec<String>, DeploymentError> {
    let identified = docker.summaries().await?.into_iter().filter_map(|container| Some((Component::read(container.labels.as_ref())?, container.id?)));
    Ok(identified.filter(|(component, id)| is_member(component, id)).map(|(_, id)| id).collect())
}

async fn remove(docker: &ProjectClient) -> Result<(), DeploymentError> {
    let proxies = members(docker, |component, _| *component == Component::Ingress).await?;
    Ok(docker.remove_owned(proxies.iter().map(String::as_str)).await?)
}

async fn remove_state(docker: &ProjectClient, machine: &Id<{ Kind::Machine }>, proxy: &str) -> Result<(), DeploymentError> {
    let name = state_volume(proxy);
    let Some(volume) = docker.volume(&name).await? else { return Ok(()) };
    owns_state(&docker.project, &volume, proxy).ok_or_else(|| refused(&machine.into(), format!("the proxy does not own volume {name}")))?;
    Ok(docker.remove_volume(&name).await?)
}

fn state_volume(proxy: &str) -> String { format!("{proxy}.state") }

pub(crate) fn edge_network(frontend: &Project) -> String { frontend.container_name("ingress.edge") }

pub(super) fn proxy_name(project: &Project) -> String { format!("{RESOURCE_PREFIX}{project}.ingress.proxy") }

pub(crate) async fn running_proxy(docker: &ProjectClient, entrance: &Project) -> Result<Option<Proxy<Container>>, DeploymentError> {
    Ok(installed(&frontend(docker, entrance)).await?.filter(containers::Container::is_active).map(|proxy| serving(docker, proxy.id)))
}

pub(crate) async fn live_endpoints(docker: &ProjectClient, entrance: &Project) -> Result<BTreeSet<Endpoint>, DeploymentError> {
    let proxy = running_proxy(docker, entrance).await?;
    Ok(OptionFuture::from(proxy.as_ref().map(Proxy::loaded)).await.transpose()?.map_or_default(|loaded| loaded.endpoints()))
}

fn serving(docker: &ProjectClient, id: String) -> Proxy<Container> { Proxy { host: Container { docker: docker.clone(), id }, directory: DIRECTORY.to_owned(), .. } }
