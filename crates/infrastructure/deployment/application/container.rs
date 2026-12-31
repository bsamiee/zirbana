use core::net::{IpAddr, Ipv4Addr};
use core::{convert, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use async_trait::async_trait;
use bollard::models::{ContainerCreateBody, ContainerSummary, ContainerSummaryStateEnum, DeviceRequest, HostConfig, RestartPolicy, RestartPolicyNameEnum};
use futures::future::LocalBoxFuture;
use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nev;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::{Ready, Trigger};
use zirbana::container::Container;
use zirbana::declaration::Listed;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind};
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::{Probe, Returned};
use zirbana_docker::containers::liveness::Question;
use zirbana_docker::containers::{self, Provenance, names};
use zirbana_docker::ports::{lasting, requested};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Desired, at_once};
use zirbana_docker::{ContainerSpec, Daemon, Docker, DockerError, Label, NotReady, ProjectClient};
use zirbana_placement::resources::Run;
use zirbana_reverse_proxy::traefik::Protocol;
use zirbana_service_manager::runs::{Dispatch, Outcome};
use zirbana_service_manager::supervision::{Logs, Stop};
use zirbana_telemetry::ServiceIdentity;

use super::configuration::Origin;
use super::image::{ReleasedImage, Runnable};
use super::{Attempts, Presence, Resumed, Runtime, Version};
use crate::DeploymentError;
use crate::containers::Program;
use crate::host::ownership::{Component, NAMESPACE, WorkloadLabel, network_alias, process_name};
use crate::host::paths::RESOURCE_PREFIX;
use crate::host::{boxed, each};
use crate::network::connectivity::{self, Connectivity};
use crate::network::ingress::Backend;
use crate::observation::workload;
use crate::state::release::{ReleaseVersion, Replica};
use crate::state::replicas::{Copies, Member, Service};
use crate::state::work::registration::Registration;
use crate::state::work::workloads::Process;
use crate::state::{Claim, Snapshot};

// --- [VALUES] --------------------------------------------------------------------------

const PATIENCE: Duration = Duration::from_secs(5);
const MIN_READY: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct DockerRuntime<'run> {
    pub docker: ProjectClient,
    pub daemon: &'run Daemon,
    pub observed: &'run Observation,
    pub claim: &'run Claim,
    pub origin: ServiceIdentity,
    pub machine: Option<&'run Id<{ Kind::Machine }>> = None,
    pub devices: Option<&'run BTreeMap<String, DeviceRequest>> = None,
    pub addresses: BTreeSet<IpAddr> = BTreeSet::new(),
    pub declared: BTreeSet<String> = BTreeSet::new(),
    pub restart: RestartPolicyNameEnum = RestartPolicyNameEnum::UNLESS_STOPPED,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SPECIFICATIONS]

impl DockerRuntime<'_> {
    fn specification(&self, version: &Version, copy: Option<(&str, &Member)>) -> Result<ContainerSpec, DeploymentError> {
        let Version { app, run, image, is_routed, origin, inputs, site, .. } = version;
        let (project, state) = (&self.docker.project, self.claim.state());
        let (reference, is_task) = (&run.process, run.trigger.is_task());
        let (number, release) = (copy.and_then(|(_, member)| member.copies.number), copy.map(|(_, member)| member.release).or_else(|| version.release()));
        let component = Component::Process { process: reference.clone(), replica: number };
        let identity = process_name(project, reference, number);
        let name = copy.map_or_else(|| identity.clone(), |(name, _)| name.to_owned());

        let device = run.gpus.map(|count| match self.devices {
            None => Ok(DeviceRequest { count: Some(NonZero::<i64>::from(count).get()), capabilities: Some(vec![vec!["gpu".to_owned()]]), ..DeviceRequest::default() }),
            Some(assigned) => assigned.get(&identity).cloned().ok_or_else(|| DeploymentError::refused(app.id.name(), format!("{reference} has no native GPU assignment"))),
        });
        let paths = copy.iter().flat_map(|&(_, member)| version.volume_paths().map(move |path| (member, path)));
        let retained = paths.map(|(member, path)| {
            let replica = Replica { owner: reference.into(), target: Some(member.on.clone()), number };
            state.volumes.mounted(&replica, path).ok_or_else(|| DeploymentError::unsupplied(Address::from(reference).into(), "volumes"))
        });
        let retained = retained.collect::<Result<_, _>>()?;

        let (session, revision) = match origin {
            Origin::Session { id, revision } => (Some(id.to_string()), revision.clone()),
            Origin::Checkout | Origin::Release(_) => (None, release.map(|release| release.to_string())),
        };
        let place = ServiceIdentity { host: self.machine.map(|machine| machine.name().to_string()), ..self.origin.clone() };
        let lasting = version.variables(&workload(&place, Some(&component), Some(&identity), None), None, None);
        let present = version.variables(&workload(&ServiceIdentity { session, ..place }, Some(&component), Some(&name), revision.as_deref()), release, copy.map(|(name, _)| name));
        let env = present.keys().map(|variable| format!("{variable}={}", lasting.get(variable).map_or_default(String::as_str))).collect();
        let provenance = Provenance {
            labels: revision.into_iter().map(|revision| (NAMESPACE.key(WorkloadLabel::Release), revision)).collect(),
            variables: present.into_iter().filter(|(variable, value)| lasting.get(variable) != Some(value)).collect(),
        };

        let host = HostConfig {
            restart_policy: Some(restarting(if is_task { RestartPolicyNameEnum::NO } else { self.restart })),
            device_requests: device.transpose()?.map(|device| vec![device]),
            ..HostConfig::default()
        };
        let body = ContainerCreateBody {
            entrypoint: run.command(&app.source)?.map(|words| words.into_iter().collect()),
            labels: Some(HashMap::from([(NAMESPACE.key(Label::Manager), "application".to_owned())])),
            env: Some(env),
            host_config: Some(host),
            ..ContainerCreateBody::default()
        };
        let content = site.iter().map(|bytes| Upload { path: Version::SITE_FILE.to_owned(), mode: 0o644, bytes: bytes.clone().into(), exclusive: true, .. });
        let assigned = copy.zip(run.port).and_then(|((_, member), port)| member.ports.get(&port).copied());
        let program = Program {
            name,
            component,
            image: &image.reference,
            alias: (!is_task).then(|| network_alias(project, reference.hostname())),
            volumes: &state.volumes,
            retained,
            inputs,
            addresses: iter::once(Ipv4Addr::LOCALHOST.into()).chain(copy.iter().flat_map(|_| self.addresses.iter().copied())).map(|address| (address, assigned)).collect(),
            is_routed: *is_routed,
            body,
        };
        let container = Container {
            id: reference.process.clone().into(),
            image: (),
            keep: run.keep.clone(),
            port: run.port,
            mounts: run.mounts.clone(),
            memory: run.memory,
            cpus: run.cpus,
            logs: Logs::default(),
            on: (),
            ..
        };
        let spec = program.spec(project, self.daemon.gateway, &container)?;
        let uploads = content.chain(spec.uploads).collect();
        let (drain, probe) = (if is_task { Duration::ZERO } else { spec.drain }, Probe { min_ready: copy.map_or(Duration::ZERO, |_| MIN_READY), ..spec.probe });
        let revision = image.revision.as_ref().map(|locked| locked.revision.clone());
        Ok(ContainerSpec { identity, revision, keeps_predecessor: !is_task && copy.is_none(), drain, provenance, probe, uploads, ..spec })
    }

    pub(crate) fn deferred(&self, version: &Version) -> Result<Registration, DeploymentError> {
        let schedule = if let Trigger::Schedule(schedule) = &version.run.trigger { Some(schedule.clone()) } else { None };
        let spec = self.specification(version, None)?;
        let state = self.claim.state();
        let former = state.secrets::<Process>(&Address::from(&version.run.process)).and_then(Option::as_ref);
        Ok(Registration::container(self.target(), schedule, version.run.timeout, spec).continued(former))
    }
}

fn restarting(name: RestartPolicyNameEnum) -> RestartPolicy { RestartPolicy { name: Some(name), ..RestartPolicy::default() } }

// --- [CONTAINERS]

impl DockerRuntime<'_> {
    async fn present(&self, id: &str) -> Result<Option<containers::Container>, DeploymentError> { Ok(self.docker.current(id).await?.filter(|current| self.docker.project.matches(current.labels()))) }

    async fn required(&self, id: &str) -> Result<containers::Container, DeploymentError> { Ok(self.present(id).await?.ok_or_else(|| DockerError::missing(id))?) }

    fn undeclared(&self, is_included: impl Fn(&Name) -> bool) -> impl Iterator<Item = &ContainerSummary> {
        let is_undeclared = move |held: &&ContainerSummary| {
            let runs = Component::read(held.labels.as_ref()).is_some_and(|component| component.app().is_some_and(&is_included));
            runs && self.docker.project.runs_currently(held) && self.docker.project.matches(held.labels.as_ref()) && !names(held).any(|name| self.declared.contains(name))
        };
        self.observed.listed.iter().filter(is_undeclared)
    }

    pub(crate) async fn clear(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let leaving = self.undeclared(is_leaving).filter_map(|held| held.id.as_deref());
        let removed = each(leaving, self.docker.concurrency, async |id| self.docker.stop_and_remove(id).await).await;
        DeploymentError::all(removed.into_iter().filter_map(Result::err).map(DeploymentError::from))
    }

    fn holder(&self, spec: &ContainerSpec, app: &App) -> Option<String> {
        let fixed = requested(spec.body.host_config.as_ref()).filter_map(|published| published.port).collect::<BTreeSet<_>>();
        let volumes = spec.volumes().collect::<BTreeSet<_>>();
        let stores = |held: &ContainerSummary| held.mounts.iter().flatten().filter_map(|mount| mount.name.as_deref()).any(|volume| volumes.contains(volume));
        let publishes = |held: &ContainerSummary| held.ports.iter().flatten().filter_map(|port| NonZero::new(port.public_port?)).any(|port| fixed.contains(&port));
        let holders = self.undeclared(|running| app.names().any(|name| name == running)).filter(|held| stores(held) || publishes(held));
        names(holders.find_or_first(|held| stores(held))?).next().map(str::to_owned)
    }

    pub(crate) async fn start(&self, version: &Version) -> Result<containers::Container, DeploymentError> {
        let Self { docker, observed, claim, .. } = self;
        let mut spec = self.specification(version, None)?;
        spec.replaces = self.holder(&spec, &version.app);
        spec.provenance.labels.insert(NAMESPACE.key(WorkloadLabel::Claim), claim.id().to_string());
        let is_edited = version.app.process(&version.run.process.process).is_some_and(|process| process.develop.is_some());
        if let Some(revision) = spec.revision.as_mut().filter(|_| is_edited)
            && let Some(current) = observed.revision(&spec.name).filter(|current| **current != revision.digest)
        {
            revision.update = revision.since(current).await?.map(|files| (current.clone(), files));
        }

        let plan = docker.plan(&Desired { containers: vec![nev![spec.clone()]], ..launching(observed, BTreeSet::new()) }, observed)?;
        let is_new = plan.installed().next().is_some();
        let applied = Box::pin(docker.apply(plan, at_once)).await.into_result()?;
        let id = applied.get(&zirbana_docker::Resource::Container(spec.name.clone())).ok_or_else(|| DockerError::missing(&spec.name))?;
        match self.required(id).await {
            Err(failure) if is_new => DeploymentError::cleaned(Err(failure), docker.withdraw(id).await.map_err(DeploymentError::from)),
            started => started,
        }
    }
}

// --- [COPIES]

#[async_trait(?Send)]
impl Runtime for DockerRuntime<'_> {
    fn target(&self) -> Option<ComputeTarget> { self.machine.cloned().map(ComputeTarget::Machine) }

    fn attempts(&self) -> &dyn Attempts { &self.docker.docker }

    fn probe(&self) -> connectivity::Probe<'_> { connectivity::Probe::Container(&self.docker) }

    async fn image(&self, release: &ReleaseVersion<'_>) -> Result<Option<Runnable>, DeploymentError> {
        let Some(on) = self.target() else { return Ok(None) };
        let released = ReleasedImage { project: &self.docker.project, contents: release.contents, images: release.images, .. };
        Ok(released.held(&self.docker.docker, &self.daemon.platform, &on).await?.map(|(reference, image)| Runnable::new(reference, image)))
    }

    async fn create(&self, version: &Version, copy: Option<(&str, &Member)>) -> Result<String, DeploymentError> {
        let mut spec = self.specification(version, copy)?;
        if copy.is_none() {
            spec.name = format!("{}.{}", spec.name, Uuid::new_v4().simple());
            spec.identity.clone_from(&spec.name);
        }
        spec.body.host_config.get_or_insert_default().restart_policy = Some(restarting(RestartPolicyNameEnum::NO));
        Ok(boxed(|| self.docker.create(&spec)).await?)
    }

    fn draw(&self, run: &Run<()>, release: Uuid, copies: usize, occupied: &BTreeSet<NonZero<u16>>, state: &Snapshot) -> Vec<(String, Member)> {
        let Some(on) = self.target() else { return Vec::new() };
        let Run { process, port, published, .. } = run;
        let is_here = |member: &&Member| member.on == on;
        let own = state.replicas_of(Address::from(process)).members.values().filter(is_here);
        let taken = own.filter(|member| member.service != Service::Stopped || member.release == release).filter_map(|member| member.copies.number).collect::<BTreeSet<_>>();
        let recorded = state.copies().map(|(.., member)| member).filter(is_here).flat_map(|member| member.ports.values().copied());
        let occupied = occupied.iter().copied().chain(recorded).chain(state.services.ports(self.machine.map(Id::name)).into_values());
        let mut candidates = lasting(&occupied.collect());
        let place = self.machine.map_or_default(|machine| format!("{}.", machine.name()));
        let members = (1..).filter_map(NonZero::new).filter(|number| !taken.contains(number)).take(copies).map(|number| {
            let fixed = published.filter(|_| number == NonZero::<usize>::MIN);
            let ports = port.and_then(|port| Some((port, fixed.or_else(|| candidates.next())?))).into_iter().collect();
            let name = format!("{RESOURCE_PREFIX}{}.app.{}.{}.{place}{}.{number}", self.docker.project, process.app.name(), process.process, release.simple());
            (name, Member::starting(run, release, on.clone(), Copies { number: Some(number), wanted: 1, ready: 1, .. }, ports))
        });
        members.collect()
    }

    async fn occupied_ports(&self) -> Result<BTreeSet<NonZero<u16>>, DeploymentError> { Ok(self.docker.occupied_ports().await?) }

    async fn reserve(&self, version: &Version, copies: usize) -> Result<(), DeploymentError> {
        let paths = version.volume_paths().collect::<Vec<_>>();
        let (Some(target), [_, ..]) = (self.target(), paths.as_slice()) else { return Ok(()) };
        let reserving = self.claim.update(|next| {
            for number in (1..=copies).map(NonZero::new) {
                let replica = Replica { owner: Address::from(&version.run.process), target: Some(target.clone()), number };
                next.volumes.mount(&self.docker.project, &replica, paths.iter().copied().cloned());
            }
        });
        Ok(reserving.await?)
    }

    async fn find(&self, copy: &str) -> Result<Option<Presence>, DeploymentError> {
        Ok(self.present(copy).await?.map(|held| Presence { is_active: held.is_active(), started: held.started, id: held.id }))
    }

    async fn is_ready(&self, copy: &str) -> Result<bool, DeploymentError> { Ok(matches!(self.docker.readiness(&self.required(copy).await?).await?, None | Some(NotReady::Paused))) }

    async fn resume(&self, copy: &str, _: &Member, until: Option<Timestamp>) -> Result<Resumed, DeploymentError> {
        let held = self.required(copy).await?;
        if until.is_some() && held.started.is_some() && !held.is_active() {
            self.docker.wait_ready_as_recorded(&held).await?;
        }
        let restarting = restarting(self.restart);
        let Returned { container, refusal } = boxed(|| self.docker.start_again(&held.id, Some(&restarting), PATIENCE)).await?;
        match refusal {
            Some(reason) if until.is_some_and(|until| Timestamp::now() >= until) => Err(DockerError::NotReady { name: held.name, reason }.into()),
            refusal => {
                let ports = container.served().filter_map(|published| Some((published.container.number, published.port?))).collect();
                Ok(Resumed { id: container.id, ports, is_ready: refusal.is_none() })
            }
        }
    }

    async fn adopt(&self, version: &Version, name: &str, member: &Member, applies: bool) -> Result<bool, DeploymentError> {
        let mut spec = self.specification(version, Some((name, member)))?;
        let running = self.observed.container(name).and_then(|held| held.probes(&NAMESPACE).ok()?);
        spec.liveness = spec.liveness.or_else(|| running.map(|probes| probes.liveness).filter(|liveness| matches!(liveness.question, Question::Response(_))));
        let plan = self.docker.plan(&Desired { containers: vec![nev![spec]], keeps_undeclared: true, .. }, self.observed)?;
        let fits = plan.installed().next().is_none();
        if fits && applies {
            Box::pin(self.docker.apply(plan, at_once)).await.into_result()?;
        }
        Ok(fits)
    }

    async fn backend(&self, copy: &str, listener: (NonZero<u16>, Protocol), places: &BTreeSet<ComputeTarget>, connectivity: &Connectivity<'_>) -> Result<Backend, DeploymentError> {
        let held = self.required(copy).await?;
        let machine = self.machine.filter(|_| held.is_running()).ok_or_else(|| DockerError::missing(copy))?;
        Backend::located(&held, machine, listener, places, connectivity)
    }

    async fn stop(&self, copy: &str) -> Result<(), DeploymentError> {
        let Some(held) = self.present(copy).await? else { return Ok(()) };
        Ok(self.docker.drain_and_stop(&held.id, held.stop_timeout().unwrap_or(<Stop>::GRACE)).await?)
    }

    async fn discard(&self, copy: &str) -> Result<(), DeploymentError> {
        let Some(held) = self.present(copy).await? else { return Ok(()) };
        Ok(self.docker.stop_and_remove(&held.id).await?)
    }
}

// --- [ATTEMPTS]

#[async_trait(?Send)]
impl Attempts for Docker {
    async fn supervise(&self, attempt: &str, limit: Option<Duration>, before_start: LocalBoxFuture<'_, Result<Dispatch, DeploymentError>>) -> Result<Outcome, DeploymentError> {
        let docker = self.clone().with_request_timeout(Ready::within().into());
        let outcome = docker.supervise(attempt, limit, NonZero::<usize>::MIN, async || before_start.await).await?;
        if let Outcome::Refused(_) = outcome {
            docker.remove_stopped(attempt).await?;
        }
        Ok(outcome.map(drop, convert::identity))
    }

    async fn outcome(&self, attempt: &str) -> Result<Option<Outcome>, DeploymentError> {
        let Some(held) = self.container(attempt).await? else { return Ok(Some(Outcome::Unknown)) };
        Ok(held.exit().map(|exit| Outcome::Exited { exit: exit.clone(), at: held.finished.unwrap_or_else(Timestamp::now), output: () }))
    }

    async fn output(&self, attempt: &str, lines: usize) -> Result<Option<String>, DeploymentError> {
        let Some(held) = self.container(attempt).await? else { return Ok(None) };
        Ok(Some(self.tail_logs(&held.id, lines, Duration::from(Ready::within()) / 16).await?))
    }

    async fn discard(&self, attempt: &str) -> Result<(), DeploymentError> { Ok(self.stop_and_remove(attempt).await?) }
}

// --- [POLICIES]

pub(crate) fn launching(observed: &Observation, serving: BTreeSet<String>) -> Desired {
    let restarting = observed.containers.iter().filter(|held| held.has_ended() && !held.is_completed()).map(|held| held.id.clone()).collect();
    Desired { serving, restarting, keeps_undeclared: true, .. }
}

pub(crate) const fn is_over(held: &ContainerSummary) -> bool { matches!(held.state, Some(ContainerSummaryStateEnum::CREATED | ContainerSummaryStateEnum::EXITED | ContainerSummaryStateEnum::DEAD)) }
