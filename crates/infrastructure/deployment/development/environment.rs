use core::convert::identity;
use core::future::pending;
use core::net::SocketAddr;
use core::num::NonZero;
use core::ops::Deref;
use core::{iter, mem};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, nonpoison};

use futures::FutureExt;
use futures::future::{BoxFuture, OptionFuture, Shared};
use itertools::Itertools;
use tokio::net::UnixStream;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::app::source::Source;
use zirbana::container;
use zirbana::daemon;
use zirbana::errors::Subject;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_build::WorkingTree;
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Owner, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_leases::Held;
use zirbana_machine::Machine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::Graph;
use zirbana_provisioning::history::History;
use zirbana_service_manager::{Service, supervision};

use super::addresses::{Led, draw};
use super::builds::{Artifact, Build, Files};
use super::fixtures::LeasedServers;
use super::graph::here;
use super::sessions::{SessionAction, SessionKey};
use super::settings::Settings;
use super::start::Starting;
use super::telemetry::SessionValues;
use super::{cleanup, copies};
use crate::DeploymentError;
use crate::accounts::{Secrets, requirements};
use crate::application::workloads::Local;
use crate::changes::execution::{Executed, Executor};
use crate::changes::{Protections, Reconciliation};
use crate::continuity::copies::interrupted;
use crate::definition::disclosure::Kept;
use crate::definition::target::local_intent;
use crate::definition::values::{Endpoint, LocalValues, Reader};
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::host::progress::{Phase, Progress, Published};
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{ProjectServices, located, manager, trust};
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
    Data(BTreeSet<Target>),
}

impl Scope {
    fn commands(&self) -> impl Iterator<Item = &Address> {
        let targets = if let Self::Session(targets) = self { targets.as_ref() } else { None };
        targets.into_iter().flatten().filter_map(|target| if let Target::Command(program) = target { Some(program) } else { None })
    }
}

#[derive(Clone)]
pub(crate) struct Selection {
    pub(super) scope: Scope,
    pub(super) declared: Intent<()>,
    pub(crate) selected: Intent<()>,
}

// --- [ENGINE]

pub(crate) struct Lease {
    pub(super) docker: ProjectClient,
    pub(super) daemon: Daemon,
    pub(super) owner: Owner,
    pub(super) session: SessionValues,
    pub(super) held: Arc<Mutex<Held<UnixStream>>>,
    pub(super) led: nonpoison::Mutex<BTreeMap<Address, Led>>,
    pub(super) lost: Shared<BoxFuture<'static, DeploymentError>>,
}

impl Lease {
    pub(super) fn lost(&self) -> BoxFuture<'static, DeploymentError> { self.lost.clone().boxed() }
}

// --- [ATTEMPTS]

#[derive(Default)]
pub(super) struct Inputs {
    pub(super) files: Arc<Files>,
    pub(super) builds: BTreeMap<Artifact, Build>,
    pub(super) superseded: CancellationToken,
}

impl Inputs {
    pub(super) fn task(&self, task: &Address) -> Option<&String> { self.builds.values().filter(|build| build.refusal().is_none()).find_map(|build| build.source.tasks.get(task)) }

    pub(super) fn supersede(&self, is_superseded: impl Fn(&Artifact, &Build) -> bool) {
        self.superseded.cancel();
        self.builds.iter().filter(|(artifact, build)| is_superseded(artifact, build)).for_each(|(_, build)| build.superseded.cancel());
    }
}

#[derive(Default, derive_more::Debug)]
#[debug("Attempt({outcome:?})")]
pub(crate) struct Attempt {
    pub state: Arc<Snapshot>,
    pub outcome: Outcome,
    pub lease: Option<Arc<Lease>>,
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
        let restored = OptionFuture::from(self.lease.as_deref().map(|lease| lease.perform(SessionAction::Restore))).await.transpose().map(drop);
        finish(self.relays, DeploymentError::cleaned(result, restored)).await
    }
}

// --- [ENVIRONMENT]

#[derive(Clone)]
pub(crate) struct LocalEnvironment<'run> {
    pub(super) context: Context<'run>,
    pub(crate) selection: Arc<Selection>,
    pub(super) recorded: Arc<Snapshot>,
    pub(super) connections: Option<Arc<LeasedServers>>,
    pub(super) shell: Option<Secrets>,
    pub(super) lease: Option<Arc<Lease>>,
}

impl<'run> Deref for LocalEnvironment<'run> {
    type Target = Context<'run>;

    fn deref(&self) -> &Context<'run> { &self.context }
}

impl Site for &LocalEnvironment<'_> {}

impl<'run> LocalEnvironment<'run> {
    pub(crate) async fn open(context: &Context<'run>, scope: Scope) -> Result<Self, DeploymentError> {
        let opening = async || Self::select(context, scope).await?.supplied(Settings::default()).await.map(|(environment, _)| environment);
        context.run.bounded(opening).await
    }

    pub(super) async fn select(context: &Context<'run>, scope: Scope) -> Result<Self, DeploymentError> {
        let recorded = Arc::new(context.state().await?);
        let declared = local_intent(context.document, &recorded.native())?;
        let mut selected = match &scope {
            Scope::Installed => Intent { processes: Vec::new(), ..declared.clone() },
            Scope::Session(None) => declared.clone(),
            Scope::Session(Some(targets)) | Scope::Data(targets) => {
                let interrupted = interrupted(&recorded).filter(|owner| declared.dependencies.declares(owner)).map(Target::Component);
                declared.select(&targets.iter().cloned().chain(interrupted).collect())?
            }
        };
        let refused = ExternalRequest::declared(&context.view).flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect::<Vec<_>>()).collect::<BTreeSet<_>>();
        selected.processes.retain(|run| !refused.contains(&run.address()));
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
        let required = requirements::application(&self.view, |app| apps.contains(app)).into_iter();
        let required = required.filter(|(_, subject)| matches!(subject, Subject::Declared(address) if is_run(address))).collect::<Vec<_>>();
        let is_bound = ExternalRequest::declared(&self.view).next().is_some();
        let shell = Secrets::application_if(&self, self.run, self.host, is_bound || !required.is_empty()).await?;
        let (_, secrets) = settings.resolve(self.document, &shell, self.host.started);
        let environment = Self { context: self.context.with_secrets(secrets), ..self };
        let values = environment.values();
        let programs = values.programs().chain(environment.view.apps().flat_map(|app| values.build(app)));
        let unavailable = programs.filter(|program| is_run(program.owner())).flat_map(|program| program.unavailable()).unique();
        let missing = requirements::unheld(required, |variable| values.secrets.contains_key(variable), false);
        DeploymentError::all(unavailable.chain(missing.err().into_iter().flatten()).map(DeploymentError::from))?;
        Ok((environment, shell))
    }

    // --- [VALUES]

    pub(crate) fn suppliers<'held>(&'held self, reader: Reader, state: &'held Snapshot) -> LocalValues<'held> {
        let endpoints = match reader {
            Reader::Daemon => self.endpoints(state.checkout.clone().map(Checkout::without_session).as_ref()),
            Reader::Container | Reader::Program | Reader::Browser => self.endpoints(state.checkout.as_ref()),
        };
        let (apps, instances, record) = match self.connections.as_deref() {
            Some(LeasedServers { document, instances, record }) => (&document.apps, instances, record),
            None => (&self.document.apps, &self.selection.declared.resources.instances, &state.services),
        };
        LocalValues::new(self.values(), reader, apps, instances, record, endpoints)
    }

    pub(super) fn app_values<'held>(&'held self, app: &App, state: &'held Snapshot) -> LocalValues<'held> {
        self.suppliers(if let Source::Files(_) = app.source { Reader::Browser } else { Reader::Container }, state)
    }

    pub(super) fn daemon_values<'held>(&'held self, daemon: &daemon::Daemon<supervision::Scope>, state: &'held Snapshot) -> LocalValues<'held> {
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
            let files = self.run.bounded(async || environment.files(tree).await).await?;
            let building = files.sources.iter().map(async |(artifact, source)| {
                let report = |phase| self.run.progressed(Progress::Change { address: artifact.address(), phase });
                report(Phase::Preparing);
                let outcome = Some(Ok(environment.build(artifact, source).await?));
                report(Phase::Completed);
                Ok::<_, DeploymentError>((artifact.clone(), Build { outcome, ..Build::new(source) }))
            });
            let builds = DeploymentError::settled(building).await?;
            let inputs = Inputs { files: Arc::new(files), builds, ..Inputs::default() };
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
        let components = self.components();
        let substituted = match &self.lease {
            Some(lease) => self.run.bounded(async || lease.perform(SessionAction::Hold(components.clone())).await).await?.substituted,
            None => BTreeSet::new(),
        };
        attempt.history.retain(|address| !substituted.contains(address));
        let attempting = self.occupied(self.guest(), async |claimed| {
            let environment = self.run.bounded(async || self.record(claimed).await).await?.starting(inputs, &attempt.history, &substituted);
            let state = claimed.state();
            let desired = environment.desired(&state, self.lease.is_some(), inputs)?;
            let graph = Reconciliation { state: &state, protections: Protections::from(&self.view), .. }.graph(desired, identity)?;
            Box::pin(environment.perform(claimed, graph, inputs, attempt)).await;
            Ok(())
        });
        attempting.await?;
        if let Some(lease) = &self.lease
            && let Err(failure) = lease.perform(SessionAction::Retain(components)).await
        {
            tracing::warn!(error = %failure, "could not give back what this session no longer starts");
        }
        Ok(())
    }

    fn starting(self, inputs: &Inputs, history: &History<Infrastructure, DeploymentError>, substituted: &BTreeSet<Address>) -> Self {
        let mut selection = Selection::clone(&self.selection);
        selection.selected.processes.retain(|run| {
            let is_unbuilt = run.trigger != Trigger::Release && self.image(inputs, &run.process).is_none();
            !(substituted.contains(&run.address()) || is_unbuilt && history.completed(&run.address()).is_some())
        });
        Self { selection: Arc::new(selection), ..self }
    }

    async fn perform(&self, claimed: &Claimed<'_, Context<'_>>, graph: Graph<Infrastructure>, inputs: &Inputs, attempt: &mut Attempt) {
        let runtime = here(StepKind::Runtime);
        let (graph, refused) = attempt.history.resume(graph, |address| *address == runtime);
        let works = graph.iter().map(|change| (change.address.clone(), change.work.clone())).collect();
        let starting = Starting::new(self, *claimed, inputs);
        claimed.claim.begin(claimed.claim.id(), None);
        let engines = || starting.docker().map(|docker| docker.docker.clone()).into_iter().collect::<Vec<_>>();
        let executor = Executor { claimed: *claimed, drain: Some(inputs.superseded.clone()), lost: self.lease.as_deref().map(Lease::lost), engines: &engines, .. };
        let executing = executor.execute(graph, async |step| match refused.get(&step.change.address) {
            Some(refusal) => Err(refusal.clone()),
            None => Box::pin(starting.perform(step)).await.map_err(|failure| self.located(failure)),
        });
        let Executed { execution, ended } = executing.await;
        attempt.history.record(works, &execution, |error| !error.class().is_transient());
        attempt.outcome = Outcome::of(execution.unfinished, ended);
        attempt.state = claimed.state();
        let former = starting.into_relays().map(|started| mem::replace(&mut attempt.relays, started));
        let finished = finish(former.unwrap_or_default(), Ok(())).await;
        finished.unwrap_or_else(|failure| tracing::warn!(error = %failure, "could not end what delivered messages before the edit"));
    }

    // --- [ADDRESSES]

    async fn lease(&self) -> Result<(Arc<Lease>, Arc<Snapshot>), DeploymentError> {
        let leasing = async || {
            tracing::info!(project = self.project.name, "waiting for the session");
            copies::announce(&self.recorded);
            let recorded = self.occupied(self.guest(), async |claimed| Ok(claimed.state())).await?;
            self.join_session(Some(self), recorded.checkout.as_ref()).await.map(|lease| (lease, recorded))
        };
        self.run.bounded(async || Box::pin(leasing()).await.map_err(|source| source.at(here(StepKind::Runtime)))).await
    }

    pub(super) fn leased(&self) -> Result<&Lease, DeploymentError> { self.lease.as_deref().ok_or_else(|| DeploymentError::unresolved("a local Docker engine")) }

    pub(super) async fn addressed(self) -> Result<Self, DeploymentError> {
        let addressees = self.addressees();
        let undrawn = |state: &Snapshot| addressees.iter().filter(|workload| !state.checkout.as_ref().is_some_and(|checkout| checkout.ports.contains_key(*workload))).cloned().collect::<BTreeSet<_>>();
        let (lease, mut recorded) = match &self.lease {
            None if self.needs_docker() => self.lease().await.map(|(lease, recorded)| (Some(lease), recorded))?,
            None if !undrawn(&self.recorded).is_empty() => {
                let drawing = self.occupied(self.guest(), async |claimed| {
                    let drawn = draw(self.home(), undrawn(&claimed.state())).await?;
                    claimed.claim.update(|state| state.checkout.as_mut().map_or_default(|checkout| checkout.ports.extend(drawn))).await?;
                    Ok(claimed.state())
                });
                (None, drawing.await?)
            }
            Some(lease) if self.recorded.checkout.is_none() => (Some(Arc::clone(lease)), self.occupied(self.guest(), async |claimed| Ok(claimed.state())).await?),
            lease => (lease.clone(), Arc::clone(&self.recorded)),
        };
        if let Some(lease) = &lease
            && let Some(checkout) = Arc::make_mut(&mut recorded).checkout.as_mut()
        {
            let opened = self.run.bounded(async || lease.open(&checkout.ports, addressees).await).await?;
            let moved = opened.iter().filter_map(|(workload, port)| Some((workload, checkout.ports.get(workload).filter(|former| *former != port)?, port)));
            moved.for_each(|(workload, former, port)| tracing::warn!(%workload, former, port, "another program holds the port of this address, so it has a new one"));
            checkout.ports.extend(opened);
        }
        Ok(Self { recorded, lease, ..self })
    }

    async fn record(&self, claimed: &Claimed<'_, Context<'_>>) -> Result<Self, DeploymentError> {
        let ports = self.recorded.checkout.as_ref().map_or_default(|checkout| checkout.ports.clone());
        claimed.claim.update(|state| state.checkout.as_mut().map_or_default(|checkout| checkout.ports.extend(ports))).await?;
        let leased = self.connections.iter().flat_map(|_| self.apps().flat_map(|app| app.resources.keys().filter_map(move |key| app.address(key)))).collect::<BTreeSet<_>>();
        claimed.intend_seeds(&leased.iter().collect()).await?;
        let Some(shell) = &self.shell else { return Ok(self.clone()) };
        let secrets = Settings::settle(self, shell).await?;
        Ok(Self { context: self.context.clone().with_secrets(secrets), ..self.clone() })
    }

    pub(super) async fn publish(&self, address: &Address, container: &str, endpoint: Option<(NonZero<u16>, SocketAddr)>) -> Result<Vec<Published>, DeploymentError> {
        let Some((port, target)) = endpoint else { return Ok(Vec::new()) };
        let Some((lease, Endpoint { host, url, .. })) = self.lease.as_ref().zip(self.endpoints(self.recorded.checkout.as_ref()).remove(address)) else {
            return Ok(vec![Published { port, host: target, url: None }]);
        };
        let published = Published { port, host, url: Some(url) };
        lease.lead(address, container, target, published.clone()).await?;
        Ok(vec![published])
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

    pub(super) fn instances(&self) -> &[Instance] { &self.selection.selected.resources.instances }

    pub(super) fn external(&self) -> impl Iterator<Item = ExternalRequest<'run>> {
        ExternalRequest::declared(&self.view).filter(|bound| self.selection.selected.dependencies.declares(&bound.address.owner()))
    }

    // --- [SERVICES]

    fn requests(&self, schemas: &SchemaInputs) -> impl Iterator<Item = ServiceRequest<'_>> {
        self.instances().iter().map(move |source| ServiceRequest::new(source, schemas, |owner| self.selection.selected.dependencies.declares(owner) && !schemas.is_unread(owner)))
    }

    pub(super) fn services(&'run self, docker: &'run ProjectClient, daemon: &'run Daemon, schemas: &SchemaInputs) -> Services<'run, &'run Self> {
        let requests = self.requests(schemas).filter(|request| request.server().is_ok()).collect();
        let session = self.lease.as_ref().map(|lease| &lease.owner);
        Services { site: self, context: self, docker, daemon, requests, containers: &self.selection.selected.resources.containers, session, .. }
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
        let unresolved = self.requests(&schemas).flat_map(|request| request.refusals().collect::<Vec<_>>());
        let unread = unread.into_iter().chain(unresolved).map(|(owner, failure)| (owner, self.located(failure))).collect();
        Files { schemas, unread, ..Files::default() }
    }

    // --- [DAEMONS]

    pub(super) fn scopes(&self) -> BTreeSet<supervision::Scope> {
        let Resources { containers, daemons, .. } = &self.selection.selected.resources;
        let expiring = containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })) || self.has_workloads();
        daemons.iter().map(|daemon| daemon.scope).chain(expiring.then_some(supervision::Scope::User)).collect()
    }

    fn has_workloads(&self) -> bool { self.selection.selected.deferred().any(|program| program.kind() != Kind::Process) }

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

impl Context<'_> {
    pub(super) async fn join_session(&self, declared: Option<&Context<'_>>, recorded: Option<&Checkout>) -> Result<Arc<Lease>, DeploymentError> {
        let Self { run, host, project, .. } = self;
        let (docker, daemon) = LocalEngine::find(self.home())?.start(run, declared).await?;
        recorded.map_or(Ok(()), |checkout| checkout.require(Some(&daemon.id)))?;
        let process = host.sessions(&docker, &daemon)?;
        let mut connection = process.client().await?;
        let (held, session) = process.session(SessionKey::of(project)).await?;
        let lost = async move { DeploymentError::from(connection.closed().await).during("hold the session") };
        let (docker, owner) = (docker.project(project, run.parallel), process.owner(&project.name));
        Ok(Arc::new(Lease { docker, daemon, owner, session, held: Arc::new(Mutex::new(held)), led: nonpoison::Mutex::default(), lost: lost.boxed().shared() }))
    }

    pub async fn plan_checkout(&self) -> Result<Plan, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed).await?;
        let planned = self.run.bounded(async || Box::pin(environment.planned((&*environment.recorded).into())).await).await;
        planned.map(|(plan, _)| plan)
    }

    pub async fn apply_checkout(&self) -> Result<Applied, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed).await?;
        let applying = environment.occupied(environment.guest(), async |claimed| {
            let (mut plan, files) = self.run.bounded(async || environment.planned(claimed.claim.into()).await).await?;
            let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::unplanned(&plan.environment))?;
            let declared = graph.iter().map(|change| change.address.clone()).chain(self.document.apps.iter().map(|app| Address::from(&app.id))).collect::<BTreeSet<_>>();
            let forgetting = claimed.claim.update(|state| {
                state.guard(&Protections::from(&self.view), |_| true);
                state.forget(|address| declared.iter().any(|owner| owner.contains(address)));
            });
            forgetting.await?;
            let inputs = Inputs { files, ..Inputs::default() };
            let mut attempt = Attempt::default();
            Box::pin(environment.perform(claimed, graph, &inputs, &mut attempt)).await;
            Ok(Applied { plan, outcome: attempt.outcome })
        });
        Box::pin(applying).await
    }
}
