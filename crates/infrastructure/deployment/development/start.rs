use core::future::pending;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::error::Report;
use std::sync::{Arc, nonpoison::Mutex};

use bollard::models::{Network, RestartPolicyNameEnum};
use futures::future::{OptionFuture, join_all};
use jiff::Timestamp;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Process, Trigger};
use zirbana::app::source::Source;
use zirbana::container::{self, Container};
use zirbana::daemon::{self, Supervision};
use zirbana::declaration::Lookup;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::{plan::at_once, replacement::Handover};
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_machine::Machine;
use zirbana_placement::resources::Resources;
use zirbana_provisioning::execution::Step;
use zirbana_provisioning::outputs::Outputs;
use zirbana_service_manager::supervision::{Restart, Scope, Start};
use zirbana_telemetry::TelemetryServer;

use super::builds::{Image, Prepared};
use super::cleanup;
use super::environment::{self, Inputs, Lease, LocalEnvironment, Reached};
use super::sessions::RelayRequest;
use crate::DeploymentError;
use crate::application::Version;
use crate::application::configuration::{self, Origin};
use crate::application::container::{DockerRuntime, Started};
use crate::application::task::{Task, data_identity, data_shares};
use crate::containers::volumes;
use crate::continuity::recovery::unrelayed;
use crate::definition::values::Reader;
use crate::errors::unsupported_by;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{Component, TELEMETRY_ALIAS, WorkloadLabel, labelled, process_name};
use crate::host::progress::{Current, Progress, Published, Serving};
use crate::machines::bootstrap::install;
use crate::machines::daemons::manager;
use crate::operator::{Claimed, Context};
use crate::services::hosts::{Services, durable};
use crate::services::operations::settle;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::{Relay, loopback};
use crate::state::sealed;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::{ProcessOutputs, Purpose};
use crate::state::work::{self, Infrastructure, workloads};

// --- [TYPES] ---------------------------------------------------------------------------

struct Engine {
    docker: ProjectClient,
    own: ProjectClient,
    daemon: Daemon,
    observed: Observation,
}

#[derive(Clone, Copy)]
struct Launching<'run> {
    app: &'run App,
    name: &'run Name,
    process: &'run Process,
    prepared: &'run Prepared,
}

pub(super) struct Starting<'run> {
    environment: &'run LocalEnvironment<'run>,
    claimed: Claimed<'run, Context<'run>>,
    inputs: &'run Inputs,
    reached: OnceCell<Option<(ProjectClient, Daemon)>>,
    engine: OnceCell<Engine>,
    exchange: tokio::sync::Mutex<Option<Arc<MessageExchange>>>,
    relays: Mutex<Option<Vec<OutboxRelay>>>,
}

impl<'run> Starting<'run> {
    pub(super) fn new(environment: &'run LocalEnvironment<'run>, claimed: Claimed<'run, Context<'run>>, inputs: &'run Inputs) -> Result<Self, DeploymentError> {
        let connecting = environment
            .lease
            .as_ref()
            .map(|Lease { reached: Reached { docker, daemon, .. }, .. }| Ok::<_, DeploymentError>(Some((environment.client(Docker::connect(docker.host().clone())?)?, daemon.clone()))));
        Ok(Self { environment, claimed, inputs, reached: OnceCell::new_with(connecting.transpose()?), engine: OnceCell::new(), exchange: tokio::sync::Mutex::default(), relays: Mutex::default() })
    }

    pub(super) async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let change = step.change;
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
                let volume = volumes.find(name).ok_or_else(|| missing(name))?;
                let Engine { docker, observed, .. } = self.engine()?;
                let declaration = volumes::Declaration { docker, observed, volume, request: step.request.id, on: None, machine: &Machine::LOCAL, home: self.environment.home() };
                step.bounded(Box::pin(declaration.provide(self.claimed.claim))).await?
            }
            Some(StepKind::Container(name)) if let Some(container) = containers.find(name).filter(|container| values.container(container).is_deferred()) =>
                return step.bounded(Box::pin(self.container(container, step))).await?,
            Some(StepKind::Daemon(name)) if let Some(daemon) = daemons.find(name).filter(|daemon| values.is_bound(daemon)) =>
                return step.bounded(Box::pin(self.daemon(&change.address, daemon))).await?,
            Some(StepKind::Server(_)) => step.bounded(Box::pin(self.contents(step))).await?,
            Some(StepKind::Share(address)) => step.bounded(Box::pin(self.bind(address))).await?,
            Some(StepKind::Release(app)) => {
                let app = self.environment.document.apps.find(app).ok_or_else(|| missing(app))?;
                step.bounded(self.retire(|owner| app.names().any(|known| known == owner))).await?
            }
            Some(StepKind::Process(app, name)) => return self.process(app, name, step).await,
            Some(StepKind::Container(_) | StepKind::Daemon(_) | StepKind::ServerRuntime(_) | StepKind::Queue(_)) => Ok(()),
            _ => Err(unsupported_by(&self.environment.name(), format!("has no step for `{}`", change.address))),
        };
        performed.map(|()| Outputs::default())
    }

    pub(super) fn docker(&self) -> Option<&ProjectClient> { self.reached.get()?.as_ref().map(|(docker, _)| docker) }

    pub(super) fn into_relays(self) -> Option<Vec<OutboxRelay>> { self.relays.into_inner() }

    fn engine(&self) -> Result<&Engine, DeploymentError> { self.engine.get().ok_or_else(|| missing("a local Docker engine")) }

    fn report(&self, address: &Address, serving: Serving) { self.environment.run.progressed(Progress::Current { address: address.clone(), current: Current::Serving(serving) }); }

    // --- [ENGINE]

    async fn install(&self) -> Result<(), DeploymentError> {
        let host = self.environment.host;
        install(&manager(Machine::LOCAL, &host.home), &host.engine.own_release().await?, &self.environment.scopes()).await
    }

    async fn prepare(&self) -> Result<(), DeploymentError> {
        let LocalEnvironment { context, .. } = self.environment;
        let (document, project, claim) = (context.document, &context.project, self.claimed.claim);
        let reaching = async || {
            let engine = LocalEngine::find(context.home())?;
            let reached = if self.environment.needs_docker() { engine.start(context.run, Some(context)).await.map(Some) } else { engine.observe().await }?;
            reached.map(|(docker, daemon)| Ok::<_, DeploymentError>((context.client(docker)?, daemon))).transpose()
        };
        let Some((docker, daemon)) = self.reached.get_or_try_init(reaching).await?.clone() else { return Ok(()) };
        let docker = claim.fenced(docker);
        let owner = self.environment.lease.as_ref().map(|lease| lease.reached.owner.clone());
        let own = docker.project(&Project { owner, ..project.clone() }, docker.concurrency);
        let checkout = claim.state().checkout.clone().map(|checkout| checkout.bound(&docker, &daemon)).transpose()?;
        let binding = claim.update(|state| {
            state.checkout = checkout;
            Ok::<_, DeploymentError>(())
        });
        binding.await?;
        self.claimed.wake(&docker).await?;
        let runs_apps = !self.inputs.images.is_empty();
        let observed = docker.observe().await?;
        let recovering = (runs_apps && !observed.replacing().is_empty()).then(async || {
            own.recover(|_| true).await?;
            Ok::<_, DeploymentError>(docker.observe().await?)
        });
        let observed = OptionFuture::from(recovering).await.transpose()?.unwrap_or(observed);
        let joining = match self.environment.selection.selected.resources.containers.as_slice() {
            [] if durable(&observed).next().is_none() => &own.project,
            _ => project,
        };
        let absent = Some(joining.network()).filter(|own| runs_apps && joining.external_network.is_none() && observed.networks.iter().all(|network| network.name.as_ref() != Some(&own.name)));
        let creating = absent.map(async |own| {
            let id = docker.ensure_network(own.clone()).await?;
            Ok::<_, DockerError>(Network { id: Some(id), name: Some(own.name), labels: own.labels, ..Network::default() })
        });
        let joined = OptionFuture::from(creating).await.transpose()?;
        let observed = Observation { networks: observed.networks.into_iter().chain(joined).collect(), ..observed };
        let forgetting = claim.update(|state| Ok::<_, DeploymentError>(state.forget_gone(&observed, |_| true)));
        forgetting.await?.into_iter().for_each(|volume| tracing::warn!(volume, "the volume is gone with its data, so what kept it there starts empty"));
        OptionFuture::from(runs_apps.then(|| claim.settle_interrupted(&docker, Some(&document.apps)))).await.transpose()?;
        drop(self.engine.set(Engine { docker, own, daemon, observed }));
        let is_leaving = |owner: &Name| document.apps.iter().all(|app| app.names().all(|known| known != owner));
        OptionFuture::from(self.environment.is_session().then(|| self.retire(is_leaving))).await.transpose().map(drop)
    }

    // --- [DAEMONS]

    async fn supervise(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (state, values) = (self.claimed.state(), self.environment.values());
        let (services, wanted, unfilled) = self.environment.daemons()?;
        let blocked = unfilled.iter().map(|(owner, _)| owner.clone()).collect::<BTreeSet<_>>();
        unfilled.into_iter().for_each(|(owner, error)| step.settle_part(&owner, Err(error)));
        let declared = &self.environment.selection.selected.resources.daemons;
        let deferred = declared.iter().filter(|daemon| values.is_bound(daemon)).map(|daemon| &daemon.id).collect::<BTreeSet<_>>();
        let is_included = |daemon: &Id<{ Kind::Daemon }>| {
            let address = Address::from(daemon);
            !deferred.contains(&daemon) && !blocked.contains(&address) && self.environment.is_ours(&state, &address)
        };
        services.reconcile(&wanted, &is_included, None).await?;
        iter::zip(declared, &wanted).filter(|(daemon, _)| is_included(&daemon.id)).for_each(|(daemon, service)| {
            let address = Address::from(&daemon.id);
            step.settle_part(&address, services.daemon(service, daemon, state.secrets::<work::machines::Daemon>(&address)));
            daemon.schedule.is_none().then(|| self.report(&address, Serving { source: None, container: None, ports: Vec::new(), restarts: 0, since: Timestamp::now() }));
        });
        Ok(())
    }

    async fn daemon(&self, owner: &Address, daemon: &daemon::Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, ()>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claimed.state();
        let (services, declared, _) = self.environment.daemons()?;
        let inputs = self.environment.values().daemon(daemon).resolve(&self.environment.daemon_values(daemon, &state))?;
        services.bind(declared, daemon, inputs, state.secrets::<work::machines::Daemon>(owner)).await
    }

    // --- [SERVICES]

    async fn serve(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let Some(Engine { docker, own, daemon, observed }) = self.engine.get() else { return Ok(()) };
        let (selection, docker) = (&self.environment.selection, &docker.clone().observed(self.environment.run.observer(&step.change.address)));
        self.inputs.files.refused(|owner| matches!(owner.root(), Segment::Instance(_))).for_each(|(owner, error)| settle(step, &owner, Err(error)));
        self.remove_undeclared(docker, observed).await?;
        let state = self.claimed.state();
        let kept = self.environment.kept_containers(&state, &self.environment.exchange(&state, |server| self.environment.runs(observed, server)).await);
        let requests = self.environment.requests(&self.inputs.files.schemas).0;
        let services = Services { session: own.project.owner.as_ref(), kept: &kept, ..self.environment.services(docker, daemon, requests) };
        let claimed = Claimed::new(&services, self.claimed.claim);
        let (started, ()) = tokio::join!(claimed.serve(observed, step, &selection.selected.dependencies), self.expose_receiver(self.environment.apps()));
        started?;
        Box::pin(self.claimed.settle_copy()).await?;
        if matches!(selection.scope, environment::Scope::Session(_)) && !self.claimed.state().awaited().is_empty() {
            self.claimed.await_data(BTreeSet::new()).await?;
        }
        let values = self.environment.values();
        let continuous = selection.selected.resources.containers.iter().filter(|container| container.run == container::Run::Continuous && !values.container(container).is_deferred());
        DeploymentError::all(join_all(continuous.map(|container| self.reach(docker, container))).await.into_iter().filter_map(Result::err))
    }

    async fn container(&self, container: &Container<Lifecycle<NonZero<u16>>, ()>, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Engine { docker, daemon, .. } = self.engine()?;
        let docker = &docker.clone().observed(self.environment.run.observer(&step.change.address));
        let inputs = self.environment.values().container(container).resolve(&self.environment.suppliers(Reader::Container, &self.claimed.state()))?;
        let services = self.environment.services(docker, daemon, Vec::new());
        let outputs = Claimed::new(&services, self.claimed.claim).container(container, inputs, step, at_once).await?;
        self.reach(docker, container).await.map(|()| outputs)
    }

    async fn reach<K>(&self, docker: &Docker, container: &Container<K>) -> Result<(), DeploymentError> {
        let (address, unit) = (Address::from(&container.id), self.environment.project.container_name(container.id.name()));
        let Some((serving, port)) = self.environment.reach(docker, &address, &unit).await? else { return Ok(()) };
        self.report(&address, serving);
        let recording = self.claimed.claim.update(|state| {
            state.checkout.iter_mut().for_each(|checkout| checkout.container_ports.extend(port.map(|port| (address.clone(), port))));
            Ok(())
        });
        recording.await
    }

    async fn remove_undeclared(&self, docker: &ProjectClient, observed: &Observation) -> Result<(), DeploymentError> {
        let (state, project) = (self.claimed.state(), &docker.project);
        let known = self.environment.selection.declared.resources.containers.iter().flat_map(Container::names).collect::<BTreeSet<_>>();
        let undeclared = observed.listed.iter().filter(|container| {
            let labels = container.labels.as_ref();
            let component = Component::read(labels).filter(|_| project.owns(labels) && labelled(labels, Label::Session).is_none());
            matches!(component, Some(Component::Container(id)) if !known.contains(id.name()) && self.environment.is_ours(&state, &Address::from(&id)))
        });
        Ok(docker.remove_owned(undeclared.filter_map(|container| container.id.as_deref())).await?)
    }

    // --- [CONTENTS]

    async fn contents(&self, step: &Step<'_, Infrastructure, DeploymentError>) -> Result<(), DeploymentError> {
        let (address, claim, Engine { docker, daemon, .. }) = (&step.change.address, self.claimed.claim, self.engine()?);
        let instance = self.environment.instances().iter().find(|instance| instance.address() == *address).ok_or_else(|| missing(address))?;
        let (exchange, name) = (self.exchange().await, instance.name());
        let settled = |owner: &Address, result: Result<(), DeploymentError>| {
            if result.is_err() || !exchange.moves(owner) {
                step.settle_part(owner, result.map(|()| Outputs::default()));
            }
        };
        let refused = self.inputs.files.refused(|owner| instance.shares.iter().any(|share| share.owner == *owner)).collect::<Vec<_>>();
        let retires = refused.is_empty() && !self.environment.is_partial();
        refused.into_iter().for_each(|(owner, error)| settled(&owner, Err(error)));
        let services = self.environment.services(docker, daemon, self.environment.requests(&self.inputs.files.schemas).0);
        let claimed = Claimed::new(&services, claim);
        claimed.contents(name, &exchange, retires, Some(settled)).await?;
        if retires {
            claimed.end_former_logins(name).await?;
            Box::pin(self.claimed.discard_moved_databases(name)).await?;
        }
        let ports = claim.state().services.member(name, None)?.member.ports.clone();
        let ports = ports.into_iter().map(|(port, native)| Published { port, host: (Ipv4Addr::LOCALHOST, native.get()).into(), url: None }).collect();
        let serving = self.environment.reach(docker, address, &self.environment.project.container_name(name)).await?;
        if let Some((serving, _)) = serving {
            self.report(address, Serving { ports, ..serving });
        }
        Ok(())
    }

    async fn bind(&self, address: &Address) -> Result<(), DeploymentError> {
        let Some(bound) = self.environment.external().find(|bound| bound.address == *address) else { return Ok(()) };
        DeploymentError::all(self.inputs.files.refused(|owner| owner == address).map(|(_, failure)| failure))?;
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
        let app = self.environment.document.apps.find(app).ok_or_else(|| missing(app))?;
        let (name, process) = app.processes().find(|(known, _)| *known == name).ok_or_else(|| missing(name))?;
        let Image { prepared, superseded } = self.environment.image(self.inputs, &ProcessReference { app: app.id.clone(), process: name.clone() }).ok_or_else(|| missing(name))?;
        let launching = Launching { app, name, process, prepared };
        step.unless_drained(self.expose_receiver([app])).await?;
        match &process.run {
            Trigger::Continuous => Box::pin(self.launch(step, launching, superseded)).await.map(|()| Outputs::default()),
            Trigger::Release | Trigger::Seed(_) => Box::pin(self.run(step, launching)).await,
            Trigger::Schedule(_) | Trigger::Manual => step.bounded(async { self.runtime()?.deferred(&self.version(launching)?) }).await?,
        }
    }

    fn runtime(&self) -> Result<DockerRuntime<'_>, DeploymentError> {
        let Engine { own, daemon, observed, .. } = self.engine()?;
        let continuous = self.environment.selection.declared.processes.iter().filter(|run| !run.trigger.is_task());
        Ok(DockerRuntime {
            docker: own.clone(),
            daemon,
            observed,
            claim: self.claimed.claim,
            origin: self.environment.origin(),
            machine: None,
            devices: None,
            addresses: BTreeSet::new(),
            declared: continuous.map(|run| process_name(&own.project, &run.process, None)).collect(),
            restart: self.environment.connections.as_ref().map_or(RestartPolicyNameEnum::UNLESS_STOPPED, |_| RestartPolicyNameEnum::NO),
        })
    }

    fn version<'held>(&self, Launching { app, name, process, prepared }: Launching<'held>) -> Result<Version<'held>, DeploymentError> {
        let state = self.claimed.state();
        let origin = self.environment.lease.as_ref().map_or(Origin::Checkout, |lease| Origin::Session { id: lease.session.id, revision: self.inputs.files.revision.clone() });
        let configuration = configuration::local(&self.environment.app_values(app, &state), app, (name, process), origin)?;
        Ok(Version::new(Cow::Borrowed(app), name, process, Cow::Borrowed(&prepared.image), configuration))
    }

    async fn expose_receiver<'app>(&self, apps: impl IntoIterator<Item = &'app App>) {
        let project = &self.environment.project;
        let is_exporting =
            !self.inputs.images.is_empty() && project.external_network.is_none() && self.environment.telemetry().is_none() && apps.into_iter().any(|app| !matches!(app.source, Source::Files(_)));
        let relaying = self.environment.lease.as_ref().filter(|_| is_exporting).map(async |lease| {
            let relay = RelayRequest { folder: project.folder.clone(), alias: TELEMETRY_ALIAS.to_owned(), port: TelemetryServer::PORT, target: lease.session.receiver.address };
            lease.addresses.relay(relay).await
        });
        let relayed = OptionFuture::from(relaying).await.transpose();
        relayed.map_or_else(|failure| tracing::warn!(error = %Report::new(failure), "containers cannot reach the telemetry of this session"), drop);
    }

    async fn withdraw(&self, name: &str) -> Result<(), DeploymentError> {
        let (docker, claim) = (&self.engine()?.own, self.claimed.claim.id().to_string());
        docker.replacements().await?;
        let own = docker.container(name).await?.filter(|container| labelled(container.labels(), WorkloadLabel::Claim) == Some(claim.as_str()));
        let withdrawing = own.map(async |container| docker.withdraw(&container.id).await);
        Ok(OptionFuture::from(withdrawing).await.transpose().map(drop)?)
    }

    async fn launch(&self, step: &Step<'_, Infrastructure, DeploymentError>, launching: Launching<'_>, superseded: &CancellationToken) -> Result<(), DeploymentError> {
        let Launching { process, prepared, .. } = launching;
        let (runtime, docker) = (self.runtime()?, &self.engine()?.own);
        let server = process.develop.clone().filter(|_| self.environment.connections.is_none()).map(|server| Process { entry: Some(server), ..process.clone() });
        let version = self.version(Launching { process: server.as_ref().unwrap_or(process), ..launching })?;
        let Some(started) = step.bounded(superseded.run_until_cancelled(Box::pin(runtime.start(&version)))).await? else {
            step.bounded(Box::pin(self.withdraw(&process_name(&docker.project, &version.run.process, None)))).await??;
            return Ok(step.unless_drained(pending()).await?);
        };
        let Started { id, endpoint } = started?;
        let address = &step.change.address;
        let serving = async {
            let directing = endpoint.map(|(port, target)| self.environment.publish(address, port, target));
            let directed = OptionFuture::from(directing).await.transpose();
            let withdrawing = directed.is_err().then(|| docker.withdraw(&id));
            let withdrawn = OptionFuture::from(withdrawing).await.transpose().map(drop).map_err(DeploymentError::from);
            let published = DeploymentError::cleaned(directed, withdrawn)?;
            self.report(address, Serving { source: Some(prepared.source.clone()), container: Some(id.clone()), ports: published.into_iter().collect(), restarts: 0, since: Timestamp::now() });
            Ok::<_, DeploymentError>(docker.settle(&id, Handover::Complete).await?)
        };
        step.bounded(serving).await?
    }

    async fn run(&self, step: &mut Step<'_, Infrastructure, DeploymentError>, launching: Launching<'_>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let Launching { app, process, prepared, .. } = launching;
        let (runtime, address, docker) = (self.runtime()?, step.change.address.clone(), &self.engine()?.docker);
        let last = self.claimed.state().last_runs.get(&address).cloned();
        let task = Task { runtime: &runtime, app, trigger: &process.run, last: last.clone() };
        let prepare = async { self.version(launching) };
        let outputs = Box::pin(task.run(|_| Ok(&docker.docker), self.purpose(&address, launching), prepare, step)).await?;
        if let Some(ProcessOutputs::Task(run)) = outputs.values_of::<workloads::Process>()
            && last.as_ref() != Some(run)
        {
            self.environment.run.progressed(Progress::Current { address, current: Current::Completed { source: Some(prepared.source.clone()) } });
        }
        Ok(outputs)
    }

    async fn purpose(&self, address: &Address, Launching { app, name, process, .. }: Launching<'_>) -> Result<Purpose, DeploymentError> {
        let state = self.claimed.state();
        let key = state.key().ok_or(DeploymentError::Unresolved("keys of the checkout's state"))?;
        let shares = data_shares(&self.environment.selection.declared.dependencies, self.environment.instances(), address);
        let data = data_identity(&state, shares, |_| Ok(Some(&self.engine()?.docker))).await?;
        let variables = self.environment.values().process(app, (name, process)).specification(&key)?;
        Ok(Purpose::Release { contents: sealed(&key, &(process, variables, self.inputs.task(address)))?, data })
    }

    async fn retire(&self, is_leaving: impl Fn(&Name) -> bool) -> Result<(), DeploymentError> { self.runtime()?.clear(is_leaving).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn missing(subject: &(impl ToString + ?Sized)) -> DeploymentError { DockerError::Missing { subject: subject.to_string() }.into() }
