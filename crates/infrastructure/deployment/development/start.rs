use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::slice;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::nonpoison::Mutex;

use bollard::models::{ContainerSummary, Network};
use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use oci_spec::image::Digest;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::app::source::Source;
use zirbana::container::{self, Container};
use zirbana::daemon::{self, Supervision};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana_docker::containers::labels;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project};
use zirbana_jobs::postgres::RunningRelay;
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_telemetry::OtlpReceiver;

use super::builds::{Prepared, artifacts};
use super::checkouts::Stack;
use super::cleanup;
use super::copies;
use super::docker::LocalEngine;
use super::environment::{Inputs, Lease, LocalEnvironment, Reached, durable};
use super::telemetry::Receiver;
use super::writers;
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration, SessionOrigin};
use crate::application::container::{Mode, Workload, gpu_request, process_name};
use crate::application::image::Runnable;
use crate::application::task::{ATTEMPT, Purpose, Task, data_identity, data_shares, settle_interrupted};
use crate::application::{AppHost, application, launching};
use crate::containers::{self, ContainerHost};
use crate::definition::values::Reader;
use crate::errors::both;
use crate::host::Run;
use crate::host::ownership::{Component, WorkloadLabel, labelled};
use crate::host::paths::EngineHome;
use crate::host::progress::{Current, Progress, Published, Serving};
use crate::machines::bootstrap::install;
use crate::machines::daemons::{manager, supervise, supervise_bound};
use crate::observation::settings;
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{settle, start, unmounted};
use crate::services::postgres::queues::relays::{Relays, awaited};
use crate::state::record::stamp;
use crate::state::{Claim, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: Docker,
    daemon: Daemon,
    observed: Observation,
    launching: Observation,
}

#[derive(Clone, Copy)]
struct Launching<'app> {
    app: &'app App,
    image: &'app Runnable,
    source: &'app Digest,
    process: (&'app Name, &'app Process),
}

#[derive(Debug, Clone, Default)]
pub(super) struct Drain {
    pub(super) whole: CancellationToken,
    apps: BTreeMap<Address, CancellationToken>,
}

impl Drain {
    pub(super) fn new(artifacts: impl IntoIterator<Item = Address>) -> Self {
        Self { whole: CancellationToken::new(), apps: artifacts.into_iter().map(|artifact| (artifact, CancellationToken::new())).collect() }
    }

    pub(super) fn supersede(&self, is_superseded: impl Fn(&Address) -> bool) {
        self.whole.cancel();
        self.apps.iter().filter(|(artifact, _)| is_superseded(artifact)).for_each(|(_, app)| app.cancel());
    }
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    run: &'run Run,
    claim: &'run Claim,
    lease: Option<&'run Lease>,
    inputs: Inputs,
    drain: Drain,
    project: Project,
    processes: BTreeSet<String>,
    services: Services<'run>,
    unread: Mutex<Vec<(Address, DeploymentError)>>,
    reached: OnceCell<Option<(Docker, Daemon)>>,
    engine: OnceCell<Engine>,
    relays: Mutex<Option<Vec<RunningRelay>>>,
}

impl<'run> Starting<'run> {
    pub(super) fn new(environment: &'run LocalEnvironment<'run>, run: &'run Run, claim: &'run Claim, lease: Option<&'run Lease>, mut inputs: Inputs, drain: Drain) -> Result<Self, DeploymentError> {
        let (services, unresolved) = environment.resolved(&inputs.schemas);
        let unread = core::mem::take(&mut inputs.unread).into_iter().map(|(owner, failure)| (owner, DeploymentError::from(failure)));
        let project = Project { owner: lease.and_then(|lease| lease.reached.owner.clone()), ..environment.stack.project.clone() };
        let continuous = environment.declared.processes.iter().filter(|run| !run.trigger.is_task());
        let processes = continuous.map(|run| process_name(&project, run.process.app.name(), &run.process.process, None)).collect();
        let connected = lease.map(|Lease { reached: Reached { docker, daemon, .. }, .. }| Ok::<_, DockerError>(Some((Docker::connect(docker.host().clone())?, daemon.clone())))).transpose()?;
        Ok(Self {
            environment,
            run,
            claim,
            lease,
            inputs,
            drain,
            project,
            processes,
            services,
            unread: Mutex::new(unread.chain(unresolved).collect()),
            reached: OnceCell::new_with(connected),
            engine: OnceCell::new(),
            relays: Mutex::default(),
        })
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        let Resources { containers, daemons, volumes, .. } = &self.environment.selected.resources;
        let performed = match address.segments() {
            [Segment::Machine(_)] => step.bounded(Box::pin(self.install())).await?,
            [Segment::Machine(_), Segment::Runtime] => step.bounded(Box::pin(self.prepare())).await?,
            [Segment::Machine(_), Segment::Services] => step.bounded(Box::pin(self.serve(step))).await?,
            [Segment::Machine(_), Segment::Daemons] => step.bounded(self.supervise(step)).await?,
            [Segment::Machine(_), Segment::Daemon(_)] => step.bounded(self.relay()).await?,
            [Segment::Machine(_), Segment::Release] =>
                step.bounded(async {
                    cleanup::collect_if_due(&self.environment.host.home).await;
                    Ok(())
                })
                .await?,
            [Segment::Container(name)] => match containers.iter().find(|container| container.id.name() == name && self.environment.values().container(container).is_deferred()) {
                Some(container) => return step.bounded(Box::pin(self.bound_container(address, container))).await?,
                None => Ok(()),
            },
            [Segment::Daemon(name)] => match daemons.iter().find(|daemon| daemon.id.name() == name && self.environment.values().is_bound(daemon)) {
                Some(daemon) => return step.bounded(Box::pin(self.bound_daemon(address, daemon))).await?,
                None => Ok(()),
            },
            [Segment::Volume(name)] => {
                let volume = volumes.iter().find(|volume| volume.id.name() == name).ok_or_else(|| missing(name))?;
                let engine = self.engine()?;
                let host = containers::volumes::Host { name: None, machine: &zirbana_machine::Machine::Local, home: EngineHome::User(&self.environment.host.home) };
                let ensuring = containers::volumes::ensure(self.claim, &self.environment.stack.project, &engine.docker, &engine.observed, volume, host, step.request.id);
                step.bounded(Box::pin(ensuring)).await?
            }
            [Segment::Instance(_)] => step.bounded(Box::pin(self.contents(address, step))).await?,
            [Segment::App(_), Segment::Database(_) | Segment::Bucket(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Identity(_)] => step.bounded(Box::pin(self.bind(address))).await?,
            [Segment::App(name), Segment::Artifacts] =>
                step.bounded(Box::pin(async { settle_interrupted(&self.engine()?.docker, self.claim, Some(slice::from_ref(self.app(name)?.0)), false).await })).await?,
            [Segment::App(name), Segment::Release] => {
                let (app, _) = self.app(name)?;
                step.bounded(self.retire(|owner| app.names().any(|known| known == owner))).await?
            }
            [Segment::App(name), Segment::Process(process)] => {
                let (app, prepared) = self.app(name)?;
                let declared = app.process(process).ok_or_else(|| missing(process))?;
                let image = prepared.images.get(&self.environment.reaction(declared)).ok_or_else(|| missing(process))?;
                let workload = Launching { app, image, source: &prepared.source, process: (process, declared) };
                step.unless_drained(self.expose_receiver([app])).await?;
                match &declared.run {
                    Trigger::Continuous => Box::pin(self.launch(step, workload)).await,
                    Trigger::Release | Trigger::Seed(_) => return Box::pin(self.run(step, workload)).await,
                    Trigger::Schedule(_) | Trigger::Manual => return step.bounded(async { self.register(workload) }).await?,
                }
            }
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn docker(&self) -> Option<&Docker> { self.reached.get()?.as_ref().map(|(docker, _)| docker) }

    pub(super) fn into_relays(self) -> Option<Vec<RunningRelay>> { self.relays.into_inner() }

    async fn bind(&self, address: &Address) -> Result<(), DeploymentError> {
        let (environment, state) = (self.environment, self.claim.state());
        let Some(bound) = environment.external().find(|bound| bound.address == *address) else { return Ok(()) };
        let report = |current| self.run.progressed(Progress::Current { address: address.clone(), current: Current::External(current) });
        bound.settle(environment.values(), &environment.suppliers(Reader::Program, &state), environment.host, report).await
    }

    fn report(&self, address: &Address, serving: Serving) { self.run.progressed(Progress::Current { address: address.clone(), current: Current::Serving(serving) }); }

    async fn reach_container<K>(&self, container: &Container<K>) -> Result<(), DeploymentError> {
        let (address, unit) = (Address::from(&container.id), self.environment.stack.project.container_name(container.id.name()));
        let Some((serving, port)) = self.environment.reach(&self.engine()?.docker, self.lease, &address, &unit).await? else { return Ok(()) };
        self.report(&address, serving);
        self.claim
            .update(|state| {
                state.checkout.iter_mut().for_each(|checkout| checkout.container_ports.extend(port.map(|port| (address.clone(), port))));
                Ok(())
            })
            .await
    }

    fn app(&self, name: &Name) -> Result<(&'run App, &Prepared), DeploymentError> {
        let app = self.environment.document.app(name).ok_or_else(|| missing(name))?;
        let prepared = self.inputs.prepared.get(&artifacts(app)).ok_or_else(|| missing(name))?;
        Ok((app, prepared))
    }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    fn host(&self) -> Result<AppHost<'_>, DeploymentError> {
        let Engine { docker, daemon, launching, .. } = self.engine()?;
        Ok(AppHost { docker, daemon, project: &self.project, observed: launching, environment: None, bound: self.environment.bound, claim: self.claim })
    }

    // --- [ENGINE]

    async fn install(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, .. } = self.environment;
        install(&manager(zirbana_machine::Machine::Local, &host.home), &host.engine.own_release().await?, &self.environment.scopes()).await
    }

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, stack: Stack { project, .. }, selected, bound, .. } = self.environment;
        let reaching = async || {
            let engine = LocalEngine::find(EngineHome::User(&host.home))?;
            if self.environment.needs_docker() { engine.start(self.run, Some((project, &document.local.docker))).await.map(Some) } else { engine.observe().await }
        };
        let reached = self.reached.get_or_try_init(reaching).await?;
        let Some((docker, daemon)) = reached.clone() else { return Ok(()) };
        let docker = self.claim.fenced(docker);
        let checkout = self.claim.state().checkout.clone().map(|checkout| checkout.bound(&docker, daemon.info.id.as_deref())).transpose()?;
        let binding = self.claim.update(|state| {
            state.checkout = checkout;
            Ok::<_, DeploymentError>(())
        });
        binding.await?;
        writers::wake(&docker, &host.home, self.claim).await?;
        let runs_apps = !self.inputs.prepared.is_empty();
        let observed = docker.observe_project(project, *bound).await?;
        let recovering = (runs_apps && !observed.replacing(project).is_empty()).then(async || {
            docker.recover_replacements(&self.project, |_| true).await?;
            Ok::<_, DeploymentError>(docker.observe_project(project, *bound).await?)
        });
        let observed = OptionFuture::from(recovering).await.transpose()?.unwrap_or(observed);
        let joining = match selected.resources.containers.as_slice() {
            [] if durable(&observed).next().is_none() => &self.project,
            _ => project,
        };
        let absent = Some(joining.network()).filter(|own| runs_apps && joining.external_network.is_none() && observed.networks.iter().all(|held| held.name.as_ref() != Some(&own.name)));
        let creating = absent.map(async |own| {
            let id = docker.ensure_network(&joining.namespace, own.clone()).await?;
            Ok::<_, DockerError>(Network { id: Some(id), name: Some(own.name), labels: own.labels, ..Network::default() })
        });
        let joined = OptionFuture::from(creating).await.transpose()?;
        let observed = Observation { networks: observed.networks.into_iter().chain(joined).collect(), ..observed };
        let forgetting = self.claim.update(|state| Ok::<_, DeploymentError>(state.forget_gone(&observed, |_| true)));
        forgetting.await?.into_iter().for_each(|volume| tracing::warn!(volume, "the volume is gone with its data, so what kept it there starts empty"));
        let launching = launching(observed.clone(), BTreeSet::new());
        drop(self.engine.set(Engine { docker, daemon, observed, launching }));
        let is_leaving = |owner: &Name| document.apps.iter().all(|app| app.names().all(|known| known != owner));
        OptionFuture::from(self.environment.is_session().then(|| self.retire(is_leaving))).await.transpose().map(drop)
    }

    async fn supervise(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let (manager, prefix, wanted, unfilled) = self.environment.daemons()?;
        let blocked = unfilled.iter().map(|(owner, _)| owner.clone()).collect::<BTreeSet<_>>();
        let declared = &self.environment.selected.resources.daemons;
        let deferred = declared.iter().filter(|daemon| self.environment.values().is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let is_included = |daemon: &Id<{ Kind::Daemon }>| {
            let address = Address::from(daemon);
            !(deferred.contains(&daemon) || blocked.contains(&address) || self.environment.keeps(&state, &address) || self.environment.is_left_alone(&address))
        };
        supervise(&manager, &prefix, None, &wanted, &is_included, self.environment.bound).await?;
        declared.iter().zip(&wanted).filter(|(daemon, _)| is_included(&daemon.id)).for_each(|(daemon, service)| {
            let address = Address::from(&daemon.id);
            let previous = state.record(&address).and_then(|held| held.outputs());
            let registered = crate::machines::daemons::outputs(&manager, service, None, daemon.schedule.clone().map(|schedule| (schedule, daemon.timeout)), previous);
            step.settle_part(&address, registered);
            daemon.schedule.is_none().then(|| self.report(&address, Serving { source: None, container: None, ports: Vec::new(), restarts: 0, since: Timestamp::now() }));
        });
        Ok(())
    }

    async fn bound_daemon(&self, owner: &Address, daemon: &daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, ()>) -> Result<Outputs, DeploymentError> {
        let state = self.claim.state();
        let (manager, prefix, services, _) = self.environment.daemons()?;
        let environment = self.environment.values().daemon(daemon).resolve(&self.environment.suppliers(Reader::Daemon, &state))?;
        let previous = state.record(owner).and_then(|record| record.outputs());
        let schedule = daemon.schedule.clone().map(|schedule| (schedule, daemon.timeout));
        supervise_bound(&manager, &prefix, None, services, (daemon.id.name(), schedule, previous, None), environment, self.environment.bound).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { stack: Stack { project, .. }, bound, selected, .. } = self.environment;
        let Some(Engine { docker, daemon, observed, .. }) = self.engine.get() else { return Ok(()) };
        let docker = &docker.clone().observed(self.run.observer(&step.change.address));
        let services = &self.services;
        let blocked = unmounted(step, &selected.dependencies);
        self.unread.lock().extract_if(.., |(owner, _)| matches!(owner.root(), Segment::Instance(_))).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => observed.clone(),
                Some(_) => docker.observe_project(project, *bound).await?,
            };
            let state = self.claim.state();
            let (record, operations) = self.environment.operations(services, (docker, daemon, self.project.owner.as_ref()), observed, &state, Some(self.claim), taken).await?;
            let operations = operations.of(|owner| !blocked.contains(owner))?;
            let is_drawn = |owner: &Address| !blocked.contains(owner) && owners.is_none_or(|owners| owners.contains(owner));
            let drawn = services.names().filter(|name| is_drawn(&services.address(name))).filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = self.claim.update(|next| {
                operations.record(self.claim, None, next);
                next.services.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            });
            drawing.await?;
            let former = state.services.ports();
            record.ports().into_iter().filter_map(|(slot, port)| Some((former.get(&slot).copied().filter(|former| *former != port)?, slot, port))).for_each(|(former, (instance, declared), port)| {
                tracing::warn!(%instance, declared, former, port, "another program holds the port of this server, so it has a new one");
            });
            Ok(operations)
        };
        self.remove_undeclared(docker, observed).await?;
        let reserved = services.reserved_ports();
        let starting = start(docker, project, *bound, &reserved, prepare, self.claim, step);
        let (started, ()) = tokio::join!(starting, self.expose_receiver(self.environment.apps()));
        DeploymentError::cleaned(started, stamp(self.claim, docker, None).await)?;
        Box::pin(copies::settle(self.run, self.environment, self.claim)).await?;
        let continuous = selected.resources.containers.iter().filter(|container| container.run == container::Run::Continuous && !self.environment.values().container(container).is_deferred());
        DeploymentError::all(join_all(continuous.map(|container| self.reach_container(container))).await.into_iter().filter_map(Result::err))
    }

    async fn contents(&self, address: &Address, step: &Step<'_, Address, DeploymentError>) -> Result<(), DeploymentError> {
        let docker = &self.engine()?.docker;
        let instance = self.environment.instances().iter().find(|instance| instance.address() == *address).ok_or_else(|| missing(address))?;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| step.settle_part(owner, result.map(|()| Outputs::default()));
        let refused = self.unread.lock().extract_if(.., |(owner, _)| instance.shares.iter().any(|share| share.owner == *owner)).collect::<Vec<_>>();
        let retires = refused.is_empty() && !self.environment.is_partial();
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        self.services.reconcile(self.environment.document, docker, self.claim, (instance.name(), retires), Some(settled)).await?;
        let ports = self.claim.state().services.instances.get(instance.name()).map_or_default(|held| held.ports.clone());
        let ports = ports.into_iter().map(|(port, native)| Published { port, host: (Ipv4Addr::LOCALHOST, native.get()).into(), url: None }).collect();
        let serving = self.environment.reach(docker, self.lease, address, &self.environment.stack.project.container_name(instance.name())).await?;
        serving.map(|(serving, _)| Serving { ports, ..serving }).into_iter().for_each(|serving| self.report(address, serving));
        Ok(())
    }

    async fn bound_container(&self, address: &Address, container: &Container<Lifecycle<NonZero<u16>>, ()>) -> Result<Outputs, DeploymentError> {
        let LocalEnvironment { host, stack: Stack { project, .. }, bound, .. } = self.environment;
        let Engine { docker, daemon, .. } = self.engine()?;
        let docker = &docker.clone().observed(self.run.observer(address));
        let state = self.claim.state();
        let observed = docker.observe_project(project, *bound).await?;
        let environment = self.environment.values().container(container).resolve(&self.environment.suppliers(Reader::Container, &state))?;
        let reference = container.image.as_ref();
        let mut images = containers::resolve_images((docker, &daemon.platform), [reference], self.environment.registries.client(self.environment.document, host, None)?, *bound).await?;
        let pinned = images.remove(reference).ok_or_else(|| missing(reference))??;
        let image = |_: &oci_spec::distribution::Reference| Ok(pinned.clone());
        let declared = slice::from_ref(container);
        let mounts = containers::mounts(Some(self.claim), &state.volumes, (docker, project, &observed), None, declared, &image).await?;
        let environments = BTreeMap::from([(address.clone(), Ok(environment))]);
        let target =
            ContainerHost { files: host, docker, daemon, machine: None, declared, ingress: None, ports: BTreeMap::new(), private: None, mounts, environments, lifetime: ServiceLifetime::Durable };
        let applied = containers::apply_bound(project, &target, address, *bound, observed, image, async || Ok(())).await;
        let stamped = stamp(self.claim, docker, None).await;
        let (outputs, ()) = both(applied, stamped)?;
        self.reach_container(container).await.map(|()| outputs)
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { stack: Stack { project, .. }, bound, .. } = self.environment;
        let instances = self.environment.instances();
        let (state, mut relay) = (self.claim.state(), Relays::new(instances));
        let runtime = (&self.engine()?.docker, project);
        let expecting = awaited(runtime, instances.iter().map(Instance::name), &state.services, *bound).await?;
        let restoring = crate::continuity::lost_machine::databases_awaiting(&state)?;
        relay.retain(runtime, (&state.services, &restoring), expecting, *bound).await?;
        *self.relays.lock() = Some(relay.start(&state.services)?);
        Ok(())
    }

    // --- [APPS]

    fn configured(&self, Launching { app, process, .. }: Launching<'_>) -> Result<Configuration, DeploymentError> {
        let state = self.claim.state();
        let session = self.lease.map(|lease| SessionOrigin { id: lease.session.id, revision: self.inputs.revision.clone() });
        configuration::local(&self.environment.app_values(app, &state), app, process, session)
    }

    async fn expose_receiver<'app>(&self, apps: impl IntoIterator<Item = &'app App>) {
        let is_exporting = self.project.external_network.is_none() && settings(self.environment.document, None).is_none() && apps.into_iter().any(|app| !matches!(app.source, Source::Files(_)));
        let relaying = self.lease.filter(|_| is_exporting).map(async |lease| lease.addresses.relay(Receiver::ALIAS, OtlpReceiver::PORT, lease.session.receiver.address).await);
        let relayed = OptionFuture::from(relaying).await.transpose();
        relayed.map_or_else(|failure| tracing::warn!(error = %Report::new(failure), "containers cannot reach the telemetry of this session"), drop);
    }

    async fn remove_undeclared(&self, docker: &Docker, observed: &Observation) -> Result<(), DeploymentError> {
        let LocalEnvironment { stack: Stack { project, .. }, declared, bound, .. } = self.environment;
        let (state, known) = (self.claim.state(), declared.resources.containers.iter().flat_map(Container::names).collect::<BTreeSet<_>>());
        let undeclared = observed.listed.iter().filter(|held| {
            let labels = held.labels.as_ref();
            let component = Component::read(labels).filter(|_| project.owns(labels) && labelled(labels, Label::Session).is_none());
            matches!(component, Some(Component::Container(id)) if !known.contains(id.name()) && !self.environment.keeps(&state, &Address::from(&id)))
        });
        Ok(docker.remove_each(project, undeclared.filter_map(|held| held.id.as_deref()), *bound).await?)
    }

    async fn withdraw(&self, name: &str) -> Result<(), DeploymentError> {
        let (AppHost { docker, project, .. }, claim) = (self.host()?, self.claim.id().to_string());
        docker.replacements(project).await?;
        let made = docker.container(name).await?.filter(|held| labelled(labels(held), WorkloadLabel::Claim) == Some(claim.as_str()));
        let withdrawing = made.and_then(|held| held.id).map(async |id| docker.withdraw(project, &id).await);
        Ok(OptionFuture::from(withdrawing).await.transpose().map(drop)?)
    }

    async fn launch(&self, step: &Step<'_, Address, DeploymentError>, launching: Launching<'_>) -> Result<(), DeploymentError> {
        let Launching { app, image, source, process: (name, process) } = launching;
        let (host, configuration) = (self.host()?, self.configured(launching)?);
        let mode = self.environment.connections.as_ref().map_or(Mode::Session, |_| Mode::Fixture);
        let workload = Workload { app, name, process, mode, image, configuration: &configuration };
        let superseded = self.drain.apps.get(&artifacts(app)).cloned().unwrap_or_default();
        let Some(launched) = step.bounded(superseded.run_until_cancelled(Box::pin(host.launch(&workload, &[None], &self.processes)))).await? else {
            let unit = process_name(&self.project, app.id.name(), name, None);
            step.bounded(Box::pin(self.withdraw(&unit))).await??;
            return Ok(step.unless_drained(pending()).await?);
        };
        let (launched, failed) = launched?;
        let serving = launched.into_iter().map(async |launch| {
            let (address, successor) = (Address::from(&launch.reference), launch.id.as_deref());
            let directed = self.environment.publish(self.lease, &address, launch.port.zip(launch.endpoint)).await;
            let withdrawing = successor.filter(|_| directed.is_err()).map(|id| host.docker.withdraw(host.project, id));
            let withdrawn = OptionFuture::from(withdrawing).await.transpose().map(drop).map_err(DeploymentError::from);
            let published = DeploymentError::cleaned(directed, withdrawn)?;
            self.report(&address, Serving { source: Some(source.clone()), container: launch.id.clone(), ports: published.into_iter().collect(), restarts: 0, since: Timestamp::now() });
            let replaced = launch.predecessor.as_ref().and(successor).map(|id| host.docker.settle(host.project, id, Handover::Complete));
            Ok::<_, DeploymentError>(OptionFuture::from(replaced).await.transpose().map(drop)?)
        });
        let served = step.bounded(join_all(serving)).await?;
        DeploymentError::all(failed.into_iter().chain(served.into_iter().filter_map(Result::err)))
    }

    fn register(&self, launching: Launching<'_>) -> Result<Outputs, DeploymentError> {
        let Launching { app, image, process: (name, process), .. } = launching;
        let (host, configuration, device) = (self.host()?, self.configured(launching)?, process.gpus.map(gpu_request));
        Workload { app, name, process, mode: Mode::Task(device.as_ref()), image, configuration: &configuration }.deferred(host, None)
    }

    async fn run(&self, step: &mut Step<'_, Address, DeploymentError>, launching: Launching<'_>) -> Result<Outputs, DeploymentError> {
        let Launching { app, image, source, process: (name, process) } = launching;
        let (address, host) = (step.change.address.clone(), self.host()?);
        let last = self.claim.state().last_runs.get(&address).cloned();
        let earlier = serde_json::to_value(&last)?;
        let task = Task { host, app, name, process, machine: None, device: process.gpus.map(gpu_request), last };
        let prepare = async { Ok((image, self.configured(launching)?)) };
        let outputs = Box::pin(task.run(|_| Ok(host.docker), self.purpose(&address, launching), prepare, step)).await?;
        let ran = outputs.values.get(ATTEMPT).filter(|attempt| **attempt != earlier);
        ran.into_iter().for_each(|_| self.run.progressed(Progress::Current { address: address.clone(), current: Current::Completed { source: Some(source.clone()) } }));
        Ok(outputs)
    }

    async fn purpose(&self, address: &Address, Launching { app, process, .. }: Launching<'_>) -> Result<Purpose, DeploymentError> {
        let state = self.claim.state();
        let key = state.key().ok_or(DeploymentError::Unresolved("keys of the checkout's state"))?;
        let shares = data_shares(&self.environment.declared.dependencies, self.environment.instances(), address);
        let data = data_identity(&state, &self.project, shares, |_| Ok(Some(&self.engine()?.docker))).await?;
        let env = self.environment.values().process(app, process).specification(&key)?;
        Ok(Purpose::Release { contents: sealed(&key, &(process.1, env, self.inputs.tasks.get(address)))?, data })
    }

    async fn retire(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> {
        let host = self.host()?;
        let is_declared = |held: &ContainerSummary| held.names.iter().flatten().any(|name| self.processes.contains(name.trim_start_matches('/')));
        host.retire(&[], host.observed.listed.iter().filter(|held| application(held).is_some_and(|owner| is_leaving(&owner)) && !is_declared(held)), false).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
