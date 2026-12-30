use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::slice;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use bollard::models::{Network, RestartPolicyNameEnum};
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
use zirbana_docker::projects::{Observation, plan::Policy, replacement::Handover};
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project};
use zirbana_jobs::postgres::RunningRelay;
use zirbana_placement::resources::Resources;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_telemetry::TelemetryServer;

use super::builds::Artifact;
use super::checkouts::Stack;
use super::cleanup;
use super::copies;
use super::environment::{Inputs, Lease, LocalEnvironment, Reached, durable, runs};
use super::writers;
use crate::DeploymentError;
use crate::application::configuration::{self, Configuration, Origin};
use crate::application::container::{DockerRuntime, process_name};
use crate::application::image::Runnable;
use crate::application::launching;
use crate::application::runtime::{Attempts, Runtime, Started, Version};
use crate::application::task::{Task, data_identity, data_shares, settle_interrupted};
use crate::containers::{self, ContainerHost};
use crate::definition::values::Reader;
use crate::errors::both;
use crate::host::Run;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{Component, TELEMETRY_ALIAS, WorkloadLabel, labelled};
use crate::host::paths::EngineHome;
use crate::host::progress::{Current, Progress, Published, Serving};
use crate::machines::bootstrap::install;
use crate::machines::daemons::manager;
use crate::observation::settings;
use crate::operator::Operator;
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{settle, start, unmounted};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::moves;
use crate::services::postgres::queues::relays::{Relay, loopback};
use crate::state::volumes::stamp;
use crate::state::work::workloads::{ProcessOutputs, Purpose};
use crate::state::work::{self, Infrastructure, Settled, workloads};
use crate::state::{Claim, sealed};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: Docker,
    daemon: Daemon,
    observed: Observation,
    owned: Observation,
    policy: Policy,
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
    artifacts: BTreeMap<Artifact, CancellationToken>,
}

impl Drain {
    pub(super) fn new(artifacts: impl IntoIterator<Item = Artifact>) -> Self {
        Self { whole: CancellationToken::new(), artifacts: artifacts.into_iter().map(|artifact| (artifact, CancellationToken::new())).collect() }
    }

    pub(super) fn supersede(&self, is_superseded: impl Fn(&Artifact) -> bool) {
        self.whole.cancel();
        self.artifacts.iter().filter(|(artifact, _)| is_superseded(artifact)).for_each(|(_, starting)| starting.cancel());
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
    exchange: tokio::sync::Mutex<Option<Arc<MessageExchange>>>,
    relays: Mutex<Option<Vec<RunningRelay>>>,
}

impl<'run> Starting<'run> {
    pub(super) fn new(environment: &'run LocalEnvironment<'run>, run: &'run Run, claim: &'run Claim, lease: Option<&'run Lease>, mut inputs: Inputs, drain: Drain) -> Result<Self, DeploymentError> {
        let (services, unresolved) = environment.resolved(&inputs.schemas);
        let unread = core::mem::take(&mut inputs.unread).into_iter().map(|(owner, failure)| (owner, DeploymentError::from(failure)));
        let project = Project { owner: lease.and_then(|lease| lease.reached.owner.clone()), ..environment.stack.project.clone() };
        let continuous = environment.declared.processes.iter().filter(|run| !run.trigger.is_task());
        let processes = continuous.map(|run| process_name(&project, run.process.app.name(), &run.process.process, None)).collect();
        let registry = environment.registries.client(environment.document, environment.host, None)?;
        let connected = lease
            .map(|Lease { reached: Reached { docker, daemon, .. }, .. }| Ok::<_, DockerError>(Some((Docker::connect(docker.host().clone())?.with_registry(Arc::clone(registry)), daemon.clone()))))
            .transpose()?;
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
            exchange: tokio::sync::Mutex::default(),
            relays: Mutex::default(),
        })
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        let Resources { containers, daemons, volumes, .. } = &self.environment.selected.resources;
        if step.change.recorded && step.change.work.queue(&step.change.address).is_some() {
            return Box::pin(self.place_queue(step)).await;
        }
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
                let host = containers::volumes::Host { name: None, machine: &zirbana_machine::Machine::LOCAL, home: EngineHome::User(&self.environment.host.home) };
                let ensuring = containers::volumes::ensure(self.claim, &self.environment.stack.project, &engine.docker, &engine.observed, volume, host, step.request.id);
                step.bounded(Box::pin(ensuring)).await?
            }
            [Segment::Instance(_)] => step.bounded(Box::pin(self.contents(address, step))).await?,
            [Segment::App(_), Segment::Database(_) | Segment::Bucket(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Identity(_)] => step.bounded(Box::pin(self.bind(address))).await?,
            [Segment::App(name), Segment::Release] => {
                let app = self.app(name)?;
                step.bounded(self.retire(|owner| app.names().any(|known| known == owner))).await?
            }
            [Segment::App(name), Segment::Process(process)] => {
                let app = self.app(name)?;
                let declared = app.process(process).ok_or_else(|| missing(process))?;
                let prepared = self.inputs.prepared.get(&self.environment.artifact(app, declared)).ok_or_else(|| missing(process))?;
                let workload = Launching { app, image: &prepared.image, source: &prepared.source, process: (process, declared) };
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
        DeploymentError::all(self.unread.lock().extract_if(.., |(owner, _)| owner == address).map(|(_, failure)| failure))?;
        let engine = self.docker().map(|docker| (docker, &environment.stack.project.namespace));
        Box::pin(bound.settle(self.run, environment.values(), &environment.suppliers(Reader::Program, &state), environment.host, engine, (&self.inputs.schemas, &state))).await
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

    fn app(&self, name: &Name) -> Result<&'run App, DeploymentError> { self.environment.document.app(name).ok_or_else(|| missing(name)) }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing(&"a local Docker engine")) }

    async fn exchange(&self) -> Arc<MessageExchange> {
        let mut held = self.exchange.lock().await;
        let is_read = |held: &Arc<MessageExchange>| !self.environment.instances().iter().any(|instance| held.is_unread(instance.name()));
        let exchange = match held.take().filter(is_read) {
            Some(exchange) => exchange,
            None => Arc::new(self.environment.exchange(self.run, &self.claim.state(), |_| true).await),
        };
        Arc::clone(held.insert(exchange))
    }

    async fn place_queue(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let operator = Operator::connecting(self.run, self.environment.document, None, self.environment.host);
        let is_moved = moves::converge(&operator, self.run, self.claim, step).await?;
        drop(self.exchange.lock().await.take_if(|_| is_moved));
        Ok(Outputs::default())
    }

    fn runtime(&self) -> Result<DockerRuntime<'_>, DeploymentError> {
        let Engine { docker, daemon, owned, policy, .. } = self.engine()?;
        Ok(DockerRuntime {
            docker: docker.clone(),
            daemon,
            project: &self.project,
            observed: owned,
            policy,
            claim: self.claim,
            environment: None,
            machine: None,
            devices: None,
            addresses: BTreeSet::new(),
            declared: self.processes.clone(),
            restart: self.environment.connections.as_ref().map_or(RestartPolicyNameEnum::UNLESS_STOPPED, |_| RestartPolicyNameEnum::NO),
            bound: self.environment.bound,
        })
    }

    // --- [ENGINE]

    async fn install(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { host, .. } = self.environment;
        install(&manager(zirbana_machine::Machine::LOCAL, &host.home), &host.engine.own_release().await?, &self.environment.scopes()).await
    }

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { document, host, stack: Stack { project, .. }, selected, bound, .. } = self.environment;
        let reaching = async || {
            let engine = LocalEngine::find(EngineHome::User(&host.home))?;
            let reached = if self.environment.needs_docker() { engine.start(self.run, Some((project, document))).await.map(Some) } else { engine.observe().await }?;
            let registry = self.environment.registries.client(document, host, None)?;
            Ok::<_, DeploymentError>(reached.map(|(docker, daemon)| (docker.with_registry(Arc::clone(registry)), daemon)))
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
        let recovering = (runs_apps && !observed.replacing().is_empty()).then(async || {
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
        OptionFuture::from(runs_apps.then(|| settle_interrupted(&docker, self.claim, Some(&document.apps), false))).await.transpose()?;
        let (owned, policy) = (Observation { project: self.project.clone(), ..observed.clone() }, launching(&observed, BTreeSet::new()));
        drop(self.engine.set(Engine { docker, daemon, observed, owned, policy }));
        let is_leaving = |owner: &Name| document.apps.iter().all(|app| app.names().all(|known| known != owner));
        OptionFuture::from(self.environment.is_session().then(|| self.retire(is_leaving))).await.transpose().map(drop)
    }

    async fn supervise(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let (services, wanted, unfilled) = self.environment.daemons()?;
        let blocked = unfilled.iter().map(|(owner, _)| owner.clone()).collect::<BTreeSet<_>>();
        let declared = &self.environment.selected.resources.daemons;
        let deferred = declared.iter().filter(|daemon| self.environment.values().is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let is_included = |daemon: &Id<{ Kind::Daemon }>| {
            let address = Address::from(daemon);
            !(deferred.contains(&daemon) || blocked.contains(&address) || self.environment.keeps(&state, &address) || self.environment.is_left_alone(&address))
        };
        services.reconcile(&wanted, &is_included, None).await?;
        declared.iter().zip(&wanted).filter(|(daemon, _)| is_included(&daemon.id)).for_each(|(daemon, service)| {
            let address = Address::from(&daemon.id);
            step.settle_part(&address, services.daemon(service, daemon, state.secrets::<work::machines::Daemon>(&address)));
            daemon.schedule.is_none().then(|| self.report(&address, Serving { source: None, container: None, ports: Vec::new(), restarts: 0, since: Timestamp::now() }));
        });
        Ok(())
    }

    async fn bound_daemon(&self, owner: &Address, daemon: &daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, ()>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claim.state();
        let (services, declared, _) = self.environment.daemons()?;
        let environment = self.environment.values().daemon(daemon).resolve(&self.environment.daemon_values(daemon, &state))?;
        services.bind(declared, daemon, environment, state.secrets::<work::machines::Daemon>(owner)).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let LocalEnvironment { stack: Stack { project, .. }, bound, selected, .. } = self.environment;
        let Some(Engine { docker, daemon, observed, .. }) = self.engine.get() else { return Ok(()) };
        let docker = &docker.clone().observed(self.run.observer(&step.change.address));
        let services = &self.services;
        let blocked = unmounted(step, &selected.dependencies);
        self.unread.lock().extract_if(.., |(owner, _)| matches!(owner.root(), Segment::Instance(_))).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        let prepare = async |taken: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = match owners {
                None => Cow::Borrowed(observed),
                Some(_) => Cow::Owned(docker.observe_project(project, *bound).await?),
            };
            let state = self.claim.state();
            let awaited = self.environment.exchange(self.run, &state, |server| runs(project, &observed, server)).await.awaited();
            let (record, operations) = self.environment.operations(services, (docker, daemon, self.project.owner.as_ref()), (&observed, &awaited), &state, Some(self.claim), taken).await?;
            let operations = operations.of(|owner| !blocked.contains(owner))?;
            let is_drawn = |owner: &Address| !blocked.contains(owner) && owners.is_none_or(|owners| owners.contains(owner));
            let drawn = services.names().filter(|name| is_drawn(&services.address(name))).filter_map(|name| Some((name.clone().into(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = self.claim.update(|next| {
                operations.record(self.claim, None, next);
                let placed = self.environment.instances().iter().filter(|instance| is_drawn(&instance.address())).map(|instance| (instance, instance.hosting));
                next.services = core::mem::take(&mut next.services).place(placed).0;
                next.services.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            });
            drawing.await?;
            let former = state.services.ports(None);
            record.ports(None).into_iter().filter_map(|(slot, port)| Some((former.get(&slot).copied().filter(|former| *former != port)?, slot, port))).for_each(
                |(former, (instance, declared), port)| {
                    tracing::warn!(%instance, %declared, former, port, "another program holds the port of this server, so it has a new one");
                },
            );
            Ok(operations)
        };
        self.remove_undeclared(docker, observed).await?;
        let reserved = services.reserved_ports();
        let starting = start(docker, project, *bound, &reserved, prepare, (self.claim, None), step);
        let (started, ()) = tokio::join!(starting, self.expose_receiver(self.environment.apps()));
        DeploymentError::cleaned(started, stamp(self.claim, docker, None).await)?;
        Box::pin(copies::settle(self.run, self.environment, self.claim)).await?;
        let continuous = selected.resources.containers.iter().filter(|container| container.run == container::Run::Continuous && !self.environment.values().container(container).is_deferred());
        DeploymentError::all(join_all(continuous.map(|container| self.reach_container(container))).await.into_iter().filter_map(Result::err))
    }

    async fn contents(&self, address: &Address, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let docker = &self.engine()?.docker;
        let instance = self.environment.instances().iter().find(|instance| instance.address() == *address).ok_or_else(|| missing(address))?;
        let exchange = self.exchange().await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            if result.is_err() || !exchange.moves(owner) {
                step.settle_part(owner, result.map(|()| Outputs::default()));
            }
        };
        let refused = self.unread.lock().extract_if(.., |(owner, _)| instance.shares.iter().any(|share| share.owner == *owner)).collect::<Vec<_>>();
        let retires = refused.is_empty() && !self.environment.is_partial();
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        let operator = Operator::connecting(self.run, self.environment.document, None, self.environment.host);
        self.services.reconcile((self.run, &operator, &exchange), docker, self.claim, (instance.name(), retires), Some(settled)).await?;
        OptionFuture::from(retires.then(|| self.services.end_former_logins((&operator, docker), self.claim, instance.name()))).await.transpose()?;
        OptionFuture::from(retires.then(|| Box::pin(moves::discard_former(&operator, self.run, self.claim, instance.name())))).await.transpose()?;
        let ports = self.claim.state().services.member(instance.name(), None)?.member.ports.clone();
        let ports = ports.into_iter().map(|(port, native)| Published { port, host: (Ipv4Addr::LOCALHOST, native.get()).into(), url: None }).collect();
        let serving = self.environment.reach(docker, self.lease, address, &self.environment.stack.project.container_name(instance.name())).await?;
        serving.map(|(serving, _)| Serving { ports, ..serving }).into_iter().for_each(|serving| self.report(address, serving));
        Ok(())
    }

    async fn bound_container(&self, address: &Address, container: &Container<Lifecycle<NonZero<u16>>, ()>) -> Result<Outputs<Infrastructure>, DeploymentError> {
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
        let target = ContainerHost {
            files: host,
            docker,
            daemon,
            machine: None,
            declared,
            ingress: None,
            ports: BTreeMap::new(),
            private: None,
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            mounts,
            environments,
            lifetime: ServiceLifetime::Durable,
        };
        let applied = containers::apply_bound(project, &target, address, *bound, (&observed, Policy::default()), image, async |_: &[zirbana_docker::containers::Container]| Ok(())).await;
        let stamped = stamp(self.claim, docker, None).await;
        let (outputs, ()) = both(applied, stamped)?;
        self.reach_container(container).await.map(|()| outputs)
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let state = self.claim.state();
        let exchange = self.exchange().await;
        let relayed = exchange.relayed(|_| true, &crate::continuity::recovery::unrelayed(&state))?;
        let relay = Relay::new(&relayed, &state.services, |server| loopback(&state.services, server, None))?;
        *self.relays.lock() = Some(relay.map_or(Ok(Vec::new()), |relay| relay.start())?);
        Ok(())
    }

    // --- [APPS]

    fn configured(&self, Launching { app, process, .. }: Launching<'_>) -> Result<Configuration, DeploymentError> {
        let state = self.claim.state();
        let origin = self.lease.map_or(Origin::Checkout, |lease| Origin::Session { id: lease.session.id, revision: self.inputs.revision.clone() });
        configuration::local(&self.environment.app_values(app, &state), app, process, origin)
    }

    async fn expose_receiver<'app>(&self, apps: impl IntoIterator<Item = &'app App>) {
        let is_exporting = self.project.external_network.is_none() && settings(self.environment.document, None).is_none() && apps.into_iter().any(|app| !matches!(app.source, Source::Files(_)));
        let relaying = self.lease.filter(|_| is_exporting).map(async |lease| lease.addresses.relay(TELEMETRY_ALIAS, TelemetryServer::PORT, lease.session.receiver.address).await);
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
        let (docker, project, claim) = (&self.engine()?.docker, &self.project, self.claim.id().to_string());
        docker.replacements(project).await?;
        let made = docker.container(name).await?.filter(|held| labelled(held.labels(), WorkloadLabel::Claim) == Some(claim.as_str()));
        let withdrawing = made.map(async |held| docker.withdraw(project, &held.id).await);
        Ok(OptionFuture::from(withdrawing).await.transpose().map(drop)?)
    }

    async fn launch(&self, step: &Step<'_, Infrastructure, DeploymentError>, launching: Launching<'_>) -> Result<(), DeploymentError> {
        let Launching { app, image, source, process: (name, process) } = launching;
        let (runtime, configuration) = (Runtime::Machine(self.runtime()?), self.configured(launching)?);
        let (docker, project) = (&self.engine()?.docker, &self.project);
        let server = process.develop.clone().filter(|_| self.environment.connections.is_none()).map(|server| Process { entry: Some(server), ..process.clone() });
        let version = Version { app, name, process: server.as_ref().unwrap_or(process), image, configuration: &configuration, published: None, routes: &[] };
        let superseded = self.drain.artifacts.get(&self.environment.artifact(app, process)).cloned().unwrap_or_default();
        let Some(started) = step.bounded(superseded.run_until_cancelled(Box::pin(runtime.start(&version, 1)))).await? else {
            let unit = process_name(&self.project, app.id.name(), name, None);
            step.bounded(Box::pin(self.withdraw(&unit))).await??;
            return Ok(step.unless_drained(pending()).await?);
        };
        let Started { ready, failed } = started?;
        let serving = ready.into_iter().map(async |launch| {
            let address = Address::from(&launch.reference);
            let directed = self.environment.publish(self.lease, &address, launch.port.zip(launch.endpoint)).await;
            let withdrawing = directed.is_err().then(|| docker.withdraw(project, &launch.id));
            let withdrawn = OptionFuture::from(withdrawing).await.transpose().map(drop).map_err(DeploymentError::from);
            let published = DeploymentError::cleaned(directed, withdrawn)?;
            self.report(&address, Serving { source: Some(source.clone()), container: Some(launch.id.clone()), ports: published.into_iter().collect(), restarts: 0, since: Timestamp::now() });
            Ok::<_, DeploymentError>(docker.settle(project, &launch.id, Handover::Complete).await?)
        });
        let served = step.bounded(join_all(serving)).await?;
        DeploymentError::all(failed.into_iter().chain(served.into_iter().filter_map(Result::err)))
    }

    fn register(&self, launching: Launching<'_>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Launching { app, image, process: (name, process), .. } = launching;
        let configuration = self.configured(launching)?;
        self.runtime()?.deferred(&Version { app, name, process, image, configuration: &configuration, published: None, routes: &[] })
    }

    async fn run(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, launching: Launching<'_>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Launching { app, image, source, process: (name, process) } = launching;
        let (address, docker) = (step.change.address.clone(), &self.engine()?.docker);
        let last = self.claim.state().last_runs.get(&address).cloned();
        let task = Task { runtime: Runtime::Machine(self.runtime()?), app, name, process, last: last.clone() };
        let prepare = async { Ok((image, self.configured(launching)?)) };
        let outputs = Box::pin(task.run(|_| Ok(Attempts::Machine(docker)), self.purpose(&address, launching), prepare, step)).await?;
        if let Some(ProcessOutputs::Task(run)) = outputs.outputs_of::<workloads::Process>()
            && last.as_ref() != Some(run)
        {
            self.run.progressed(Progress::Current { address, current: Current::Completed { source: Some(source.clone()) } });
        }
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

    async fn retire(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> { self.runtime()?.clear(is_leaving).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
