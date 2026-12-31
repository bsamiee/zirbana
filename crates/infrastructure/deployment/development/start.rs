use core::future::pending;
use core::iter;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, nonpoison::Mutex};

use bollard::models::RestartPolicyNameEnum;
use zirbana::app::App;
use zirbana::app::process::{Process, Trigger};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon;
use zirbana::declaration::{Listed, Lookup};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference};
use zirbana_docker::containers;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::{plan::at_once, replacement::Handover};
use zirbana_docker::{Daemon, Docker, Label, Project, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_machine::Machine;
use zirbana_placement::resources::{Resources, Run};
use zirbana_postgres::databases::Retirement;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Scope;

use super::builds::Build;
use super::cleanup;
use super::environment::{self, Inputs, Lease, LocalEnvironment};
use super::sessions::SessionAction;
use crate::DeploymentError;
use crate::application::configuration::Origin;
use crate::application::container::DockerRuntime;
use crate::application::image::Runnable;
use crate::application::task::{data_identity, data_shares};
use crate::application::{Runtime, Version};
use crate::containers::volumes;
use crate::continuity::recovery::unrelayed;
use crate::definition::values::Reader;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{Component, WorkloadLabel, labelled, process_name};
use crate::host::progress::{Current, Progress, Published, Serving};
use crate::machines::bootstrap::install;
use crate::machines::daemons::manager;
use crate::operator::{Claimed, Context};
use crate::services::hosts::Services;
use crate::services::operations::settle;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, loopback};
use crate::state::sealed;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Purpose, TaskRun};
use crate::state::work::{self, Infrastructure, workloads};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: ProjectClient,
    own: ProjectClient,
    daemon: Daemon,
}

#[derive(Clone, Copy)]
struct Launching<'run> {
    app: &'run App,
    name: &'run Name,
    process: &'run Process,
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claimed: Claimed<'run, Context<'run>>,
    inputs: &'run Inputs,
    engine: OnceLock<Engine>,
    observed: OnceLock<Observation>,
    exchange: tokio::sync::Mutex<Option<Arc<MessageExchange>>>,
    relays: Mutex<Option<Vec<OutboxRelay>>>,
}

impl<'run> Starting<'run> {
    pub(super) fn new(environment: &'run LocalEnvironment<'run>, claimed: Claimed<'run, Context<'run>>, inputs: &'run Inputs) -> Self {
        Self { environment, claimed, inputs, engine: OnceLock::new(), observed: OnceLock::new(), exchange: tokio::sync::Mutex::default(), relays: Mutex::default() }
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, unread) = (step.change, &self.inputs.files.unread);
        unread.iter().for_each(|(owner, failure)| settle(step, owner, Err(failure.clone())));
        unread.get(&change.address).map_or(Ok(()), |failure| Err(failure.clone()))?;
        if change.recorded && change.work.queue(&change.address).is_some() {
            let is_moved = Box::pin(self.claimed.move_queue(step)).await?;
            drop(self.exchange.lock().await.take_if(|_| is_moved));
            return Ok(Outputs::default());
        }
        let (Resources { containers, daemons, volumes, .. }, values) = (&self.environment.selection.selected.resources, self.environment.values());
        let performed = match StepKind::of(&change.address) {
            Some(StepKind::Machine(_)) => step.bounded(Box::pin(self.install())).await?,
            Some(StepKind::Runtime(_)) => step.bounded(Box::pin(self.prepare())).await?,
            Some(StepKind::Services(_)) => step.bounded(Box::pin(self.serve(step))).await?,
            Some(StepKind::Daemons(_)) => step.bounded(self.supervise(step)).await?,
            Some(StepKind::Duty(..)) => step.bounded(self.relay()).await?,
            Some(StepKind::MachineRelease(_)) => Ok(step.bounded(cleanup::collect_if_due(&self.environment.host.home)).await?),
            Some(StepKind::Volume(name)) => {
                let volume = volumes.require(name)?;
                let (Engine { docker, .. }, observed) = self.engine()?;
                let declaration = volumes::Declaration { docker, observed, volume, request: step.request.id, on: None, machine: &Machine::LOCAL, home: self.environment.home() };
                step.bounded(Box::pin(declaration.provide(self.claimed.claim))).await?
            }
            Some(StepKind::Container(name)) if let Some(container) = containers.find(name).filter(|container| values.container(container).is_deferred()) =>
                return step.bounded(Box::pin(self.container(container, step))).await?,
            Some(StepKind::Daemon(name)) if let Some(daemon) = daemons.find(name).filter(|daemon| values.is_bound(daemon)) =>
                return step.bounded(Box::pin(self.daemon(&change.address, daemon))).await?,
            Some(StepKind::Server(name)) => step.bounded(Box::pin(self.contents(name, step))).await?,
            Some(StepKind::Share(address)) => step.bounded(Box::pin(self.bind(address))).await?,
            Some(StepKind::Release(app)) => {
                let app = self.environment.require::<App>(app)?;
                step.bounded(async { self.runtime()?.clear(|owner| app.names().any(|known| known == owner)).await }).await?
            }
            Some(StepKind::Process(app, name)) => return self.process(app, name, step).await,
            Some(StepKind::Container(_) | StepKind::Daemon(_) | StepKind::ServerRuntime(_) | StepKind::Queue(_)) => Ok(()),
            _ => Err(DeploymentError::refused(self.environment.name(), format!("has no step for `{}`", change.address))),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn docker(&self) -> Option<&ProjectClient> { self.engine.get().map(|engine| &engine.docker) }

    pub(super) fn into_relays(self) -> Option<Vec<OutboxRelay>> { self.relays.into_inner() }

    fn engine(&self) -> Result<(&Engine, &Observation), DeploymentError> { self.engine.get().zip(self.observed.get()).ok_or_else(|| DeploymentError::unresolved("a local Docker engine")) }

    fn report(&self, address: &Address, serving: Serving) { self.environment.run.progressed(Progress::Current { address: address.clone(), current: Current::Serving(serving) }); }

    // --- [ENGINE]

    async fn install(&self) -> Result<(), DeploymentError> {
        let host = self.environment.host;
        install(&manager(Machine::LOCAL, &host.home), &host.engine.own_release().await?, &self.environment.scopes()).await
    }

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { context, selection, lease, .. } = self.environment;
        let (document, project, claim) = (context.document, &context.project, self.claimed.claim);
        let reached = match lease.as_deref() {
            Some(Lease { docker, daemon, .. }) => Some((Docker::connect(docker.host().clone())?, daemon.clone())),
            None if self.environment.needs_docker() => Some(LocalEngine::find(context.home())?.start(context.run, Some(context)).await?),
            None => LocalEngine::find(context.home())?.observe().await?,
        };
        let Some((docker, daemon)) = reached else { return Ok(()) };
        let docker = claim.fenced(context.client(docker)?);
        let owner = lease.as_ref().map(|lease| lease.owner.clone());
        let own = docker.project(&Project { owner, ..project.clone() }, docker.concurrency);
        let Engine { docker, own, daemon } = self.engine.get_or_init(|| Engine { docker, own, daemon });
        let checkout = claim.state().checkout.clone().map(|checkout| checkout.bound(docker, daemon)).transpose()?;
        claim.update(|state| state.checkout = checkout).await?;
        self.claimed.wake(docker).await?;
        if lease.is_some() {
            own.recover(|_| true).await?;
            let bridge = project.network();
            if docker.network(&bridge.name).await?.is_none() {
                let is_lasting = |labels: Option<&_>| matches!(Component::read(labels), Some(Component::Service { .. })) && labelled(labels, Label::Session).is_none();
                let outlasts = !selection.selected.resources.containers.is_empty() || docker.summaries().await?.iter().any(|held| is_lasting(held.labels.as_ref()));
                docker.ensure_network(if outlasts { bridge } else { own.project.network() }).await?;
            }
            claim.settle_interrupted(docker, Some(&document.apps)).await?;
        }
        let observed = docker.observe().await?;
        let forgetting = claim.update(|state| state.forget_gone(&observed, |_| true));
        forgetting.await?.into_iter().for_each(|volume| tracing::warn!(volume, "the volume is gone with its data, so what kept it there starts empty"));
        drop(self.observed.set(observed));
        match lease {
            Some(_) => self.remove_undeclared().await,
            None => Ok(()),
        }
    }

    async fn remove_undeclared(&self) -> Result<(), DeploymentError> {
        let (state, (Engine { docker, .. }, observed)) = (self.claimed.state(), self.engine()?);
        let LocalEnvironment { context, selection, .. } = self.environment;
        let known = selection.declared.resources.containers.iter().flat_map(Container::names).collect::<BTreeSet<_>>();
        let undeclared = observed.listed.iter().filter(|container| {
            let labels = container.labels.as_ref();
            let component = Component::read(labels).filter(|_| docker.project.owns(labels) && labelled(labels, Label::Session).is_none());
            matches!(component, Some(Component::Container(id)) if !known.contains(id.name()) && state.protection(&Address::from(&id)).is_none())
        });
        docker.remove_owned(undeclared.filter_map(|container| container.id.as_deref())).await?;
        self.runtime()?.clear(|owner| context.document.apps.iter().all(|app| app.names().all(|known| known != owner))).await
    }

    // --- [DAEMONS]

    async fn supervise(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, values) = (self.claimed.state(), self.environment.values());
        let (services, wanted, unfilled) = self.environment.daemons()?;
        let declared = &self.environment.selection.selected.resources.daemons;
        let deferred = declared.iter().filter(|daemon| values.is_bound(daemon)).map(|daemon| Address::from(&daemon.id));
        let excluded = deferred.chain(unfilled.iter().map(|(owner, _)| owner.clone())).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let is_included = |daemon: &Id<{ Kind::Daemon }>| {
            let address = Address::from(daemon);
            !excluded.contains(&address) && self.environment.is_ours(&state, &address)
        };
        services.reconcile(&wanted, &is_included, None).await?;
        iter::zip(declared, &wanted).filter(|(daemon, _)| is_included(&daemon.id)).for_each(|(daemon, service)| {
            let address = Address::from(&daemon.id);
            step.settle_part(&address, services.daemon(service, daemon, state.secrets::<work::machines::Daemon>(&address)));
            daemon.schedule.is_none().then(|| self.report(&address, Serving { source: None, container: None, ports: Vec::new(), restarts: 0 }));
        });
        Ok(())
    }

    async fn daemon(&self, owner: &Address, daemon: &daemon::Daemon<Scope>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claimed.state();
        let (services, declared, _) = self.environment.daemons()?;
        let inputs = self.environment.values().daemon(daemon).resolve(&self.environment.daemon_values(daemon, &state))?;
        services.bind(declared, daemon, inputs, state.secrets::<work::machines::Daemon>(owner)).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (Engine { docker, daemon, .. }, observed) = self.engine()?;
        let (selection, docker) = (&self.environment.selection, &docker.clone().with(|docker| docker.observed(self.environment.run.observer(&step.change.address))));
        let state = self.claimed.state();
        let kept = self.environment.kept_containers(&state, &self.environment.exchange(&state, |server| self.environment.runs(observed, server)).await);
        let services = Services { kept: &kept, ..self.environment.services(docker, daemon, &self.inputs.files.schemas) };
        Claimed::new(&services, self.claimed.claim).serve(observed, step, &selection.selected.dependencies).await?;
        Box::pin(self.claimed.settle_copy()).await?;
        if matches!(selection.scope, environment::Scope::Session(_)) {
            self.claimed.await_data(BTreeSet::new()).await?;
        }
        let values = self.environment.values();
        let continuous = selection.selected.resources.containers.iter().filter(|container| !container.run.is_task() && !values.container(container).is_deferred());
        DeploymentError::settled(continuous.map(|container| self.reach(docker, container))).await
    }

    async fn container(&self, container: &Container, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (Engine { docker, daemon, .. }, _) = self.engine()?;
        let docker = &docker.clone().with(|docker| docker.observed(self.environment.run.observer(&step.change.address)));
        let inputs = self.environment.values().container(container).resolve(&self.environment.suppliers(Reader::Container, &self.claimed.state()))?;
        let services = self.environment.services(docker, daemon, &self.inputs.files.schemas);
        let outputs = Claimed::new(&services, self.claimed.claim).container(container, inputs, step, at_once).await?;
        self.reach(docker, container).await.map(|()| outputs)
    }

    async fn reach<K>(&self, docker: &Docker, container: &Container<K>) -> Result<(), DeploymentError> {
        let (address, unit) = (Address::from(&container.id), self.environment.project.container_name(container.id.name()));
        let Some(running) = docker.container(&unit).await?.filter(containers::Container::is_running) else { return Ok(()) };
        let endpoint = container.port.and_then(|port| Some((port, running.endpoint(port, IpAddr::is_loopback)?)));
        self.report(&address, Serving { ports: self.environment.publish(&address, &running.id, endpoint).await?, ..Serving::from(&running) });
        let own = endpoint.and_then(|(_, target)| Some((address, NonZero::new(target.port())?)));
        Ok(self.claimed.claim.update(|state| state.checkout.as_mut().map_or((), |checkout| checkout.container_ports.extend(own))).await?)
    }

    // --- [CONTENTS]

    async fn contents(&self, name: &Name, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (address, claim, (Engine { docker, daemon, .. }, _)) = (&step.change.address, self.claimed.claim, self.engine()?);
        let instance = self.environment.instances().iter().find(|instance| instance.name() == name).ok_or_else(|| DeploymentError::unplanned(name))?;
        let exchange = self.exchange().await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            if result.is_err() || !exchange.moves(owner) {
                step.settle_part(owner, result.map(|()| Outputs::default()));
            }
        };
        let is_partial = matches!(self.environment.selection.scope, environment::Scope::Session(Some(_)) | environment::Scope::Data(_))
            || instance.shares.iter().any(|share| self.inputs.files.unread.contains_key(&share.owner));
        let retirement = if is_partial { Retirement::Deferred } else { Retirement::Due };
        let services = self.environment.services(docker, daemon, &self.inputs.files.schemas);
        Claimed::new(&services, claim).contents(name, &exchange, retirement, Some(&settled)).await?;
        if retirement == Retirement::Due {
            self.claimed.end_former_logins(instance, &exchange).await?;
            Box::pin(self.claimed.discard_moved_databases(name)).await?;
        }
        let ports = claim.state().services.published(name, None);
        let ports = ports.into_iter().map(|(port, native)| Published { port, host: (Ipv4Addr::LOCALHOST, native.get()).into(), url: None }).collect();
        let running = docker.container(&self.environment.project.container_name(name)).await?.filter(containers::Container::is_running);
        if let Some(running) = running {
            self.report(address, Serving { ports, ..Serving::from(&running) });
        }
        Ok(())
    }

    async fn bind(&self, address: &Address) -> Result<(), DeploymentError> {
        let Some(bound) = self.environment.external().find(|bound| bound.address == *address) else { return Ok(()) };
        let state = self.claimed.state();
        Box::pin(bound.resolve(self.environment, &self.environment.suppliers(Reader::Program, &state))?.settle(self.docker(), &self.inputs.files.schemas, &state)).await
    }

    // --- [MESSAGES]

    async fn exchange(&self) -> Arc<MessageExchange> {
        let mut read = self.exchange.lock().await;
        let is_whole = |exchange: &Arc<MessageExchange>| !self.environment.instances().iter().any(|instance| exchange.is_unread(instance.name()));
        let exchange = match read.take().filter(is_whole) {
            Some(exchange) => exchange,
            None => Arc::new(self.environment.exchange(&self.claimed.state(), |_| true).await),
        };
        Arc::clone(read.insert(exchange))
    }

    async fn relay(&self) -> Result<(), DeploymentError> {
        let (state, exchange) = (self.claimed.state(), self.exchange().await);
        let relayed = exchange.relayed(|_| true, &unrelayed(&state))?;
        let relay = Relay::new(&relayed, &state.services, |server| loopback(&state.services, server, None))?;
        *self.relays.lock() = Some(relay.map_or(Ok(Vec::new()), |relay| relay.start())?);
        Ok(())
    }

    // --- [APPS]

    async fn process(&self, app: &Name, name: &Name, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = self.environment.require::<App>(app)?;
        let process = app.process(name).ok_or_else(|| DeploymentError::unplanned(name))?;
        let image = self.environment.image(self.inputs, &ProcessReference { app: app.id.clone(), process: name.clone() });
        let image = image.ok_or_else(|| step.refused(Fault::Unfinished(Pending::Stopped)));
        let launching = Launching { app, name, process };
        step.unless_drained(self.expose_receiver(app)).await?;
        match &process.run {
            Trigger::Continuous => Box::pin(self.launch(step, launching, image?)).await.map(|()| Outputs::default()),
            Trigger::Release | Trigger::Seed(_) => Box::pin(self.run(step, launching, image)).await,
            Trigger::Schedule(_) | Trigger::Manual => {
                let registered = step.bounded(async { self.runtime()?.deferred(&self.version(launching, image?.1)?) }).await?;
                registered.map(|registration| Outputs::confidential::<workloads::Process>(None, Some(registration)))
            }
        }
    }

    fn runtime(&self) -> Result<DockerRuntime<'_>, DeploymentError> {
        let (Engine { own, daemon, .. }, observed) = self.engine()?;
        let continuous = self.environment.selection.declared.processes.iter().filter(|run| !run.trigger.is_task());
        Ok(DockerRuntime {
            docker: own.clone(),
            daemon,
            observed,
            claim: self.claimed.claim,
            origin: self.environment.origin(),
            declared: continuous.map(|run| process_name(&own.project, &run.process, None)).collect(),
            restart: self.environment.connections.as_ref().map_or(RestartPolicyNameEnum::UNLESS_STOPPED, |_| RestartPolicyNameEnum::NO),
            ..
        })
    }

    fn version(&self, Launching { app, name, process }: Launching<'_>, image: &Runnable) -> Result<Version, DeploymentError> {
        let state = self.claimed.state();
        let origin = self.environment.lease.as_ref().map_or(Origin::Checkout, |lease| Origin::Session { id: lease.session.id, revision: self.inputs.files.revision.clone() });
        let suppliers = self.environment.app_values(app, &state);
        let run = Run::of(app, ProcessReference { app: app.id.clone(), process: name.clone() }, process);
        Version::new(suppliers.values, app, run, image.clone(), origin, &suppliers, None)
    }

    async fn expose_receiver(&self, app: &App) {
        let is_exporting = self.environment.telemetry().is_none() && !matches!(app.source, Source::Files(_));
        let Some(lease) = self.environment.lease.as_ref().filter(|_| is_exporting) else { return };
        if let Err(failure) = lease.perform(SessionAction::Expose).await {
            tracing::warn!(error = %failure, "containers cannot reach the telemetry of this session");
        }
    }

    async fn withdraw(&self, name: &str) -> Result<(), DeploymentError> {
        let (docker, claim) = (&self.engine()?.0.own, self.claimed.claim.id().to_string());
        docker.replacements().await?;
        match docker.container(name).await?.filter(|container| labelled(container.labels(), WorkloadLabel::Claim) == Some(claim.as_str())) {
            Some(own) => Ok(docker.withdraw(&own.id).await?),
            None => Ok(()),
        }
    }

    async fn launch(&self, step: &Step<'_, Infrastructure, DeploymentError>, launching: Launching<'_>, (Build { source, superseded, .. }, image): (&Build, &Runnable)) -> Result<(), DeploymentError> {
        let (runtime, docker, version) = (self.runtime()?, &self.engine()?.0.own, self.version(launching, image)?);
        let version = Version { run: Run { entry: launching.process.develop.clone().or(version.run.entry), ..version.run }, ..version };
        let Some(started) = step.bounded(superseded.run_until_cancelled(Box::pin(runtime.start(&version)))).await? else {
            step.bounded(Box::pin(self.withdraw(&process_name(&docker.project, &version.run.process, None)))).await??;
            return Ok(step.unless_drained(pending()).await?);
        };
        let started = started?;
        let address = &step.change.address;
        let serving = async {
            let endpoint = version.run.port.and_then(|port| Some((port, started.endpoint(port, IpAddr::is_loopback)?)));
            let ports = match self.environment.publish(address, &started.id, endpoint).await {
                Err(failure) => return DeploymentError::cleaned(Err(failure), docker.withdraw(&started.id).await.map_err(DeploymentError::from)),
                Ok(ports) => ports,
            };
            self.report(address, Serving { source: source.digest.clone(), container: Some(started.id.clone()), ports, restarts: 0 });
            Ok::<_, DeploymentError>(docker.settle(&started.id, Handover::Complete).await?)
        };
        step.bounded(serving).await?
    }

    async fn run(
        &self,
        step: &mut Step<'_, Infrastructure, DeploymentError>,
        launching: Launching<'_>,
        image: Result<(&Build, &Runnable), ChangeError<Address>>,
    ) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = step.change.address.clone();
        let last = self.claimed.state().last_runs.get(&address).cloned();
        let source = image.as_ref().ok().and_then(|(build, _)| build.source.digest.clone());
        let runtime = async |_: Option<&ComputeTarget>| Ok::<Box<dyn Runtime>, DeploymentError>(Box::new(self.runtime()?));
        let version = async |_: &dyn Runtime| self.version(launching, image?.1);
        let outputs = Box::pin(self.claimed.claim.run_task(launching.app, runtime, self.purpose(&address, launching, last.as_ref()), version, step)).await?;
        if let Some(Some(run)) = outputs.values_of::<workloads::Process>()
            && last.as_ref() != Some(run)
        {
            self.environment.run.progressed(Progress::Current { address, current: Current::Completed { source } });
        }
        Ok(outputs)
    }

    async fn purpose(&self, address: &Address, Launching { app, name, process }: Launching<'_>, last: Option<&TaskRun>) -> Result<Purpose, DeploymentError> {
        let (state, inputs) = (self.claimed.state(), self.inputs.task(address));
        if let (None, Some(last)) = (inputs, last) {
            return Ok(last.purpose.clone());
        }
        let key = state.key().ok_or(DeploymentError::unresolved("keys of the checkout's state"))?;
        let shares = data_shares(&self.environment.selection.declared.dependencies, self.environment.instances(), address);
        let data = data_identity(&state, shares, |_| Ok(Some(&self.engine()?.0.docker))).await?;
        let variables = self.environment.values().process(app, name).specification(&key)?;
        Ok(Purpose::Release { contents: sealed(&key, &(process, variables, inputs))?, data })
    }
}
