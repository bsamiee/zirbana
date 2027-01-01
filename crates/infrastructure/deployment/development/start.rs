use core::future::pending;
use core::net::{IpAddr, Ipv4Addr};
use core::num::NonZero;
use core::{iter, mem};
use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock, nonpoison::Mutex};

use bollard::models::RestartPolicyNameEnum;
use futures::future::OptionFuture;
use oci_spec::image::Digest;
use zirbana::app::App;
use zirbana::app::process::{AppProcess, Trigger};
use zirbana::app::source::Source;
use zirbana::container::Container;
use zirbana::daemon;
use zirbana::declaration::{Listed, Lookup};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget};
use zirbana_docker::containers;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::replacement::Handover;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_machine::Machine;
use zirbana_placement::resources::{Resources, Run};
use zirbana_postgres::databases::Retirement;
use zirbana_provisioning::errors::{Fault, Pending};
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::Scope;

use super::builds::Build;
use super::cleanup;
use super::environment::{self, Attempt, Inputs, Lease, LocalEnvironment};
use super::graph::here;
use super::sessions::SessionAction;
use super::values::Reader;
use crate::DeploymentError;
use crate::application::container::DockerRuntime;
use crate::application::image::Runnable;
use crate::application::task::{data_identity, data_shares};
use crate::application::{Origin, Runtime, Version};
use crate::changes::execution::{Executed, Executor};
use crate::containers::volumes;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{Component, WorkloadLabel, labelled, process_name};
use crate::host::progress::{Current, Progress, Published, Serving};
use crate::machines::bootstrap::install;
use crate::machines::daemons::manager;
use crate::operator::{Claimed, Context};
use crate::releases::Outcome;
use crate::services::hosts::{Services, settle};
use crate::services::postgres::queues::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, finish};
use crate::state::checkouts::CheckoutDocker;
use crate::state::sealed;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{Purpose, TaskRun};
use crate::state::work::{Infrastructure, workloads};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: ProjectClient,
    own: ProjectClient,
    daemon: Daemon,
}

struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claimed: Claimed<'run, Context<'run>>,
    inputs: &'run Inputs,
    engine: OnceLock<Engine>,
    observed: OnceLock<Observation>,
    exchange: tokio::sync::Mutex<Option<Arc<MessageExchange>>>,
    relays: Mutex<Option<Vec<OutboxRelay>>>,
}

impl Starting<'_> {
    async fn perform(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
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
            Some(StepKind::Daemon(name)) if let Some(daemon) = daemons.find(name).filter(|daemon| values.is_bound(daemon)) => return step.bounded(Box::pin(self.daemon(daemon))).await?,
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
        claim.state().checkout.as_ref().map_or(Ok(()), |checkout| checkout.require(Some(&daemon.id)))?;
        let reached = CheckoutDocker::reached(docker, daemon.id.clone())?;
        claim.update(|state| state.checkout.iter_mut().for_each(|checkout| checkout.docker = Some(reached.clone()))).await?;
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
        let (state, observed) = (claim.state(), self.observed.get_or_init(|| observed));
        let Some(_) = lease else { return Ok(()) };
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

    async fn supervise(&self, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let (state, values) = (self.claimed.state(), self.environment.values());
        let (services, wanted, unfilled) = self.environment.daemons()?;
        let declared = &self.environment.selection.selected.resources.daemons;
        let deferred = declared.iter().filter(|daemon| values.is_bound(daemon)).map(|daemon| Address::from(&daemon.id));
        let excluded = deferred.chain(unfilled.iter().map(|(owner, _)| owner.clone())).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let includes = |owner: &Address| !excluded.contains(owner) && self.environment.is_ours(&state, owner);
        services.reconcile(&wanted, &|unit| unit.owner(None).as_ref().is_some_and(includes), None).await?;
        iter::zip(declared, &wanted).map(|(daemon, service)| (Address::from(&daemon.id), daemon, service)).filter(|(address, ..)| includes(address)).for_each(|(address, daemon, service)| {
            step.settle_part(&address, services.daemon(service, daemon, &state));
            daemon.schedule.is_none().then(|| self.report(&address, Serving { source: None, container: None, ports: Vec::new(), restarts: 0 }));
        });
        Ok(())
    }

    async fn daemon(&self, daemon: &daemon::Daemon<Scope>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claimed.state();
        let (services, declared, _) = self.environment.daemons()?;
        let inputs = self.environment.values().daemon(daemon).resolve(&self.environment.daemon_values(daemon, &state))?;
        services.bind(declared, daemon, inputs, &state).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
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

    async fn container(&self, container: &Container, step: &Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (Engine { docker, daemon, .. }, _) = self.engine()?;
        let docker = &docker.clone().with(|docker| docker.observed(self.environment.run.observer(&step.change.address)));
        let inputs = self.environment.values().container(container).resolve(&self.environment.suppliers(Reader::Container, &self.claimed.state()))?;
        let services = self.environment.services(docker, daemon, &self.inputs.files.schemas);
        let outputs = Claimed::new(&services, self.claimed.claim).container(container, inputs, step, async |_: &[containers::Container]| Ok::<_, DockerError>(())).await?;
        self.reach(docker, container).await.map(|()| outputs)
    }

    async fn reach<K>(&self, docker: &Docker, container: &Container<K>) -> Result<(), DeploymentError> {
        let (address, unit) = (Address::from(&container.id), self.environment.project.container_name(container.id.name()));
        let Some(running) = docker.container(&unit).await?.filter(containers::Container::is_running) else { return Ok(()) };
        let own = self.publish(&address, &running, container.port, None).await?.map(|port| (address, port));
        Ok(self.claimed.claim.update(|state| state.checkout.as_mut().map_or((), |checkout| checkout.container_ports.extend(own))).await?)
    }

    async fn publish(&self, address: &Address, running: &containers::Container, port: Option<NonZero<u16>>, source: Option<Digest>) -> Result<Option<NonZero<u16>>, DeploymentError> {
        let LocalEnvironment { lease, recorded, .. } = self.environment;
        let endpoint = port.and_then(|port| Some((port, running.endpoint(port, IpAddr::is_loopback)?)));
        let led = lease.as_ref().zip(self.environment.endpoints(recorded.checkout.as_ref()).remove(address));
        let published = match (endpoint, led) {
            (Some((port, target)), Some((lease, served))) if let Some(host) = served.local.address() => {
                let published = Published { port, host, url: served.url() };
                lease.lead(address, &running.id, target, published.clone()).await?;
                Some(published)
            }
            (endpoint, _) => endpoint.map(|(port, host)| Published { port, host, url: None }),
        };
        self.report(address, Serving { source, ports: published.into_iter().collect(), ..Serving::from(running) });
        Ok(endpoint.and_then(|(_, target)| NonZero::new(target.port())))
    }

    // --- [CONTENTS]

    async fn contents(&self, name: &Name, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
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
        Box::pin(bound.resolve(self.environment, &self.environment.suppliers(Reader::Program, &state))?.settle(self.engine.get().map(|engine| &engine.docker), &self.inputs.files.schemas, &state))
            .await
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
        *self.relays.lock() = Some(Relay::local(&exchange, &state.unrelayed(), &state.services)?);
        Ok(())
    }

    // --- [APPS]

    async fn process(&self, app: &Name, name: &Name, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let app = self.environment.require::<App>(app)?;
        let process = app.process(name).ok_or_else(|| DeploymentError::unplanned(name))?;
        let run = Run::of(process, None);
        let image = self.environment.image(self.inputs, &run.process).ok_or_else(|| step.refused(Fault::Unfinished(Pending::Stopped)));
        let receiver = self.environment.lease.as_ref().filter(|_| self.environment.telemetry().is_none() && !matches!(app.source, Source::Files(_)));
        let exposing = OptionFuture::from(receiver.map(|lease| lease.perform(SessionAction::Expose)));
        if let Some(Err(failure)) = step.unless_drained(exposing).await? {
            tracing::warn!(error = %failure, "containers cannot reach the telemetry of this session");
        }
        let version = |image: &Runnable| {
            let (state, lease) = (self.claimed.state(), self.environment.lease.as_ref());
            let origin = lease.map_or(Origin::Checkout, |lease| Origin::Session { id: lease.session.id, revision: self.inputs.files.revision.clone() });
            let (run, suppliers) = (Run { entry: process.develop.clone().or(run.entry), ..run }, self.environment.app_values(app, &state));
            Version::new(suppliers.values, app, run, image.clone(), origin, &suppliers, None)
        };
        match &process.run {
            Trigger::Continuous => {
                let (build, image) = image?;
                Box::pin(self.launch(step, build, version(image)?)).await.map(|()| Outputs::default())
            }
            Trigger::Release | Trigger::Seed(_) => {
                let (address, state) = (step.change.address.clone(), self.claimed.state());
                let (last, source) = (state.last_runs.get(&address), image.as_ref().ok().and_then(|(build, _)| build.source.digest.clone()));
                let runtime = async |_: Option<&ComputeTarget>| Ok::<Box<dyn Runtime>, DeploymentError>(Box::new(self.runtime()?));
                let (purpose, version) = (self.purpose(&address, process, last), async |_: &dyn Runtime| version(image?.1));
                let outputs = Box::pin(self.claimed.claim.run_task(app, runtime, purpose, version, step)).await?;
                if let Some(Some(run)) = outputs.values_of::<workloads::Process>()
                    && last != Some(run)
                {
                    self.environment.run.progressed(Progress::Current { address, current: Current::Completed { source } });
                }
                Ok(outputs)
            }
            Trigger::Schedule(_) | Trigger::Manual => {
                let registered = step.bounded(async { self.runtime()?.deferred(&version(image?.1)?) }).await?;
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

    async fn launch(&self, step: &Step<'_, Infrastructure>, Build { source, superseded, .. }: &Build, version: Version) -> Result<(), DeploymentError> {
        let (runtime, docker) = (self.runtime()?, &self.engine()?.0.own);
        let Some(started) = step.bounded(superseded.run_until_cancelled(Box::pin(runtime.start(&version)))).await? else {
            let withdrawing = async {
                let (name, claim) = (process_name(&docker.project, &version.run.process, None), self.claimed.claim.id().to_string());
                docker.replacements().await?;
                let own = docker.container(&name).await?.filter(|container| labelled(container.labels(), WorkloadLabel::Claim) == Some(claim.as_str()));
                OptionFuture::from(own.as_ref().map(|own| docker.withdraw(&own.id))).await.transpose().map(drop)
            };
            step.bounded(Box::pin(withdrawing)).await??;
            return Ok(step.unless_drained(pending()).await?);
        };
        let started = started?;
        let serving = async {
            match self.publish(&step.change.address, &started, version.run.port, source.digest.clone()).await {
                Err(failure) => DeploymentError::cleaned(Err(failure), docker.withdraw(&started.id).await.map_err(DeploymentError::from)),
                Ok(_) => Ok(docker.settle(&started.id, Handover::Complete).await?),
            }
        };
        step.bounded(serving).await?
    }

    async fn purpose(&self, address: &Address, process: AppProcess<'_>, last: Option<&TaskRun>) -> Result<Purpose, DeploymentError> {
        let (state, inputs) = (self.claimed.state(), self.inputs.task(address));
        if let (None, Some(last)) = (inputs, last) {
            return Ok(last.purpose.clone());
        }
        let key = state.key().ok_or(DeploymentError::unresolved("keys of the checkout's state"))?;
        let shares = data_shares(&self.environment.selection.declared.dependencies, self.environment.instances(), address);
        let data = data_identity(&state, shares, |_| Ok(Some(&self.engine()?.0.docker))).await?;
        let variables = self.environment.values().process(process.app, process.name).specification(&key)?;
        Ok(Purpose::Release { contents: sealed(&key, &(process.process, variables, inputs))?, data })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl LocalEnvironment<'_> {
    pub(super) async fn perform(&self, claimed: &Claimed<'_, Context<'_>>, graph: Graph<Infrastructure>, inputs: &Inputs, attempt: &mut Attempt) {
        let runtime = here(StepKind::Runtime);
        let (graph, refused) = attempt.history.resume(graph, |address| *address == runtime);
        let starting = Starting { environment: self, claimed: *claimed, inputs, engine: OnceLock::new(), observed: OnceLock::new(), exchange: tokio::sync::Mutex::default(), relays: Mutex::default() };
        claimed.claim.begin(claimed.claim.id(), None);
        let engines = || starting.engine.get().map(|engine| engine.docker.docker.clone()).into_iter().collect::<Vec<_>>();
        let executor = Executor { claimed: *claimed, drain: Some(inputs.superseded.clone()), lost: self.lease.as_deref().map(Lease::lost), engines: &engines, .. };
        let executing = executor.execute(graph, async |step| match refused.get(&step.change.address) {
            Some(refusal) => Err(refusal.clone()),
            None => Box::pin(starting.perform(step)).await.map_err(|failure| self.located(failure)),
        });
        let Executed { execution, ended } = executing.await;
        attempt.history.record(&execution, |error| (!error.class().is_transient()).then(|| error.clone()));
        let unfinished = execution.unfinished.into_iter().map(|(address, unfinished)| (address, unfinished.into())).collect();
        attempt.outcome = Outcome { unfinished, failures: ended.into_iter().collect(), ..Outcome::default() };
        attempt.state = claimed.state();
        let former = starting.relays.into_inner().map(|started| mem::replace(&mut attempt.relays, started));
        let finished = finish(former.unwrap_or_default(), Ok(())).await;
        finished.unwrap_or_else(|failure| tracing::warn!(error = %failure, "could not end what delivered messages before the edit"));
    }
}
