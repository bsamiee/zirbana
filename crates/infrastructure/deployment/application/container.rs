use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::slice;
use core::time::Duration;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use bollard::models::{ContainerCreateBody, ContainerSummary, DeviceRequest, EndpointSettings, HostConfig, Mount, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Ready, Trigger};
use zirbana::container::Container;
use zirbana::environment::Environment;
use zirbana::errors::Site;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_docker::containers::exec::Limits;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Probe, Returned};
use zirbana_docker::containers::supervision::{self, Dispatch};
use zirbana_docker::containers::{self, Provenance, Revision, State, names};
use zirbana_docker::ports::{lasting, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Policy};
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Label, Project};
use zirbana_placement::resources::Run;
use zirbana_provisioning::outputs::Outputs;
use zirbana_reverse_proxy::traefik::Protocol;
use zirbana_service_manager::supervision::{Logs, Stop};
use zirbana_telemetry::ServiceIdentity;

use super::application;
use super::configuration::{Configuration, Origin};
use super::runtime::{Launch, Outcome, Output, Presence, Progress, Resumed, Started, Unprepared, Version};
use crate::containers::{Program, limits, specification, volumes};
use crate::host::boxed;
use crate::host::ownership::{Component, NAMESPACE, WorkloadLabel, has_same_owner, labelled, network_alias};
use crate::host::paths::RESOURCE_PREFIX;
use crate::machines::supervisor;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::Backend;
use crate::observation::{self, RESOURCE_ATTRIBUTES, workload};
use crate::state::release::Replica;
use crate::state::replicas::{Copies, Member, Service, after};
use crate::state::work::registration::Registration;
use crate::state::work::workloads::{Command, Containers, Exit, Process, ProcessOutputs};
use crate::state::work::{Infrastructure, Resource};
use crate::state::{Claim, Snapshot};
use crate::{DeploymentError, FailureClass};

// --- [VALUES] --------------------------------------------------------------------------

const FIRST: NonZero<usize> = NonZero::<usize>::MIN;
const PATIENCE: Duration = Duration::from_secs(5);
const MIN_READY: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct DockerRuntime<'run> {
    pub docker: Docker,
    pub daemon: &'run Daemon,
    pub project: &'run Project,
    pub observed: &'run Observation,
    pub policy: &'run Policy,
    pub claim: &'run Claim,
    pub environment: Option<&'run Environment>,
    pub machine: Option<&'run Id<{ Kind::Machine }>>,
    pub devices: Option<&'run BTreeMap<(ProcessReference, NonZero<usize>), DeviceRequest>>,
    pub addresses: BTreeSet<IpAddr>,
    pub declared: BTreeSet<String>,
    pub restart: RestartPolicyNameEnum,
    pub bound: NonZero<usize>,
}

impl DockerRuntime<'_> {
    pub(super) async fn start(&self, version: &Version<'_>, copies: usize) -> Result<Started, DeploymentError> {
        let specs = match version.release() {
            None => self.specifications(version, &[None]).await?,
            Some(_) => self.selected(version, copies).await?,
        };
        let starting = specs.into_iter().map(async |(number, spec)| Box::pin(self.launch(version, number, spec)).await);
        let (ready, failed) = join_all(starting).await.into_iter().partition_result();
        Ok(Started { ready, failed })
    }

    pub(super) async fn prepare(&self, version: &Version<'_>) -> Result<String, DeploymentError> {
        let spec = self.specification(version, None, &BTreeMap::new(), Vec::new())?;
        let name = format!("{}.{}", spec.name, Uuid::new_v4().simple());
        let spec = ContainerSpec { identity: name.clone(), name, ..spec };
        Ok(self.docker.create(&spec).await?)
    }
}

struct Planned<'run> {
    plan: Plan,
    spec: ContainerSpec,
    standing: Option<&'run containers::Container>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SPECIFICATIONS]

impl DockerRuntime<'_> {
    async fn selected(&self, version: &Version<'_>, copies: usize) -> Result<Vec<(Option<NonZero<usize>>, ContainerSpec)>, DeploymentError> {
        let present = self.specifications(version, &self.numbers(version)).await?.into_iter().map(|(number, spec)| Ok(self.plan(spec.clone())?.standing.map(|_| (number, spec))));
        let reused = present.filter_map(Result::transpose).collect::<Result<Vec<_>, DeploymentError>>()?;
        let is_free = |number: &Option<NonZero<usize>>| reused.iter().all(|(taken, _)| taken != number);
        let free = (1..).filter_map(NonZero::new).map(Some).filter(is_free).take(copies.saturating_sub(reused.len())).collect::<Vec<_>>();
        let new = self.specifications(version, &free).await?;
        Ok(reused.into_iter().take(copies).chain(new).collect())
    }

    fn numbers(&self, version: &Version<'_>) -> Vec<Option<NonZero<usize>>> {
        let held = self.observed.containers.iter().filter(|held| self.owns(held.labels()) && is_part(held.labels(), version.app));
        let copies = held.filter_map(|held| match Component::read(held.labels())? {
            Component::Process { process, replica: Some(number) } if process.process == *version.name => Some((number, held.is_running())),
            Component::Process { .. } | Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_) => None,
        });
        copies.sorted_by_key(|(number, is_running)| (!is_running, *number)).map(|(number, _)| Some(number)).unique().collect()
    }

    async fn specifications(&self, version: &Version<'_>, numbers: &[Option<NonZero<usize>>]) -> Result<Vec<(Option<NonZero<usize>>, ContainerSpec)>, DeploymentError> {
        let mut retained = self.retained(version, numbers).await?;
        let specified = numbers.iter().map(|&number| {
            let spec = self.specification(version, number, &BTreeMap::new(), retained.remove(&number).unwrap_or_default())?;
            Ok((number, ContainerSpec { replaces: self.holder(&spec, version.app).filter(|_| number.is_none()), ..spec }))
        });
        specified.collect()
    }

    async fn retained(&self, version: &Version<'_>, numbers: &[Option<NonZero<usize>>]) -> Result<BTreeMap<Option<NonZero<usize>>, Vec<Mount>>, DeploymentError> {
        let paths = volume_paths(version).cloned().collect::<Vec<_>>();
        let (Some(target), [_, ..]) = (self.target(), paths.as_slice()) else { return Ok(BTreeMap::new()) };
        let owner = Address::from(&version.reference());
        let mounting = self.claim.update(|next| {
            let mounted = numbers.iter().map(|&number| {
                let replica = Replica { owner: owner.clone(), target: Some(target.clone()), number };
                (number, next.volumes.mount(self.project, &replica, paths.iter().cloned()))
            });
            Ok::<_, DeploymentError>(mounted.collect())
        });
        mounting.await
    }

    fn specification(&self, version: &Version<'_>, number: Option<NonZero<usize>>, ports: &BTreeMap<NonZero<u16>, NonZero<u16>>, retained: Vec<Mount>) -> Result<ContainerSpec, DeploymentError> {
        let Version { app, name: process, process: declared, image, configuration, published, routes } = *version;
        let Configuration { variables, files, site, origin, networks, hosts, .. } = configuration;
        let (project, reference) = (self.project, version.reference());
        let run = Run::of(app, reference.clone(), declared);
        let (port, is_task) = (run.port, run.trigger.is_task());
        let identity = process_name(project, app.id.name(), process, number);
        let name = number.zip(version.release()).map_or_else(|| identity.clone(), |(number, release)| self.copy_name(app.id.name(), process, release, number));
        let component = Component::Process { process: reference.clone(), replica: number };

        let device = declared.gpus.map(|count| match self.devices {
            None => Ok(gpu_request(count)),
            Some(assigned) => assigned
                .get(&(reference.clone(), number.unwrap_or(FIRST)))
                .cloned()
                .ok_or_else(|| DeploymentError::Unsupported { target: app.id.name().clone(), reason: format!("{reference} has no native GPU assignment") }),
        });
        let assigned = port.and_then(|port| ports.get(&port).copied());
        let fixed = assigned.or_else(|| published.filter(|_| number.is_none_or(|number| number == FIRST)));
        let host = HostConfig {
            restart_policy: Some(RestartPolicy { name: Some(if is_task { RestartPolicyNameEnum::NO } else { self.restart }), ..RestartPolicy::default() }),
            device_requests: device.transpose()?.map(|device| vec![device]),
            ..HostConfig::default()
        };

        let place = ServiceIdentity { host: self.machine.map(|machine| machine.name().to_string()), ..observation::origin(project, self.environment) };
        let (session, revision) = match origin {
            Origin::Checkout => (None, None),
            Origin::Session { id, revision } => (Some(id.to_string()), revision.clone()),
            Origin::Release(id) => (None, Some(id.to_string())),
        };
        let lasting = workload(&place, Some(&component), Some(&identity), None);
        let created = workload(&ServiceIdentity { session, ..place }, Some(&component), Some(&name), revision.as_deref());
        let copy = number.zip(version.release()).filter(|_| !is_task && !variables.contains_key("ZIRBANA_REPLICA")).map(|_| ("ZIRBANA_REPLICA", name.clone()));
        let own = version.identity(version.release()).chain(copy).map(|(variable, value)| (variable.to_owned(), value)).collect::<BTreeMap<_, _>>();
        let unset = own.keys().map(|variable| format!("{variable}=")).collect::<Vec<_>>();
        let provenance = Provenance {
            labels: revision.into_iter().map(|revision| (NAMESPACE.key(WorkloadLabel::Release), revision)).collect(),
            variables: version.instrumentation(&created).filter(|(variable, _)| variable == RESOURCE_ATTRIBUTES).chain(own).collect(),
        };

        let base = ContainerCreateBody {
            entrypoint: run.command(&app.source)?.map(|words| words.iter().cloned().collect()),
            labels: Some(HashMap::from([(NAMESPACE.key(Label::Manager), "application".to_owned())])),
            env: Some(
                version.defaults().map(|(variable, value)| format!("{variable}={value}")).chain(version.instrumentation(&lasting).map(|(key, value)| format!("{key}={value}"))).chain(unset).collect(),
            ),
            host_config: Some(limits(host, declared.memory, declared.cpus, &Site::from(&reference))?),
            ..ContainerCreateBody::default()
        };
        let content = site.iter().map(|bytes| Upload { path: Version::SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. });
        let program = Program {
            mounts: volumes::mounts(project, &self.claim.state().volumes, &declared.mounts).into_iter().chain(retained).collect(),
            variables,
            uploads: content.chain(files.iter().map(Upload::from)).collect(),
            addresses: iter::once((Ipv4Addr::LOCALHOST.into(), fixed)).chain(self.addresses.iter().map(|address| (*address, assigned))).collect(),
            routes: routes.to_vec(),
            hosts,
        };
        let container = Container { id: Id::try_from(process.clone())?, image: (), keep: run.keep, port, mounts: declared.mounts.clone(), logs: Logs::default(), on: (), .. };
        let mut spec = specification(project, &component, &container, program, base, self.daemon.gateway, &image.reference)?;
        let endpoint = EndpointSettings { aliases: (!is_task).then(|| vec![network_alias(project, reference.hostname())]), ..EndpointSettings::default() };
        spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(project.network().name, endpoint)])) });
        let (keeps_predecessor, drain) = (!is_task && number.is_none(), if is_task { Duration::ZERO } else { spec.drain });
        let min_ready = version.release().filter(|_| !is_task).map_or(Duration::ZERO, |_| MIN_READY);
        let probe = Probe { min_ready, ..spec.probe };
        let spec = ContainerSpec { identity, name, revision: image.revision.as_ref().map(|locked| locked.revision.clone()), keeps_predecessor, drain, provenance, probe, ..spec };
        Ok(spec.sharing(networks.iter().cloned()))
    }

    fn holder(&self, spec: &ContainerSpec, app: &App) -> Option<String> {
        let fixed = requested(spec.body.host_config.as_ref()).filter_map(|published| published.port).collect::<BTreeSet<_>>();
        let volumes = spec.volumes().collect::<BTreeSet<_>>();
        let stores = |held: &ContainerSummary| held.mounts.iter().flatten().filter_map(|mount| mount.name.as_deref()).any(|volume| volumes.contains(volume));
        let publishes = |held: &ContainerSummary| held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port));
        let holders = self.undeclared(|running| app.names().any(|name| name == running)).filter(|held| stores(held) || publishes(held));
        names(holders.find_or_first(|held| stores(held))?).next().map(str::to_owned)
    }

    pub(crate) fn deferred(&self, version: &Version<'_>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let schedule = match &version.process.run {
            Trigger::Schedule(schedule) => Some(schedule.clone()),
            Trigger::Manual | Trigger::Continuous | Trigger::Release | Trigger::Seed(_) => None,
        };
        let spec = self.specification(version, None, &BTreeMap::new(), Vec::new())?;
        let created = |entry: &String| {
            let recorded = entry.split_once('=').and_then(|(name, _)| spec.provenance.variables.get_key_value(name));
            recorded.map_or_else(|| entry.clone(), |(name, value)| format!("{name}={value}"))
        };
        let body = ContainerCreateBody { env: spec.body.env.as_ref().map(|env| env.iter().map(created).collect()), ..spec.body.0.clone() }.into();
        let state = self.claim.state();
        let former = state.secrets::<Process>(&Address::from(&version.reference())).and_then(|command| command.registration.as_ref());
        let registration = Registration::container(self.target(), schedule, version.process.timeout, ContainerSpec { body, ..spec });
        let registered = registration.registered;
        Ok(Process::complete(ProcessOutputs::Copies(Containers::default()), Command { registration: Some(registration.activated(former, registered)) }))
    }
}

// --- [LIFECYCLE]

impl DockerRuntime<'_> {
    fn target(&self) -> Option<ComputeTarget> { self.machine.cloned().map(ComputeTarget::Machine) }

    fn owns(&self, held: Option<&HashMap<String, String>>) -> bool { self.project.owns(held) && has_same_owner(held, Some(&self.project.labels())) }

    async fn present(&self, id: &str) -> Result<Option<containers::Container>, DeploymentError> {
        let held = match self.docker.container(id).await? {
            None => self.docker.renewed(self.project, id).await?,
            held => held,
        };
        Ok(held.filter(|held| self.owns(held.labels())))
    }

    async fn held(&self, id: &str) -> Result<containers::Container, DeploymentError> { Ok(self.present(id).await?.ok_or_else(|| missing(id))?) }

    async fn current(&self, id: &str) -> Result<String, DeploymentError> { Ok(self.present(id).await?.map_or_else(|| id.to_owned(), |held| held.id)) }

    async fn each<'held>(&self, ids: impl IntoIterator<Item = &'held str>, change: impl AsyncFn(&str) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let changing = stream::iter(ids).map(async |id| change(id).await);
        DeploymentError::all(changing.buffer_unordered(self.bound.get()).filter_map(async |result| result.err()).collect::<Vec<_>>().await)
    }

    pub(super) async fn stop(&self, id: &str) -> Result<(), DeploymentError> {
        let Some(held) = self.present(id).await? else { return Ok(()) };
        Ok(self.docker.drain_and_stop(self.project, &held.id, held.stop_timeout().unwrap_or(<Stop>::GRACE)).await?)
    }

    async fn launch_again(&self, id: &str, patience: Duration) -> Result<Returned, DeploymentError> {
        let policy = RestartPolicy { name: Some(self.restart), ..RestartPolicy::default() };
        let held = self.held(id).await?;
        Ok(boxed(|| self.docker.start_again(self.project, &held.id, Some(&policy), patience)).await?)
    }

    pub(super) async fn resume(&self, id: &str, until: Option<Timestamp>) -> Result<Resumed, DeploymentError> {
        let held = self.held(id).await?;
        if until.is_some() && held.started.is_some() && !held.is_active() {
            self.docker.wait_ready_as_recorded(self.project, &held).await?;
        }
        let Returned { container, refusal } = self.launch_again(&held.id, PATIENCE).await?;
        match refusal {
            Some(reason) if until.is_some_and(|until| Timestamp::now() >= until) => Err(DockerError::NotReady { name: held.name, reason }.into()),
            refusal => {
                let ports = container.served().filter_map(|published| Some((published.container.number, published.port?))).collect();
                Ok(Resumed { id: container.id, ports, is_ready: refusal.is_none() })
            }
        }
    }

    pub(super) async fn discard(&self, container: &str) -> Result<(), DeploymentError> { Ok(self.docker.stop_and_remove(&self.current(container).await?).await?) }

    fn plan(&self, spec: ContainerSpec) -> Result<Planned<'_>, DeploymentError> {
        let planned = |spec: ContainerSpec, standing| Ok::<_, DeploymentError>(Planned { plan: Plan::new(slice::from_ref(&spec), &[], self.observed, self.policy)?, spec, standing });
        let is_unchanged = |planned: &Planned<'_>| !planned.plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        let is_present = |held: &&containers::Container| {
            let is_named = spec.name != spec.identity || held.name == spec.name;
            is_named && labelled(held.labels(), Label::Name) == Some(&spec.identity) && self.owns(held.labels())
        };
        let present = self.observed.containers.iter().filter(is_present);
        let reusing = present.sorted_by_key(|held| !held.is_running()).map(|held| planned(ContainerSpec { name: held.name.clone(), ..spec.clone() }, Some(held)));
        let reused = reusing.filter_ok(is_unchanged).next().transpose()?;
        reused.map_or_else(|| planned(spec, None), Ok)
    }

    async fn launch(&self, version: &Version<'_>, number: Option<NonZero<usize>>, mut spec: ContainerSpec) -> Result<Launch, DeploymentError> {
        let Self { docker, project, claim, .. } = self;
        spec.provenance.labels.insert(NAMESPACE.key(WorkloadLabel::Claim), claim.id().to_string());
        let revision = match (&version.process.develop, spec.revision.take()) {
            (Some(_), Some(revision)) => Some(self.updating(&spec.name, revision).await?),
            (Some(_) | None, revision) => revision,
        };
        let Planned { spec, plan, standing } = self.plan(ContainerSpec { revision, ..spec })?;
        let name = spec.name.as_str();
        let applied = Box::pin(docker.apply_plan(plan, self.bound)).await?;
        let id = applied.get(&zirbana_docker::Resource::Container(name.to_owned())).cloned().ok_or_else(|| missing(name))?;
        let port = version.app.serving_port(version.process);
        let endpoint = match OptionFuture::from(port.map(|target| self.endpoint(&id, target, standing))).await.transpose() {
            Err(failure) if standing.is_none() => DeploymentError::cleaned(Err(failure), docker.withdraw(project, &id).await.map_err(DeploymentError::from)),
            located => located,
        }?;
        let release = match standing {
            Some(held) => labelled(held.labels(), WorkloadLabel::Release).and_then(|release| release.parse().ok()),
            None => version.release(),
        };
        Ok(Launch { reference: version.reference(), target: self.target(), replica: number, copies: NonZero::<usize>::MIN, id, release, port, image: spec.image.digest, endpoint })
    }

    async fn updating(&self, name: &str, revision: Revision) -> Result<Revision, DeploymentError> {
        let current = self.observed.revision(name).filter(|current| **current != revision.digest);
        let comparing = current.map(async |current| Ok::<_, DeploymentError>(revision.since(current).await?.map(|files| (current.clone(), files))));
        let update = OptionFuture::from(comparing).await.transpose()?.flatten();
        Ok(Revision { update, ..revision })
    }

    async fn endpoint(&self, id: &str, target: NonZero<u16>, standing: Option<&containers::Container>) -> Result<SocketAddr, DeploymentError> {
        let actual = match standing.filter(|held| held.is_running()) {
            Some(held) => Cow::Borrowed(held),
            None => Cow::Owned(self.held(id).await?),
        };
        Ok(actual.endpoint(target, IpAddr::is_loopback).ok_or_else(|| missing(id))?)
    }

    // --- [COPIES]

    pub(super) async fn reserve(&self, version: &Version<'_>, copies: usize) -> Result<(), DeploymentError> {
        self.retained(version, &(1..=copies).map(NonZero::new).collect::<Vec<_>>()).await.map(drop)
    }

    pub(super) fn members(
        &self,
        (on, occupied): (&ComputeTarget, &BTreeSet<NonZero<u16>>),
        run: &Run<()>,
        (release, fits): (Uuid, &BTreeSet<Uuid>),
        copies: usize,
        state: &Snapshot,
    ) -> BTreeMap<String, Member> {
        let Run { process, port, published, .. } = run;
        let is_here = |member: &&Member| member.on == *on;
        let own = state.replicas.get(&Address::from(process)).into_iter().flat_map(|replicas| replicas.members.values()).filter(is_here);
        let taken = own.filter(|member| member.service != Service::Stopped || member.release == release).filter_map(|member| member.copies.number()).collect::<BTreeSet<_>>();
        let recorded = state.replicas.values().flat_map(|replicas| replicas.members.values()).filter(is_here).flat_map(|member| member.ports.values().copied());
        let occupied = occupied.iter().copied().chain(recorded).chain(state.services.ports(self.machine.map(Id::name)).into_values());
        let mut candidates = lasting(&occupied.collect());
        let since = Timestamp::now();
        let until = after(since, run.keep.starts_within());
        let members = (1..).filter_map(NonZero::new).filter(|number| !taken.contains(number)).take(copies).map(|number| {
            let fixed = published.filter(|_| number == FIRST);
            let ports = port.and_then(|port| Some((port, fixed.or_else(|| candidates.next())?))).into_iter().collect();
            let member = Member {
                release,
                settings: release,
                fits: fits.clone(),
                on: on.clone(),
                since,
                copies: Copies::Numbered(number),
                drain: run.keep.drains_within(),
                id: None,
                ports,
                paths: BTreeMap::new(),
                credentials: BTreeSet::new(),
                volumes: BTreeMap::new(),
                addresses: None,
                retry: None,
                service: Service::Starting { until },
            };
            (self.copy_name(process.app.name(), &process.process, release, number), member)
        });
        members.collect()
    }

    fn copy_name(&self, app: &Name, process: &Name, release: Uuid, number: NonZero<usize>) -> String {
        let on = self.machine.iter().format_with("", |machine, out| out(&format_args!("{}.", machine.name())));
        format!("{RESOURCE_PREFIX}{}.app.{app}.{process}.{on}{}.{number}", self.project, release.simple())
    }

    fn copy(&self, version: &Version<'_>, name: &str, member: &Member) -> Result<ContainerSpec, DeploymentError> {
        let (number, owner, state) = (member.copies.number(), Address::from(&version.reference()), self.claim.state());
        let replica = Replica { owner: owner.clone(), target: Some(member.on.clone()), number };
        let unprepared = || DeploymentError::foreign(FailureClass::Refused, Unprepared { on: member.on.clone(), missing: owner.clone() });
        let retained = volume_paths(version).map(|path| state.volumes.mounted(&replica, path).ok_or_else(unprepared)).collect::<Result<_, _>>()?;
        Ok(ContainerSpec { name: name.to_owned(), ..self.specification(version, number, &member.ports, retained)? })
    }

    pub(super) async fn find(&self, container: &str) -> Result<Option<Presence>, DeploymentError> {
        Ok(self.present(container).await?.map(|held| Presence { is_active: held.is_active(), started: held.started, id: held.id }))
    }

    pub(super) async fn run(&self, version: &Version<'_>, name: &str, member: &Member) -> Result<Resumed, DeploymentError> {
        let mut spec = self.copy(version, name, member)?;
        spec.body.host_config.get_or_insert_default().restart_policy = Some(RestartPolicy { name: Some(RestartPolicyNameEnum::NO), ..RestartPolicy::default() });
        let id = boxed(|| self.docker.create(&spec)).await?;
        self.resume(&id, None).await
    }

    pub(super) async fn adopt(&self, version: &Version<'_>, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError> {
        let mut spec = self.copy(version, name, member)?;
        supervisor::keep_probe_of_route(&mut spec, self.observed.containers.iter().find(|held| held.name == name).and_then(containers::Container::labels));
        let plan = Plan::new(slice::from_ref(&spec), &[], self.observed, &Policy { keeps_undeclared: true, admits_foreign_endpoints: true, .. })?;
        let fits = !plan.steps.iter().any(|step| matches!(step.change, Change::Install(_)));
        let applying = (fits && applies).then(|| Box::pin(self.docker.apply_plan(plan, self.bound)));
        OptionFuture::from(applying).await.transpose()?;
        Ok(fits)
    }

    pub(super) async fn backend(
        &self,
        container: &str,
        (on, port, protocol): (&ComputeTarget, NonZero<u16>, Protocol),
        places: &BTreeSet<ComputeTarget>,
        connectivity: &Connectivity<'_>,
    ) -> Result<Backend, DeploymentError> {
        let held = self.held(container).await?;
        let machine = on.try_as_machine_ref().filter(|_| held.is_running()).ok_or_else(|| missing(container))?;
        Backend::located(&held, machine, (port, protocol), places, connectivity)
    }

    // --- [APPS]

    fn runs(&self, held: &ContainerSummary, is_included: impl Fn(&Name) -> bool) -> bool {
        application(held).is_some_and(|app| is_included(&app)) && self.project.runs_currently(held) && self.owns(held.labels.as_ref())
    }

    fn undeclared(&self, is_included: impl Fn(&Name) -> bool) -> impl Iterator<Item = &ContainerSummary> {
        self.observed.listed.iter().filter(move |held| self.runs(held, &is_included) && !names(held).any(|name| self.declared.contains(name)))
    }

    pub(crate) async fn clear(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        self.each(self.undeclared(is_leaving).filter_map(|held| held.id.as_deref()), async |id| Ok(self.docker.stop_and_remove(id).await?)).await
    }
}

// --- [ATTEMPTS]

pub(super) async fn supervise(docker: &Docker, attempt: &str, limit: Option<Duration>, before_start: impl AsyncFnOnce() -> Result<Dispatch, DeploymentError>) -> Result<Outcome, DeploymentError> {
    let docker = docker.clone().with_request_timeout(Ready::within().into());
    Ok(match docker.supervise(attempt, limit, NonZero::<usize>::MIN, before_start).await? {
        supervision::Outcome::Exited { exit, timed_out, .. } => Outcome::Exited { exit: exit.into(), timed_out },
        supervision::Outcome::Refused { reason } => Outcome::Refused { reason },
        supervision::Outcome::Retired => Outcome::Retired,
        supervision::Outcome::Missing => Outcome::Missing,
    })
}

pub(super) async fn progress(docker: &Docker, attempt: &str) -> Result<Progress, DeploymentError> {
    Ok(docker.container(attempt).await?.map_or(Progress::Missing, |container| match container.state {
        State::Created | State::Refused(_) => Progress::Waiting,
        State::Running | State::Paused | State::Restarting(_) => Progress::Running,
        State::Exited(exit) | State::Removing(exit) | State::Dead(exit) => Progress::Exited(exit.into()),
    }))
}

pub(super) async fn output(docker: &Docker, attempt: &str, lines: usize) -> Result<Option<Output>, DeploymentError> {
    let Some(held) = docker.container(attempt).await? else { return Ok(None) };
    let limits = Limits { within: Duration::from(Ready::within()) / 16, bytes: lines << 10, .. };
    let text = docker.tail_logs(attempt, lines, limits).await?;
    Ok(Some(Output { name: held.name, text }))
}

impl From<containers::Exit> for Exit {
    fn from(containers::Exit { status, cause }: containers::Exit) -> Self { Self { status, cause: cause.map(|cause| cause.to_string()) } }
}

fn is_part(labels: Option<&HashMap<String, String>>, app: &App) -> bool {
    match Component::read(labels) {
        Some(Component::Process { process, .. }) => app.names().any(|name| name == process.app.name()),
        Some(Component::Container(_) | Component::Service { .. } | Component::Ingress | Component::Tunnel(_)) | None => false,
    }
}

fn missing(subject: &str) -> DockerError { DockerError::Missing { subject: subject.to_owned() } }

// --- [NAMES]

pub(crate) fn listening(port: NonZero<u16>) -> (&'static str, String) { ("PORT", port.to_string()) }

pub(crate) fn process_name(project: &Project, app: &Name, process: &Name, replica: Option<NonZero<usize>>) -> String {
    match replica {
        Some(replica) => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}.{replica}"),
        None => format!("{RESOURCE_PREFIX}{project}.app.{app}.{process}"),
    }
}

fn volume_paths<'run>(version: &Version<'run>) -> impl Iterator<Item = &'run String> + use<'run> {
    let mounts = &version.process.mounts;
    version.image.config.volumes.iter().flatten().filter(move |path| !mounts.keys().any(|mount| mount.as_ref() == path.as_str()))
}

pub(crate) fn gpu_request(devices: NonZero<u16>) -> DeviceRequest {
    DeviceRequest { count: Some(NonZero::<i64>::from(devices).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }
}
