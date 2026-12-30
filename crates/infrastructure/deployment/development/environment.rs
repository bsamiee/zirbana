use core::future::pending;
use core::iter;
use core::net::{IpAddr, Ipv4Addr, SocketAddr};
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana::app::App;
use zirbana::app::source::Source;
use zirbana::errors::{Subject, grouped};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::values::View;
use zirbana::{container, daemon, literal, secrets};
use zirbana_build::WorkingTree;
use zirbana_docker::containers::{Container, published_ports};
use zirbana_docker::ports;
use zirbana_docker::projects::{Observation, plan::Policy};
use zirbana_docker::{Daemon, Docker, DockerError, Label, Owner, Project};
use zirbana_jobs::postgres::RunningRelay;
use zirbana_machine::Machine;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_placement::services::Instance;
use zirbana_provisioning::execution::Execution;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::history::History;
use zirbana_registry::credentials::InvalidHost;
use zirbana_reverse_proxy::tcp::Upstream;
use zirbana_service_manager::{Service, supervision};

use super::addresses::{Addresses, draw, vacant};
use super::builds::{Artifact, Prepared};
use super::checkouts::Stack;
use super::graph::{Reading, here};
use super::sessions::SessionProcess;
use super::settings::Settings;
use super::start::{Drain, Starting};
use super::telemetry::SessionValues;
use super::{cleanup, copies, revision};
use crate::DeploymentError;
use crate::accounts::{Secrets, requirements};
use crate::application::task::intend_seeds;
use crate::changes::Protections;
use crate::changes::execution::{Executed, Executor};
use crate::containers::{self, ContainerHost, resolve_images};
use crate::continuity::copies::interrupted;
use crate::definition::Definition;
use crate::definition::disclosure::Kept;
use crate::definition::target::local_intent;
use crate::definition::values::{ConnectionSource, Connections, Endpoint, LocalValues, Reader, Unstarted, Values};
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::ownership::{Component, home_identity, labelled};
use crate::host::paths::EngineHome;
use crate::host::progress::{Phase, Progress, Published, Serving};
use crate::host::{Host, Run};
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{ProjectServices, located, manager, trust};
use crate::operator::Operator;
use crate::plan::inventory::supervision::Supervised;
use crate::plan::report::Plan;
use crate::releases::{Applied, Outcome};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::external::ExternalRequest;
use crate::services::ports::Operations;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::relays::finish;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::checkouts::{Checkout, Records};
use crate::state::record::{Record, assign_ports};
use crate::state::work::Infrastructure;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SCOPE]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Scope {
    Installed,
    Session(Option<BTreeSet<Target>>),
    Data(BTreeSet<Address>),
}

impl Scope {
    fn select(&self, declared: &Intent<(), ServiceEngine>) -> Result<Intent<(), ServiceEngine>, DeploymentError> {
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
        let targets = match self {
            Self::Session(Some(targets)) => Some(targets),
            Self::Installed | Self::Session(None) | Self::Data(_) => None,
        };
        targets.into_iter().flatten().filter_map(|target| if let Target::Command(program) = target { Some(program) } else { None })
    }
}

#[derive(Default)]
pub(super) struct Inputs {
    pub revision: Option<String>,
    pub schemas: SchemaInputs,
    pub unread: Vec<(Address, Arc<DeploymentError>)>,
    pub prepared: BTreeMap<Artifact, Arc<Prepared>>,
    pub tasks: BTreeMap<Address, String>,
    pub unbuilt_tasks: BTreeSet<Address>,
}

// --- [ENGINE]

#[derive(Debug, Clone)]
pub(crate) struct Reached {
    pub docker: Docker,
    pub daemon: Daemon,
    pub owner: Option<Owner>,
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

#[derive(derive_more::Debug)]
#[debug("Attempt({outcome:?})")]
pub(crate) struct Attempt {
    pub state: Arc<Snapshot>,
    pub outcome: Outcome,
    pub endpoints: BTreeMap<Address, Endpoint>,
    pub lease: Option<Lease>,
    pub(super) completed: BTreeSet<Address>,
    pub(super) relays: Option<Vec<RunningRelay>>,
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
        finish(self.relays.unwrap_or_default(), DeploymentError::cleaned(result, restored)).await
    }
}

// --- [ENVIRONMENT]

#[derive(Debug, Default)]
pub(super) struct Registries {
    public: OnceLock<Arc<zirbana_registry::Client>>,
    supplied: OnceLock<Arc<zirbana_registry::Client>>,
}

impl Registries {
    pub(super) fn client(&self, document: &Document, host: &Host, built: Option<&Source>) -> Result<&Arc<zirbana_registry::Client>, InvalidHost> {
        let is_inherited = matches!(document.secret_sources(None).suppliers, secrets::Source::Environment(_));
        match built {
            Some(source) if !is_inherited && !requirements::build_registry(source, false) => self.public.get_or_try_init(|| Secrets::default().registry(document, host).map(Arc::new)),
            Some(_) | None => self.supplied.get_or_try_init(|| Secrets::supplier_registry(document, None, host).map(Arc::new)),
        }
    }
}

#[derive(Clone)]
pub(crate) struct LocalEnvironment<'run> {
    pub(super) definition: Option<&'run Definition>,
    pub(super) document: &'run Document,
    pub(super) host: &'run Host,
    pub(crate) stack: Stack,
    pub(super) declared: Intent<(), ServiceEngine>,
    pub(crate) selected: Intent<(), ServiceEngine>,
    pub(super) connections: Option<Connections>,
    pub(super) recorded: Arc<Snapshot>,
    pub(super) held: Secrets,
    pub(super) shell: Option<Secrets>,
    pub(super) registries: Arc<Registries>,
    pub(super) bound: NonZero<usize>,
    pub(super) scope: Scope,
}

impl<'run> LocalEnvironment<'run> {
    pub(crate) async fn open(definition: &'run Definition, host: &'run Host, stack: Stack, scope: Scope, secrets: Option<Secrets>, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        Ok(Self { definition: Some(definition), ..Self::of(definition.document(), host, stack, scope, secrets, bound).await? })
    }

    pub(super) async fn installed(document: &'run Document, host: &'run Host, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        Self::of(document, host, Stack::checkout(document, host), Scope::Installed, None, bound).await
    }

    pub(super) async fn of(document: &'run Document, host: &'run Host, stack: Stack, scope: Scope, secrets: Option<Secrets>, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let recorded = Arc::new(stack.store.read(&literal!(Name, LOCAL)).await?);
        let declared = local_intent(document, &recorded.native())?;
        let scope = scope.including(interrupted(&recorded).filter(|owner| declared.dependencies.declares(owner)));
        let mut selected = scope.select(&declared)?;
        let daemons = core::mem::take(&mut selected.resources.daemons);
        selected.resources.daemons = located(&Machine::LOCAL, &host.path, daemons, bound).await?.complete()?;
        let held = match secrets {
            Some(held) => held,
            None => Self::secrets(document, host, &selected, Settings::default()).await?.1,
        };
        Ok(Self { definition: None, document, host, stack, declared, selected, connections: None, recorded, held, shell: None, registries: Arc::default(), bound, scope })
    }

    pub(super) async fn secrets(document: &Document, host: &Host, selected: &Intent<(), ServiceEngine>, settings: Settings) -> Result<(Secrets, Secrets), DeploymentError> {
        let apps = selected.processes.iter().map(|run| run.process.app.name()).collect::<BTreeSet<_>>();
        let is_run = |address: &Address| match address.root() {
            Segment::App(app) => apps.contains(app),
            Segment::Container(_) | Segment::Daemon(_) => selected.dependencies.declares(&address.root().clone().into()),
            _ => false,
        };
        let required = requirements::application(document, None, |app| apps.contains(app)).into_iter();
        let mut required = required.filter(|(_, subject)| matches!(subject, Subject::Declared(address) if is_run(address))).peekable();
        let is_bound = ExternalRequest::declared(View { document, environment: None }).next().is_some();
        let shell = Secrets::application_if(document, None, host, is_bound || required.peek().is_some()).await?;
        let (_, held) = settings.resolve(document, &shell, host.started);
        let values = Values { document, environment: None, secrets: &held.names };
        let programs = values.programs().chain(values.view().apps().flat_map(|app| values.build(app)));
        let programs = programs.filter(|program| is_run(program.owner())).flat_map(|program| program.unavailable()).unique();
        let missing = requirements::unheld(required, |variable| held.names.contains_key(variable), false);
        let refused = programs.chain(missing.err().into_iter().flatten());
        DeploymentError::all(refused.map(DeploymentError::from)).map(|()| (shell, held))
    }

    pub(crate) fn values(&self) -> Values<'_> { Values { document: self.document, environment: None, secrets: &self.held.names } }

    pub(crate) fn suppliers<'held>(&'held self, reader: Reader, state: &'held Snapshot) -> LocalValues<'held> {
        let source = match &self.connections {
            Some(connections) => ConnectionSource::Lease(connections),
            None => ConnectionSource::Servers(&self.declared.resources.instances, &state.services),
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
        self.suppliers(Reader::Daemon, state).trusting(trust(EngineHome::new(daemon.scope, &self.host.home), &self.stack.project))
    }

    fn endpoints(&self, checkout: Option<&Checkout>) -> BTreeMap<Address, Endpoint> { checkout.map_or_default(|checkout| checkout.endpoints(&self.stack.project, self.document)) }

    // --- [ATTEMPTS]

    pub(super) async fn inspect(&self, run: &Run) -> Result<Plan, DeploymentError> { self.planned(run, &self.recorded, true).await }

    pub(super) async fn apply(&self, run: &Run) -> Result<Applied, DeploymentError> {
        self.claimed(run, async |claim| {
            let mut plan = run.bounded(async || self.planned(run, &claim.state(), false).await).await?;
            let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: plan.environment.clone() })?;
            let declared = graph.iter().map(|change| change.address.clone()).chain(self.document.apps.iter().map(|app| Address::from(&app.id))).collect::<BTreeSet<_>>();
            let forgetting = claim.update(|state| {
                state.guard(&Protections::stated(self.document, None), |_| true);
                state.forget(|address| declared.iter().any(|held| held.contains(address)));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await?;
            let (schemas, unread) = run.bounded(async || Ok::<_, DeploymentError>(self.schemas().await)).await?;
            let inputs = Inputs { schemas, unread, ..Inputs::default() };
            let Attempt { outcome, .. } = Box::pin(self.perform(run, claim, None, (graph, inputs), &mut History::default(), Drain::default())).await?;
            Ok(Applied { plan, outcome })
        })
        .await
    }

    pub(crate) async fn start(&self, run: &Run, lease: Option<Lease>) -> Result<Attempt, DeploymentError> {
        let lease = match lease {
            None if self.needs_docker() => Some(self.lease(run).await?),
            lease => lease,
        };
        let environment = Self { recorded: self.addressed(run, lease.as_ref()).await?, ..self.clone() };
        if lease.is_none() && environment.selected.resources.daemons.is_empty() {
            let (state, endpoints) = (Arc::clone(&environment.recorded), environment.endpoints(environment.recorded.checkout.as_ref()));
            return Ok(Attempt { state, outcome: Outcome::default(), endpoints, lease, completed: BTreeSet::new(), relays: None });
        }
        let (schemas, unread) = run.bounded(async || Ok::<_, DeploymentError>(environment.schemas().await)).await?;
        let (tree, sources) = match &lease {
            Some(lease) if !environment.selected.processes.is_empty() => {
                let reading = async || {
                    let tree = WorkingTree::read(&environment.host.root, None).await?;
                    Ok::<_, DeploymentError>((Some(tree.clone()), environment.sources(tree, lease, None).await?))
                };
                run.bounded(reading).await?
            }
            Some(_) | None => (None, BTreeMap::new()),
        };
        let apps = grouped::<_, _, Vec<_>>(sources.iter().map(|source| (source.0.address(), [source])));
        let building = lease.iter().flat_map(|lease| apps.iter().map(move |app| (lease, app))).map(async |(lease, (address, artifacts))| {
            run.progressed(Progress::Change { address: address.clone(), phase: Phase::Preparing });
            let building = artifacts.iter().map(async |&(artifact, source)| {
                let source = source.as_ref().map_err(|failure| DeploymentError::from(Arc::clone(failure)))?;
                let prepared = Box::pin(environment.build(run, lease, artifact, source)).await?;
                Ok::<_, DeploymentError>((artifact.clone(), Arc::new(prepared)))
            });
            let (prepared, refused): (Vec<_>, Vec<_>) = join_all(building).await.into_iter().partition_result();
            DeploymentError::all(refused)?;
            run.progressed(Progress::Change { address: address.clone(), phase: Phase::Completed });
            Ok::<_, DeploymentError>(prepared)
        });
        let (prepared, refused): (Vec<_>, Vec<_>) = join_all(building).await.into_iter().partition_result();
        DeploymentError::all(refused)?;
        let prepared = prepared.into_iter().flatten().collect();
        let tasks = sources.into_values().flatten().flat_map(|source| source.tasks).collect();
        let inputs = Inputs { revision: tree.map(|tree| revision::name(&tree)), schemas, unread, prepared, tasks, unbuilt_tasks: BTreeSet::new() };
        Box::pin(environment.attempt(run, lease, inputs, &mut History::default(), Drain::default())).await
    }

    pub(super) async fn attempt(&self, run: &Run, lease: Option<Lease>, inputs: Inputs, history: &mut History<Infrastructure, DeploymentError>, drain: Drain) -> Result<Attempt, DeploymentError> {
        let components = self.components();
        OptionFuture::from(lease.as_ref().map(|lease| run.bounded(async || lease.addresses.hold(&components).await))).await.transpose()?;
        let substituting = lease.as_ref().map(|lease| run.bounded(async || lease.addresses.substituted().await));
        let substituted = OptionFuture::from(substituting).await.transpose()?.unwrap_or_default();
        history.retain(|address| !substituted.contains(address));
        let attempt = self.claimed(run, async |claim| {
            let environment = Self { held: run.bounded(async || self.record(claim).await).await?, ..self.clone() };
            let (starting, waiting) = environment.startable(&inputs, history, &substituted);
            let graph = environment.graph(&claim.state(), lease.is_some(), &inputs, &starting, Reading::default())?;
            waiting.into_iter().for_each(|(address, needs)| run.progressed(Progress::Change { address, phase: Phase::Waiting { needs, reason: None, retry_in: None } }));
            Box::pin(environment.perform(run, claim, lease.as_ref(), (graph, inputs), history, drain)).await
        });
        let attempt = attempt.await?;
        let released = OptionFuture::from(lease.as_ref().map(|lease| lease.addresses.retain(&components))).await.transpose();
        released.map_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not give back what this session no longer starts"), drop);
        Ok(Attempt { lease, ..attempt })
    }

    async fn perform(
        &self,
        run: &Run,
        claim: &Claim,
        lease: Option<&Lease>,
        (graph, inputs): (Graph<Infrastructure>, Inputs),
        history: &mut History<Infrastructure, DeploymentError>,
        drain: Drain,
    ) -> Result<Attempt, DeploymentError> {
        let runtime = here(Some(Segment::Runtime));
        let (graph, refused) = history.resume(graph, |address| *address == runtime);
        let works = graph.iter().map(|change| (change.address.clone(), change.work.clone())).collect();
        let whole = drain.whole.clone();
        let starting = Starting::new(self, run, claim, lease, inputs, drain)?;
        claim.begin(claim.id(), None);
        let engines = || starting.docker().cloned().into_iter().collect::<Vec<_>>();
        let executor = Executor { run, claim, drain: Some(whole), lost: lease.map(Lease::lost), engines: &engines, .. };
        let executing = executor.execute(graph, async |step| match refused.get(&step.change.address) {
            Some(refusal) => Err(Arc::clone(refusal).into()),
            None => Box::pin(starting.perform(step)).await.map_err(|failure| self.sourced(failure)),
        });
        let Executed { execution, ended } = executing.await;
        let execution = execution.map_failures(Arc::new);
        history.record(works, &execution, |error| !error.class().is_transient());
        let Execution { completed, unfinished } = execution.map_failures(DeploymentError::from);
        let (state, relays) = (claim.state(), starting.into_relays());
        let endpoints = self.endpoints(state.checkout.as_ref());
        Ok(Attempt { state, outcome: Outcome::of(unfinished, ended), endpoints, lease: None, completed: completed.into_keys().collect(), relays })
    }

    pub(super) fn sourced(&self, failure: DeploymentError) -> DeploymentError {
        match self.definition {
            Some(definition) => definition.with_source(failure),
            None => failure,
        }
    }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let guest = self.needs_docker().then_some(self.document.local.docker);
        let (_holding, claim) = run.bounded(async || self.stack.claim(self.host, guest).await).await?;
        let worked = Box::pin(work(&claim)).await;
        claim.finish(worked).await
    }

    // --- [ADDRESSES]

    pub(crate) async fn lease(&self, run: &Run) -> Result<Lease, DeploymentError> {
        let Self { host, recorded, stack: Stack { project, .. }, .. } = self;
        let leasing = async || {
            tracing::info!(project = project.name, "waiting for the session");
            copies::announce(recorded);
            self.claimed(run, async |_| Ok(())).await?;
            let (docker, daemon) = LocalEngine::find(EngineHome::User(&host.home))?.start(run, Some((project, self.document))).await?;
            recorded.checkout.as_ref().map_or(Ok(()), |checkout| checkout.require(daemon.info.id.as_deref()))?;
            let process = SessionProcess::observed(&host.home, &host.engine, &docker, &daemon)?;
            let owner = process.owner(&project.name);
            let ((mut client, session), addressing) = (process.session(&project.name).await?, process.client().await?);
            let lost = async move { DeploymentError::from(client.closed().await).during("hold the session") };
            Ok::<_, DeploymentError>(Lease::new(lost, Reached { docker, daemon, owner: Some(owner) }, Addresses::new(project.clone(), addressing), session))
        };
        run.bounded(async || Box::pin(leasing()).await.map_err(|source| source.at(here(Some(Segment::Runtime))))).await
    }

    pub(super) async fn addressed(&self, run: &Run, lease: Option<&Lease>) -> Result<Arc<Snapshot>, DeploymentError> {
        let addressees = self.addressees();
        let recorded = |state: &Snapshot| state.checkout.as_ref().map_or_default(|checkout| checkout.ports.clone());
        let mut state = match lease {
            Some(_) if self.recorded.checkout.is_none() => self.claimed(run, async |claim| Ok(claim.state())).await?,
            None if !vacant(&self.stack.project, self.document, &addressees, &recorded(&self.recorded)).is_empty() => {
                let drawing = async |claim: &Claim| {
                    let drawn = draw(EngineHome::User(&self.host.home), vacant(&self.stack.project, self.document, &addressees, &recorded(&claim.state()))).await?;
                    let recording = claim.update(|state| {
                        state.checkout.iter_mut().for_each(|checkout| checkout.ports.extend(drawn.clone()));
                        Ok::<_, DeploymentError>(())
                    });
                    recording.await.map(|()| claim.state())
                };
                self.claimed(run, drawing).await?
            }
            Some(_) | None => Arc::clone(&self.recorded),
        };
        if let Some((lease, checkout)) = lease.zip(Arc::make_mut(&mut state).checkout.as_mut()) {
            let opened = run.bounded(async || lease.addresses.open(&checkout.ports, self.document, &addressees).await).await?;
            let moved = opened.iter().filter_map(|(workload, port)| Some((workload, checkout.ports.get(workload).filter(|former| *former != port)?, port)));
            moved.for_each(|(workload, former, port)| tracing::warn!(%workload, former, port, "another program holds the port of this address, so it has a new one"));
            checkout.ports.extend(opened);
        }
        Ok(state)
    }

    async fn record(&self, claim: &Claim) -> Result<Secrets, DeploymentError> {
        let ports = self.recorded.checkout.as_ref().map_or_default(|checkout| checkout.ports.clone());
        let recording = claim.update(|state| {
            state.checkout.iter_mut().for_each(|checkout| checkout.ports.extend(ports.clone()));
            Ok::<_, DeploymentError>(())
        });
        recording.await?;
        let leased = self.connections.iter().flat_map(|_| self.apps().flat_map(|app| app.resources.keys().filter_map(move |key| app.address(key)))).collect::<BTreeSet<_>>();
        intend_seeds(self.document, &leased.iter().collect(), claim).await?;
        let Some(shell) = &self.shell else { return Ok(self.held.clone()) };
        let (home, project) = (EngineHome::User(&self.host.home), &self.stack.project.name);
        let recorded = Settings::read(home, project).await?;
        let former = serde_json::to_vec(&recorded)?;
        let (settings, held) = recorded.resolve(self.document, shell, self.host.started);
        let is_changed = shell.is_ambient() && serde_json::to_vec(&settings)? != former;
        OptionFuture::from(is_changed.then(|| settings.write(home, project))).await.transpose()?;
        Ok(held)
    }

    pub(super) async fn publish(&self, lease: Option<&Lease>, address: &Address, listening: Option<(NonZero<u16>, SocketAddr)>) -> Result<Option<Published>, DeploymentError> {
        let Some((port, target)) = listening else { return Ok(None) };
        let endpoint = self.endpoints(self.recorded.checkout.as_ref()).remove(address);
        match lease.zip(endpoint) {
            None => Ok(Some(Published { port, host: target, url: None })),
            Some((lease, Endpoint { host, url, .. })) => {
                lease.addresses.direct(address, Upstream::At(target)).await?;
                Ok(Some(Published { port, host, url: Some(url) }))
            }
        }
    }

    pub(super) async fn reach(&self, docker: &Docker, lease: Option<&Lease>, address: &Address, container: &str) -> Result<Option<(Serving, Option<NonZero<u16>>)>, DeploymentError> {
        let Some(running) = docker.container(container).await?.filter(Container::is_running) else { return Ok(None) };
        let port = match address.segments() {
            [Segment::App(app), Segment::Process(process)] => self.document.app(app).and_then(|app| app.serving_port(app.process(process)?)),
            [Segment::Container(name)] => self.declared.resources.containers.iter().find(|container| container.id.name() == name).and_then(|container| container.port),
            _ => None,
        };
        let listening = port.and_then(|port| Some((port, running.endpoint(port, IpAddr::is_loopback)?)));
        let container_port = listening.and_then(|(_, socket)| NonZero::new(socket.port()));
        let published = self.publish(lease, address, listening).await?;
        let restarts = u32::try_from(running.restarts).unwrap_or(u32::MAX);
        Ok(Some((Serving { source: None, container: Some(running.id), ports: published.into_iter().collect(), restarts, since: Timestamp::now() }, container_port)))
    }

    // --- [DECLARATIONS]

    pub(super) fn apps(&self) -> impl Iterator<Item = &'run App> {
        let selected = self.selected.processes.iter().map(|run| run.process.app.name()).collect::<BTreeSet<_>>();
        self.document.apps.iter().filter(move |app| selected.contains(app.id.name()))
    }

    fn addressees(&self) -> BTreeSet<Address> {
        let processes = self.selected.processes.iter().map(|run| Address::from(&run.process));
        let Resources { containers, daemons, .. } = &self.selected.resources;
        let services = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let programs = processes.chain(services).chain(self.scope.commands().cloned()).collect::<BTreeSet<_>>();
        let dependencies = &self.declared.dependencies;
        let connected = dependencies.connections().filter(|(reader, _)| programs.iter().any(|program| reader.contains(program))).map(|(_, peer)| peer);
        let named = programs.iter().flat_map(|program| dependencies.references(program)).chain(connected).cloned().collect::<BTreeSet<_>>();
        &programs | &named
    }

    fn components(&self) -> BTreeSet<Address> {
        let continuous = self.selected.processes.iter().filter(|run| !run.trigger.is_task()).map(|run| Address::from(&run.process));
        let containers = self.selected.resources.containers.iter().map(|container| Address::from(&container.id));
        continuous.chain(containers).chain(self.instances().iter().map(Instance::address)).collect()
    }

    pub(super) fn needs_docker(&self) -> bool {
        let Resources { containers, volumes, .. } = &self.selected.resources;
        let is_unused = containers.is_empty() && self.instances().is_empty() && volumes.is_empty() && self.selected.processes.is_empty();
        !is_unused || self.external().any(|bound| bound.reconciled().is_some())
    }

    pub(super) fn is_session(&self) -> bool { self.scope != Scope::Installed }

    pub(super) const fn is_partial(&self) -> bool { matches!(self.scope, Scope::Session(Some(_))) }

    pub(super) fn is_left_alone(&self, address: &Address) -> bool { self.declared.dependencies.declares(address) && !self.selected.dependencies.declares(address) }

    pub(super) fn instances(&self) -> &[Instance] { self.connections.as_ref().map_or(self.selected.resources.instances.as_slice(), |_| &[]) }

    pub(super) fn external(&self) -> impl Iterator<Item = ExternalRequest<'_>> {
        let bound = ExternalRequest::declared(self.values().view());
        bound.filter(|bound| self.selected.dependencies.declares(&bound.address.root().clone().into()))
    }

    pub(super) fn scopes(&self) -> BTreeSet<supervision::Scope> {
        let Resources { containers, daemons, .. } = &self.selected.resources;
        let expiring = containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })) || self.has_workloads();
        daemons.iter().map(|daemon| daemon.scope).chain(expiring.then_some(supervision::Scope::User)).collect()
    }

    pub(super) fn has_workloads(&self) -> bool {
        let Resources { containers, daemons, .. } = &self.selected.resources;
        daemons.iter().any(|daemon| daemon.schedule.is_some()) || containers.iter().any(|container| container.run == container::Run::Manual)
    }

    pub(super) fn owner(&self, docker: &Docker, daemon: &Daemon) -> Result<Option<Owner>, DeploymentError> {
        self.is_session().then(|| Ok(SessionProcess::observed(&self.host.home, &self.host.engine, docker, daemon)?.owner(&self.stack.project.name))).transpose()
    }

    pub(super) async fn schemas(&self) -> (SchemaInputs, Vec<(Address, Arc<DeploymentError>)>) {
        let served = DeclaredSchema::served(self.instances()).filter(|schema| self.selected.dependencies.declares(&schema.owner));
        let declared = served.chain(self.external().filter_map(|bound| bound.schema()));
        let (schemas, unread) = SchemaInputs::capture(async |folder: &Path| self.host.read_sql(folder).await, declared, self.bound).await;
        (schemas, unread.into_iter().map(|(owner, failure)| (owner, Arc::new(self.sourced(failure)))).collect())
    }

    pub(super) fn resolved(&self, inputs: &SchemaInputs) -> (Services<'_>, Vec<(Address, DeploymentError)>) {
        Services::resolve(
            (&self.stack.project, None),
            self.instances(),
            (&self.document.local.postgres, const { &BTreeMap::new() }),
            self.bound,
            inputs,
            |instance| instance.memory.or_else(|| instance.hosting.memory(instance.category).filter(|_| matches!(instance.hosting, ServiceEngine::Valkey | ServiceEngine::Redis))),
            |owner| self.selected.dependencies.declares(owner) && !inputs.is_unread(owner),
        )
    }

    pub(super) async fn exchange(&self, run: &Run, state: &Snapshot, is_running: impl Fn(&Name) -> bool) -> MessageExchange {
        MessageExchange::read(&Operator::connecting(run, self.document, None, self.host), run, self.instances(), (state, state.into()), is_running).await
    }

    pub(super) fn keeps(&self, state: &Snapshot, address: &Address) -> bool { state.protection(address).is_some() && !self.declared.dependencies.declares(address) }

    pub(super) fn daemons(&self) -> Result<(ProjectServices<'_>, Vec<Service>, Vec<(Address, DeploymentError)>), DeploymentError> {
        let (host, services) = (self.host, ProjectServices::new(manager(Machine::LOCAL, &self.host.home), &self.stack.project, None, None, self.bound));
        let driver = self.has_workloads().then(|| crate::application::workloads::Local::service(host, self.document, &self.stack.project)).transpose()?;
        let (wanted, failures) = services.configured(&self.selected.resources.daemons, &host.root, self.values(), |_| true);
        Ok((services, wanted.into_iter().chain(driver).collect(), failures))
    }

    pub(super) async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, Supervised), DeploymentError> {
        let (services, wanted, unfilled) = self.daemons()?;
        let reading = async {
            let plan = services.plan(&wanted).await?;
            let changes = plan.stages().flatten().filter_map(|change| Some((Address::from(&services.daemon_id(&change.service.name)?), change)));
            let pending = self.selected.resources.daemons.iter().map(|daemon| (Address::from(&daemon.id), services.unresolved(daemon, self.values(), iter::empty())));
            let changes = changes.filter(|(daemon, _)| !self.keeps(state, daemon) && !self.is_left_alone(daemon));
            let mut read = Supervised::read(&wanted, state, &pending.collect(), changes);
            read.failures.extend(unfilled.into_iter().map(|(owner, error)| error.at(owner)));
            Ok::<_, DeploymentError>(read)
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(self.host, &scopes), reading);
        both(installed, supervised)
    }

    pub(super) async fn operations(
        &self,
        services: &Services<'_>,
        (docker, daemon, owner): (&Docker, &Daemon, Option<&Owner>),
        (observed, awaited): (&Observation, &BTreeSet<Name>),
        state: &Snapshot,
        claim: Option<&Claim>,
        refused: &BTreeSet<NonZero<u16>>,
    ) -> Result<(Record, Operations), DeploymentError> {
        let (Self { host, stack: Stack { project, .. }, declared: Intent { dependencies: declared, .. }, bound, .. }, instances, containers) =
            (self, self.instances(), &self.selected.resources.containers);
        let kept = state.kept_units(project, awaited, |address| declared.declares(address));
        let serving = observed.containers.iter().filter(|held| kept.contains(held.name.as_str())).map(|held| held.id.clone()).collect();
        let resolving =
            async || resolve_images((docker, &daemon.platform), containers.iter().map(|container| container.image.as_ref()), self.registries.client(self.document, self.host, None)?, *bound).await;
        let images = OptionFuture::from((!containers.is_empty()).then(resolving)).await.transpose()?.unwrap_or_default();
        let (placed, misplaced) = state.services.clone().place(instances.iter().map(|instance| (instance, instance.hosting)));
        let renames = self.document.renames(None);
        let (drawn, undrawn) = services.credentials(placed, &state.volumes, observed, claim.map(|_| (docker, &renames))).await;
        let unusable = misplaced.into_iter().map(|(address, error)| (address, error.into())).chain(undrawn).unique_by(|(address, _)| address.clone()).collect();
        let (Records { ports: elsewhere, .. }, _) = Records::read(EngineHome::User(&host.home)).await?;
        let (recorded, occupied) = (drawn.ports(None), published_ports(&observed.containers));
        let (assigned, _) =
            assign_ports(&recorded, services.ports(|_| false).map(|(name, listening)| (name.clone(), listening)), &occupied, refused, ports::lasting(&elsewhere), async |port| ports::reserve([port]))
                .await?;
        let record = drawn.with_ports(None, assigned);
        let durable = durable(observed).map(str::to_owned).collect();
        let home = owner.map_or_else(|| home_identity(EngineHome::User(&host.home)), |owner| Ok(owner.home.clone()))?;
        let lifetime = owner.map_or(ServiceLifetime::Durable, |owner| ServiceLifetime::Session { owner, durable: &durable });
        let policy = Policy { serving, home: Some(home), keeps_undeclared: owner.is_some(), .. };
        let image = |reference: &_| {
            let resolved = images.get(reference).ok_or_else(|| DockerError::Missing { subject: ToString::to_string(reference) })?;
            Ok(resolved.clone()?)
        };
        let mounts = containers::mounts(claim, &state.volumes, (docker, project, observed), None, containers, &image).await?;
        let environments = containers
            .iter()
            .map(|container| self.values().container(container))
            .filter(|program| !program.is_deferred())
            .map(|program| (program.owner().clone(), program.resolve(&Unstarted).map_err(|failure| Arc::new(self.sourced(failure)))))
            .collect();
        let operations = services
            .changes(
                &ContainerHost {
                    files: host,
                    docker,
                    daemon,
                    machine: None,
                    declared: containers,
                    ingress: None,
                    ports: BTreeMap::new(),
                    private: None,
                    addresses: vec![Ipv4Addr::LOCALHOST.into()],
                    mounts,
                    environments,
                    lifetime,
                },
                &record,
                unusable,
                (observed, policy),
                image,
            )
            .await?;
        let plan = match operations.unread.as_slice() {
            [] => operations.plan,
            _ => operations.plan.without_removals(),
        };
        Ok((record, Operations { plan, ..operations }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn runs(project: &Project, observed: &Observation, server: &Name) -> bool {
    let unit = project.container_name(server);
    observed.containers.iter().any(|held| held.name == unit.as_str() && held.is_running())
}

pub(super) fn durable(observed: &Observation) -> impl Iterator<Item = &str> {
    let outlasts = |labels: Option<&_>| matches!(Component::read(labels), Some(Component::Service { .. })) && labelled(labels, Label::Session).is_none();
    observed.containers.iter().filter(move |held| outlasts(held.labels())).map(|held| held.name.as_str())
}
