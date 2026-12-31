use core::future::pending;
use core::net::{IpAddr, SocketAddr};
use core::num::NonZero;
use core::ops::Deref;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::container;
use zirbana::daemon;
use zirbana::errors::{Subject, grouped};
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_build::WorkingTree;
use zirbana_docker::containers::Container;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Owner, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_machine::Machine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::history::History;
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_service_manager::{Service, supervision};

use super::addresses::{Addresses, draw};
use super::builds::{Artifact, Files, Image};
use super::graph::{Reading, here};
use super::sessions::SessionKey;
use super::settings::Settings;
use super::start::Starting;
use super::telemetry::SessionValues;
use super::{cleanup, copies};
use crate::DeploymentError;
use crate::accounts::{Secrets, requirements};
use crate::application::workloads::Local;
use crate::changes::Protections;
use crate::changes::execution::{Executed, Executor};
use crate::continuity::copies::interrupted;
use crate::definition::disclosure::Kept;
use crate::definition::target::local_intent;
use crate::definition::values::{ConnectionSource, Connections, Endpoint, LocalValues, Reader};
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::host::progress::{Phase, Progress, Published, Serving};
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{ProjectServices, located, manager, trust};
use crate::network::connectivity::Connectivity;
use crate::operator::{Claimed, Context};
use crate::plan::inventory::Findings;
use crate::plan::report::Plan;
use crate::releases::{Applied, Outcome};
use crate::services::external::ExternalRequest;
use crate::services::hosts::{ServiceRequest, Services, Site};
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::finish;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::Snapshot;
use crate::state::checkouts::{Checkout, listening};
use crate::state::work::Infrastructure;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SELECTION]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    Installed,
    Session(Option<BTreeSet<Target>>),
    Data(BTreeSet<Address>),
}

impl Scope {
    fn select(&self, declared: &Intent<()>) -> Result<Intent<()>, DeploymentError> {
        match self {
            Self::Installed => Ok(Intent { processes: Vec::new(), ..declared.clone() }),
            Self::Session(None) => Ok(declared.clone()),
            Self::Session(Some(targets)) => Ok(declared.select(targets)?),
            Self::Data(owners) => Ok(declared.select(&owners.iter().cloned().map(Target::Component).collect())?),
        }
    }

    fn including(self, owners: impl Iterator<Item = Address>) -> Self {
        match self {
            Self::Session(Some(targets)) => Self::Session(Some(targets.into_iter().chain(owners.map(Target::Component)).collect())),
            Self::Data(data) => Self::Data(data.into_iter().chain(owners).collect()),
            whole @ (Self::Installed | Self::Session(None)) => whole,
        }
    }

    fn commands(&self) -> impl Iterator<Item = &Address> {
        let targets = if let Self::Session(targets) = self { targets.as_ref() } else { None };
        targets.into_iter().flatten().filter_map(|target| if let Target::Command(program) = target { Some(program) } else { None })
    }
}

pub(crate) struct Selection {
    pub(super) scope: Scope,
    pub(super) declared: Intent<()>,
    pub(crate) selected: Intent<()>,
}

// --- [ENGINE]

#[derive(Debug, Clone)]
pub(crate) struct Reached {
    pub docker: ProjectClient,
    pub daemon: Daemon,
    pub owner: Owner,
}

#[derive(Clone)]
pub(crate) struct Lease {
    pub(super) reached: Reached,
    pub(super) addresses: Arc<Addresses>,
    pub(super) session: SessionValues,
    lost: Shared<BoxFuture<'static, Arc<DeploymentError>>>,
}

impl Lease {
    pub(super) fn new(lost: impl Future<Output = DeploymentError> + Send + 'static, reached: Reached, addresses: Addresses, session: SessionValues) -> Self {
        Self { reached, addresses: Arc::new(addresses), session, lost: lost.map(Arc::new).boxed().shared() }
    }

    pub(super) fn lost(&self) -> BoxFuture<'static, DeploymentError> { self.lost.clone().map(DeploymentError::from).boxed() }
}

// --- [ATTEMPTS]

#[derive(Default)]
pub(super) struct Inputs {
    pub(super) files: Arc<Files>,
    pub(super) images: BTreeMap<Artifact, Image>,
    pub(super) unbuilt_tasks: BTreeSet<Address>,
    pub(super) superseded: CancellationToken,
}

impl Inputs {
    pub(super) fn task(&self, task: &Address) -> Option<&String> { self.images.keys().find_map(|artifact| self.files.source(artifact)?.tasks.get(task)) }

    pub(super) fn supersede(&self, is_superseded: impl Fn(&Artifact) -> bool) {
        self.superseded.cancel();
        self.images.iter().filter(|(artifact, _)| is_superseded(artifact)).for_each(|(_, image)| image.superseded.cancel());
    }
}

#[derive(Default, derive_more::Debug)]
#[debug("Attempt({outcome:?})")]
pub(crate) struct Attempt {
    pub state: Arc<Snapshot>,
    pub outcome: Outcome,
    pub lease: Option<Lease>,
    pub(super) history: History<Infrastructure, DeploymentError>,
    pub(super) relays: Vec<OutboxRelay>,
}

impl Attempt {
    pub(crate) async fn lost(&self, home: &Path) -> DeploymentError {
        let Some(lease) = &self.lease else { return pending().await };
        tokio::select! {
            lost = lease.lost() => lost,
            () = async { cleanup::collect_if_due(home).await; pending().await } => pending().await,
        }
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let result = DeploymentError::cleaned(result, DeploymentError::all(self.outcome.into_errors()));
        let restored = OptionFuture::from(self.lease.as_ref().map(|lease| lease.addresses.restore())).await.unwrap_or(Ok(()));
        finish(self.relays, DeploymentError::cleaned(result, restored)).await
    }
}

// --- [ENVIRONMENT]

#[derive(Clone)]
pub(crate) struct LocalEnvironment<'run> {
    pub(super) context: Context<'run>,
    pub(crate) selection: Arc<Selection>,
    pub(super) recorded: Arc<Snapshot>,
    pub(super) connections: Option<Arc<Connections>>,
    pub(super) shell: Option<Secrets>,
    pub(super) lease: Option<Lease>,
}

impl<'run> Deref for LocalEnvironment<'run> {
    type Target = Context<'run>;

    fn deref(&self) -> &Context<'run> { &self.context }
}

impl Site for &LocalEnvironment<'_> {
    fn includes(&self, _: &Address) -> bool { true }

    fn connectivity<'held>(&'held self, _: &'held Snapshot) -> Option<Connectivity<'held>> { None }

    async fn admit(&self) -> Result<(), DeploymentError> { Ok(()) }
}

impl<'run> LocalEnvironment<'run> {
    pub(crate) async fn open(context: &Context<'run>, scope: Scope, secrets: Option<Secrets>) -> Result<Self, DeploymentError> {
        let opening = async || {
            let environment = Self::select(context, scope).await?;
            match secrets {
                Some(secrets) => Ok(Self { context: environment.context.with_secrets(secrets), ..environment }),
                None => environment.supplied(Settings::default()).await.map(|(environment, _)| environment),
            }
        };
        context.run.bounded(opening).await
    }

    pub(super) async fn select(context: &Context<'run>, scope: Scope) -> Result<Self, DeploymentError> {
        let recorded = Arc::new(context.state().await?);
        let declared = local_intent(context.document, &recorded.native())?;
        let scope = scope.including(interrupted(&recorded).filter(|owner| declared.dependencies.declares(owner)));
        let mut selected = scope.select(&declared)?;
        let daemons = mem::take(&mut selected.resources.daemons);
        let (daemons, failures) = located(&Machine::LOCAL, &context.host.path, daemons, context.run.parallel).await?;
        DeploymentError::all(failures.into_values())?;
        selected.resources.daemons = daemons;
        Ok(Self { context: context.clone(), selection: Arc::new(Selection { scope, declared, selected }), recorded, connections: None, shell: None, lease: None })
    }

    pub(super) async fn supplied(self, settings: Settings) -> Result<(Self, Secrets), DeploymentError> {
        let (apps, selection) = (self.apps().map(|app| app.id.name()).collect::<BTreeSet<_>>(), Arc::clone(&self.selection));
        let is_run = |address: &Address| {
            let owner = address.root();
            owner.try_as_app_ref().map_or_else(|| selection.selected.dependencies.declares(&owner.clone().into()), |app| apps.contains(app))
        };
        let required = requirements::application(self.document, None, |app| apps.contains(app)).into_iter();
        let required = required.filter(|(_, subject)| matches!(subject, Subject::Declared(address) if is_run(address))).collect::<Vec<_>>();
        let is_bound = ExternalRequest::declared(self.view).next().is_some();
        let shell = Secrets::application_if(self.document, None, self.host, is_bound || !required.is_empty()).await?;
        let (_, secrets) = settings.resolve(self.document, &shell, self.host.started);
        let environment = Self { context: self.context.with_secrets(secrets), ..self };
        let values = environment.values();
        let programs = values.programs().chain(environment.view.apps().flat_map(|app| values.build(app)));
        let unavailable = programs.filter(|program| is_run(program.owner())).flat_map(|program| program.unavailable()).unique();
        let missing = requirements::unheld(required, |variable| values.secrets.contains_key(variable), false);
        DeploymentError::all(unavailable.chain(missing.err().into_iter().flatten()).map(DeploymentError::from))?;
        Ok((environment, shell))
    }

    pub(crate) fn with_connections(self, connections: Connections) -> Self { Self { connections: Some(Arc::new(connections)), ..self } }

    pub(crate) fn with_lease(self, lease: Lease) -> Self { Self { lease: Some(lease), ..self } }

    // --- [VALUES]

    pub(crate) fn suppliers<'held>(&'held self, reader: Reader, state: &'held Snapshot) -> LocalValues<'held> {
        let source = match &self.connections {
            Some(connections) => ConnectionSource::Lease(connections),
            None => ConnectionSource::Servers(&self.selection.declared.resources.instances, &state.services),
        };
        let endpoints = match reader {
            Reader::Daemon => self.endpoints(state.checkout.clone().map(Checkout::without_session).as_ref()),
            Reader::Container | Reader::Program | Reader::Browser => self.endpoints(state.checkout.as_ref()),
        };
        LocalValues::new(self.values(), reader, source, endpoints)
    }

    pub(super) fn app_values<'held>(&'held self, app: &App, state: &'held Snapshot) -> LocalValues<'held> {
        self.suppliers(if let Source::Files(_) = app.source { Reader::Browser } else { Reader::Container }, state)
    }

    pub(super) fn daemon_values<'held, Keep>(&'held self, daemon: &daemon::Daemon<Keep, supervision::Scope>, state: &'held Snapshot) -> LocalValues<'held> {
        self.suppliers(Reader::Daemon, state).trusting(trust(EngineHome::new(daemon.scope, &self.host.home), &self.project))
    }

    pub(crate) fn endpoints(&self, checkout: Option<&Checkout>) -> BTreeMap<Address, Endpoint> { checkout.map_or_default(|checkout| checkout.endpoints(&self.project, self.document)) }

    // --- [ATTEMPTS]

    pub(crate) async fn start(&self) -> Attempt {
        let mut attempt = Attempt { state: Arc::clone(&self.recorded), ..Attempt::default() };
        let starting = async {
            let environment = self.clone().addressed().await?;
            (attempt.state, attempt.lease) = (Arc::clone(&environment.recorded), environment.lease.clone());
            if environment.lease.is_none() && environment.selection.selected.resources.daemons.is_empty() {
                return Ok(());
            }
            let tree = async { Ok::<_, DeploymentError>(WorkingTree::read(&self.host.root, None).await?) };
            let files = self.run.bounded(async || environment.files(tree, None).await).await?;
            let apps = grouped::<_, _, Vec<_>>(files.sources.iter().map(|source| (source.0.address(), [source])));
            let building = apps.iter().map(async |(address, sources)| {
                let report = |phase| self.run.progressed(Progress::Change { address: address.clone(), phase });
                report(Phase::Preparing);
                let building = sources.iter().map(async |&(artifact, source)| {
                    let source = source.as_ref().map_err(|failure| DeploymentError::from(Arc::clone(failure)))?;
                    Ok::<_, DeploymentError>((artifact.clone(), Image::new(environment.build(artifact, source).await?.into())))
                });
                let images = DeploymentError::collected(join_all(building).await)?;
                report(Phase::Completed);
                Ok::<_, DeploymentError>(images)
            });
            let images = DeploymentError::collected(join_all(building).await)?.into_iter().flatten().collect();
            let inputs = Inputs { files: Arc::new(files), images, ..Inputs::default() };
            Box::pin(environment.advance(&inputs, &mut attempt)).await
        };
        let started = Box::pin(starting).await;
        attempt.outcome.failures.extend(started.err());
        attempt
    }

    pub(super) async fn attempt(&self, inputs: &Inputs, earlier: Attempt) -> Attempt {
        let mut attempt = Attempt { state: Arc::clone(&self.recorded), outcome: Outcome::default(), ..earlier };
        let advanced = Box::pin(self.advance(inputs, &mut attempt)).await;
        attempt.outcome.failures.extend(advanced.err());
        attempt
    }

    async fn advance(&self, inputs: &Inputs, attempt: &mut Attempt) -> Result<(), DeploymentError> {
        let (components, lease) = (self.components(), self.lease.as_ref());
        let holding = lease.map(|lease| {
            self.run.bounded(async || {
                lease.addresses.hold(&components).await?;
                lease.addresses.substituted().await
            })
        });
        let substituted = OptionFuture::from(holding).await.transpose()?.unwrap_or_default();
        attempt.history.retain(|address| !substituted.contains(address));
        let attempting = self.occupied(self.guest(), async |claimed| {
            let environment = self.run.bounded(async || self.record(claimed).await).await?;
            let (starting, waiting) = environment.startable(inputs, &attempt.history, &substituted);
            let graph = environment.graph(&claimed.state(), lease.is_some(), inputs, &starting, Reading::default())?;
            waiting.into_iter().for_each(|(address, needs)| self.run.progressed(Progress::Change { address, phase: Phase::Waiting { needs, reason: None, retry_in: None } }));
            Box::pin(environment.perform(claimed, graph, inputs, attempt)).await
        });
        attempting.await?;
        let released = OptionFuture::from(lease.map(|lease| lease.addresses.retain(&components))).await.transpose();
        released.map_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not give back what this session no longer starts"), drop);
        Ok(())
    }

    async fn perform(&self, claimed: &Claimed<'_, Context<'_>>, graph: Graph<Infrastructure>, inputs: &Inputs, attempt: &mut Attempt) -> Result<(), DeploymentError> {
        let runtime = here(StepKind::Runtime);
        let (graph, refused) = attempt.history.resume(graph, |address| *address == runtime);
        let works = graph.iter().map(|change| (change.address.clone(), change.work.clone())).collect();
        let starting = Starting::new(self, *claimed, inputs)?;
        claimed.claim.begin(claimed.claim.id(), None);
        let engines = || starting.docker().map(|docker| docker.docker.clone()).into_iter().collect::<Vec<_>>();
        let executor = Executor { claimed: *claimed, drain: Some(inputs.superseded.clone()), lost: self.lease.as_ref().map(Lease::lost), engines: &engines, .. };
        let executing = executor.execute(graph, async |step| match refused.get(&step.change.address) {
            Some(refusal) => Err(Arc::clone(refusal).into()),
            None => Box::pin(starting.perform(step)).await.map_err(|failure| self.located(failure)),
        });
        let Executed { execution, ended } = executing.await;
        let execution = execution.map_failures(Arc::new);
        attempt.history.record(works, &execution, |error| !error.class().is_transient());
        attempt.outcome = Outcome::of(execution.map_failures(DeploymentError::from).unfinished, ended);
        attempt.state = claimed.state();
        let former = starting.into_relays().map(|started| mem::replace(&mut attempt.relays, started));
        let finished = finish(former.unwrap_or_default(), Ok(())).await;
        finished.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not end what delivered messages before the edit"));
        Ok(())
    }

    // --- [ADDRESSES]

    pub(crate) async fn lease(&self) -> Result<Lease, DeploymentError> {
        let leasing = async || {
            tracing::info!(project = self.project.name, "waiting for the session");
            copies::announce(&self.recorded);
            self.occupied(self.guest(), async |_| Ok(())).await?;
            self.join_session(Some(self), self.recorded.checkout.as_ref()).await
        };
        self.run.bounded(async || Box::pin(leasing()).await.map_err(|source| source.at(here(StepKind::Runtime)))).await
    }

    pub(super) fn reached(&self) -> Result<&Reached, DeploymentError> { self.lease.as_ref().map(|lease| &lease.reached).ok_or(DeploymentError::Unresolved("a local Docker engine")) }

    pub(super) async fn addressed(self) -> Result<Self, DeploymentError> {
        let lease = match &self.lease {
            None if self.needs_docker() => Some(self.lease().await?),
            lease => lease.clone(),
        };
        let addressees = self.addressees();
        let is_drawn = |state: &Snapshot, workload: &Address| state.checkout.as_ref().is_some_and(|checkout| checkout.ports.contains_key(workload));
        let undrawn = |state: &Snapshot| addressees.iter().filter(|workload| !is_drawn(state, workload)).cloned().collect::<BTreeSet<_>>();
        let earlier = &self.recorded;
        let mut recorded = match &lease {
            Some(_) if earlier.checkout.is_none() => self.occupied(self.guest(), async |claimed| Ok(claimed.state())).await?,
            None if !undrawn(earlier).is_empty() => {
                let drawing = self.occupied(self.guest(), async |claimed| claimed.record_ports(draw(self.home(), undrawn(&claimed.state())).await?).await.map(|()| claimed.state()));
                drawing.await?
            }
            Some(_) | None => Arc::clone(earlier),
        };
        if let Some(lease) = &lease
            && let Some(checkout) = Arc::make_mut(&mut recorded).checkout.as_mut()
        {
            let opened = self.run.bounded(async || lease.addresses.open(&checkout.ports, &addressees).await).await?;
            let moved = opened.iter().filter_map(|(workload, port)| Some((workload, checkout.ports.get(workload).filter(|former| *former != port)?, port)));
            moved.for_each(|(workload, former, port)| tracing::warn!(%workload, former, port, "another program holds the port of this address, so it has a new one"));
            checkout.ports.extend(opened);
        }
        Ok(Self { recorded, lease, ..self })
    }

    async fn record(&self, claimed: &Claimed<'_, Context<'_>>) -> Result<Self, DeploymentError> {
        claimed.record_ports(self.recorded.checkout.as_ref().map_or_default(|checkout| checkout.ports.clone())).await?;
        let leased = self.connections.iter().flat_map(|_| self.apps().flat_map(|app| app.resources.keys().filter_map(move |key| app.address(key)))).collect::<BTreeSet<_>>();
        claimed.intend_seeds(&leased.iter().collect()).await?;
        let Some(shell) = &self.shell else { return Ok(self.clone()) };
        let secrets = Settings::settle(self, shell).await?;
        Ok(Self { context: self.context.clone().with_secrets(secrets), ..self.clone() })
    }

    pub(super) async fn publish(&self, address: &Address, port: NonZero<u16>, target: SocketAddr) -> Result<Published, DeploymentError> {
        match self.lease.as_ref().zip(self.endpoints(self.recorded.checkout.as_ref()).remove(address)) {
            None => Ok(Published { port, host: target, url: None }),
            Some((lease, Endpoint { host, url, .. })) => {
                lease.addresses.direct(address, Upstream::At(target)).await?;
                Ok(Published { port, host, url: Some(url) })
            }
        }
    }

    pub(super) async fn reach(&self, docker: &Docker, address: &Address, container: &str) -> Result<Option<(Serving, Option<NonZero<u16>>)>, DeploymentError> {
        let Some(running) = docker.container(container).await?.filter(Container::is_running) else { return Ok(None) };
        let port = listening(&self.project, self.document).find(|listening| listening.workload == *address).map(|listening| listening.port);
        let target = port.and_then(|port| Some((port, running.endpoint(port, IpAddr::is_loopback)?)));
        let ports = OptionFuture::from(target.map(|(port, target)| self.publish(address, port, target))).await.transpose()?;
        let restarts = u32::try_from(running.restarts).unwrap_or(u32::MAX);
        let serving = Serving { source: None, container: Some(running.id), ports: ports.into_iter().collect(), restarts, since: Timestamp::now() };
        Ok(Some((serving, target.and_then(|(_, target)| NonZero::new(target.port())))))
    }

    // --- [DECLARATIONS]

    pub(super) fn apps(&self) -> impl Iterator<Item = &'run App> {
        let selected = self.selection.selected.processes.iter().map(|run| run.process.app.name()).collect::<BTreeSet<_>>();
        self.document.apps.iter().filter(move |app| selected.contains(app.id.name()))
    }

    fn addressees(&self) -> BTreeSet<Address> {
        let Intent { resources: Resources { containers, daemons, .. }, processes, .. } = &self.selection.selected;
        let services = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let programs = processes.iter().map(|run| Address::from(&run.process)).chain(services).chain(self.selection.scope.commands().cloned()).collect::<BTreeSet<_>>();
        let dependencies = &self.selection.declared.dependencies;
        let connected = dependencies.connections().filter(|(reader, _)| programs.iter().any(|program| reader.contains(program))).map(|(_, peer)| peer);
        let named = programs.iter().flat_map(|program| dependencies.references(program)).chain(connected).cloned().collect::<BTreeSet<_>>();
        listening(&self.project, self.document).map(|listening| listening.workload).filter(|workload| programs.contains(workload) || named.contains(workload)).collect()
    }

    fn components(&self) -> BTreeSet<Address> {
        let Intent { resources: Resources { containers, .. }, processes, .. } = &self.selection.selected;
        let continuous = processes.iter().filter(|run| !run.trigger.is_task()).map(|run| Address::from(&run.process));
        continuous.chain(containers.iter().map(|container| Address::from(&container.id))).chain(self.instances().iter().map(Instance::address)).collect()
    }

    pub(super) fn needs_docker(&self) -> bool {
        let Intent { resources: Resources { containers, volumes, .. }, processes, .. } = &self.selection.selected;
        let is_used = !(containers.is_empty() && volumes.is_empty() && processes.is_empty() && self.instances().is_empty());
        is_used || self.selection.scope.commands().any(|program| program.kind() == Kind::Process) || self.external().any(|bound| bound.reconciled().is_some())
    }

    fn guest(&self) -> Option<zirbana::local::Docker> { self.needs_docker().then_some(self.document.local.docker) }

    pub(super) fn is_session(&self) -> bool { self.selection.scope != Scope::Installed }

    pub(super) fn is_partial(&self) -> bool { matches!(self.selection.scope, Scope::Session(Some(_))) }

    pub(super) fn instances(&self) -> &[Instance] { self.connections.as_ref().map_or(self.selection.selected.resources.instances.as_slice(), |_| &[]) }

    pub(super) fn external(&self) -> impl Iterator<Item = ExternalRequest<'run>> {
        ExternalRequest::declared(self.view).filter(|bound| self.selection.selected.dependencies.declares(&bound.address.root().clone().into()))
    }

    // --- [SERVICES]

    pub(super) fn requests(&self, schemas: &SchemaInputs) -> (Vec<ServiceRequest<'_>>, Vec<(Address, DeploymentError)>) {
        ServiceRequest::resolve(self.instances(), schemas, |owner| self.selection.selected.dependencies.declares(owner) && !schemas.is_unread(owner))
    }

    pub(super) fn services(&'run self, docker: &'run ProjectClient, daemon: &'run Daemon, requests: Vec<ServiceRequest<'run>>) -> Services<'run, &'run Self> {
        Services { site: self, context: self, docker, daemon, requests, containers: &self.selection.selected.resources.containers, .. }
    }

    pub(super) fn kept_containers(&self, state: &Snapshot, exchange: &MessageExchange) -> BTreeSet<String> {
        state.kept_units(&self.project, &exchange.awaited(), |address| self.selection.declared.dependencies.declares(address))
    }

    pub(super) async fn exchange(&self, state: &Snapshot, is_running: impl Fn(&Name) -> bool) -> MessageExchange { MessageExchange::read(self, self.instances(), state.into(), is_running).await }

    pub(super) fn runs(&self, observed: &Observation, server: &Name) -> bool { observed.running(&self.project.container_name(server)).is_some() }

    pub(super) async fn schemas(&self) -> Files {
        let served = DeclaredSchema::served(self.instances()).filter(|schema| self.selection.selected.dependencies.declares(&schema.owner));
        let declared = served.chain(self.external().filter_map(|bound| bound.schema()));
        let (schemas, unread) = SchemaInputs::capture(async |folder: &Path| self.host.read_sql(folder).await, declared, self.run.parallel).await;
        let (_, unresolved) = self.requests(&schemas);
        let unread = unread.into_iter().chain(unresolved).map(|(owner, failure)| (owner, Arc::new(self.located(failure)))).collect();
        Files { schemas, unread, ..Files::default() }
    }

    // --- [DAEMONS]

    pub(super) fn scopes(&self) -> BTreeSet<supervision::Scope> {
        let Resources { containers, daemons, .. } = &self.selection.selected.resources;
        let expiring = containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })) || self.has_workloads();
        daemons.iter().map(|daemon| daemon.scope).chain(expiring.then_some(supervision::Scope::User)).collect()
    }

    fn has_workloads(&self) -> bool {
        let Resources { containers, daemons, .. } = &self.selection.selected.resources;
        daemons.iter().any(|daemon| daemon.schedule.is_some()) || containers.iter().any(|container| container.run == container::Run::Manual)
    }

    pub(super) fn is_ours(&self, state: &Snapshot, address: &Address) -> bool {
        if self.selection.declared.dependencies.declares(address) { self.selection.selected.dependencies.declares(address) } else { state.protection(address).is_none() }
    }

    pub(super) fn daemons(&self) -> Result<(ProjectServices<'_>, Vec<Service>, Vec<(Address, DeploymentError)>), DeploymentError> {
        let services = ProjectServices::new(self, manager(Machine::LOCAL, &self.host.home), None);
        let driver = self.has_workloads().then(|| Local::service(self.host, self.document, &self.project)).transpose()?;
        let (wanted, failures) = services.configured(&self.selection.selected.resources.daemons, |_| true);
        Ok((services, wanted.into_iter().chain(driver).collect(), failures))
    }

    pub(super) async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, (Findings, BTreeSet<Address>)), DeploymentError> {
        let (services, wanted, unfilled) = self.daemons()?;
        let reading = async {
            let plan = services.plan(&wanted).await?;
            let changes = plan.stages().flatten().filter_map(|change| Some((Address::from(&services.daemon_id(&change.service.name)?), change)));
            let pending = self.selection.selected.resources.daemons.iter().map(|daemon| (Address::from(&daemon.id), services.unresolved(daemon, iter::empty())));
            let (mut findings, leaving) = Findings::of_services(&wanted, state, &pending.collect(), changes.filter(|(daemon, _)| self.is_ours(state, daemon)));
            findings.extend(unfilled);
            Ok::<_, DeploymentError>((findings, leaving))
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(self.host, &scopes), reading);
        both(installed, supervised)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Claimed<'_, Context<'_>> {
    async fn record_ports(&self, ports: BTreeMap<Address, NonZero<u16>>) -> Result<(), DeploymentError> {
        let recording = self.claim.update(|state| {
            if let Some(checkout) = &mut state.checkout {
                checkout.ports.extend(ports);
            }
            Ok(())
        });
        recording.await
    }
}

impl Context<'_> {
    pub(super) async fn join_session(&self, declared: Option<&Context<'_>>, recorded: Option<&Checkout>) -> Result<Lease, DeploymentError> {
        let Self { run, host, project, .. } = self;
        let (docker, daemon) = LocalEngine::find(self.home())?.start(run, declared).await?;
        recorded.map_or(Ok(()), |checkout| checkout.require(Some(&daemon.id)))?;
        let process = host.sessions(&docker, &daemon)?;
        let ((mut member, session), client) = (process.session(SessionKey::of(project)).await?, process.client().await?);
        let lost = async move { DeploymentError::from(member.closed().await).during("hold the session") };
        let reached = Reached { docker: docker.project(project, run.parallel), daemon, owner: process.owner(&project.name) };
        Ok(Lease::new(lost, reached, Addresses::new(project.clone(), client), session))
    }

    pub async fn plan_checkout(&self) -> Result<Plan, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed, None).await?;
        let planned = self.run.bounded(async || Box::pin(environment.planned(&environment.recorded, true)).await).await;
        planned.map(|(plan, _)| plan)
    }

    pub async fn apply_checkout(&self) -> Result<Applied, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed, None).await?;
        let applying = environment.occupied(environment.guest(), async |claimed| {
            let (mut plan, files) = self.run.bounded(async || environment.planned(&claimed.state(), false).await).await?;
            let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: plan.environment.clone() })?;
            let declared = graph.iter().map(|change| change.address.clone()).chain(self.document.apps.iter().map(|app| Address::from(&app.id))).collect::<BTreeSet<_>>();
            let forgetting = claimed.claim.update(|state| {
                state.guard(&Protections::from(self.view), |_| true);
                state.forget(|address| declared.iter().any(|owner| owner.contains(address)));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await?;
            let inputs = Inputs { files, ..Inputs::default() };
            let mut attempt = Attempt::default();
            Box::pin(environment.perform(claimed, graph, &inputs, &mut attempt)).await?;
            Ok(Applied { plan, outcome: attempt.outcome })
        });
        Box::pin(applying).await
    }
}
