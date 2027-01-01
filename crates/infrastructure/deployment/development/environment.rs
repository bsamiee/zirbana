use core::convert::identity;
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
use zirbana::daemon;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_docker::ports::{lasting, reserve};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Owner, ProjectClient};
use zirbana_jobs::postgres::OutboxRelay;
use zirbana_leases::Held;
use zirbana_machine::Machine;
use zirbana_placement::placement::Intent;
use zirbana_placement::resources::Resources;
use zirbana_placement::selection::Target;
use zirbana_placement::services::Instance;
use zirbana_provisioning::history::History;
use zirbana_service_manager::{Service, supervision};

use super::addresses::Led;
use super::builds::{Artifact, Build, Files};
use super::fixtures::LeasedServers;
use super::graph::here;
use super::sessions::{SessionAction, SessionKey, SessionProcess};
use super::settings::Settings;
use super::telemetry::SessionValues;
use super::values::{LocalValues, Reader};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::workloads::Local;
use crate::changes::{Protections, Reconciliation};
use crate::continuity::copies::interrupted;
use crate::definition::target::local_intent;
use crate::errors::both;
use crate::host::docker::LocalEngine;
use crate::host::paths::EngineHome;
use crate::host::progress::{Phase, Progress};
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{ProjectServices, located, manager, trust};
use crate::operator::{Claimed, Context};
use crate::plan::inventory::Findings;
use crate::plan::report::{Changes, Plan};
use crate::plan::requirements;
use crate::releases::{Applied, Outcome};
use crate::services::external::ExternalRequest;
use crate::services::hosts::{ServiceRequest, Services, Site};
use crate::services::postgres::queues::MessageExchange;
use crate::services::postgres::queues::relays::finish;
use crate::services::postgres::schemas::{DeclaredSchema, SchemaInputs};
use crate::state::Snapshot;
use crate::state::checkouts::{Checkout, CheckoutDocker, PublishedWorkload, Records, listening};
use crate::state::record::assign_ports;
use crate::state::work::Infrastructure;
use crate::state::work::steps::StepKind;

// --- [TYPES] ---------------------------------------------------------------------------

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
    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let result = DeploymentError::cleaned(result, DeploymentError::all(self.outcome.into_errors()));
        let restored = OptionFuture::from(self.lease.as_deref().map(|lease| lease.perform(SessionAction::Restore))).await.transpose().map(drop);
        finish(self.relays, DeploymentError::cleaned(result, restored)).await
    }
}

#[derive(Clone)]
pub(crate) struct LocalEnvironment<'run> {
    pub(super) context: Context<'run>,
    pub(crate) selection: Arc<Selection>,
    pub(super) recorded: Arc<Snapshot>,
    pub(super) connections: Option<Arc<LeasedServers>>,
    pub(super) shell: Option<Secrets>,
    pub(super) lease: Option<Arc<Lease>>,
}

impl<'run> LocalEnvironment<'run> {
    pub(crate) async fn open(context: &Context<'run>, scope: Scope) -> Result<Self, DeploymentError> { context.run.bounded(async || Self::select(context, scope).await?.supplied(None).await).await }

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
        let (daemons, failures) = located(&Machine::LOCAL, &context.host.path, daemons).await;
        DeploymentError::all(failures.into_values())?;
        selected.resources.daemons = daemons;
        Ok(Self { context: context.clone(), selection: Arc::new(Selection { scope, declared, selected }), recorded, connections: None, shell: None, lease: None })
    }

    pub(super) async fn supplied(self, settings: Option<Settings>) -> Result<Self, DeploymentError> {
        let (apps, selection) = (self.apps().map(|app| app.id.name()).collect::<BTreeSet<_>>(), Arc::clone(&self.selection));
        let is_run = |address: &Address| {
            let owner = address.root();
            owner.try_as_app_ref().map_or_else(|| selection.selected.dependencies.declares(&owner.clone().into()), |app| apps.contains(app))
        };
        let required = requirements::application(&self.view, |app| apps.contains(app)).into_iter();
        let required = required.filter(|(_, reader)| is_run(reader)).collect::<Vec<_>>();
        let is_bound = ExternalRequest::declared(&self.view).next().is_some();
        let shell = Secrets::application_if(&self, self.run, self.host, is_bound || !required.is_empty()).await?;
        let is_kept = settings.is_some();
        let (_, secrets) = settings.unwrap_or_default().resolve(self.document, &shell, self.run.started);
        let environment = Self { context: self.context.with_secrets(secrets), shell: is_kept.then_some(shell), ..self };
        let values = environment.values();
        let programs = values.programs().chain(environment.view.apps().flat_map(|app| values.build(app)));
        let unavailable = programs.filter(|program| is_run(program.owner())).flat_map(|program| program.unavailable()).unique();
        DeploymentError::all(unavailable.chain(requirements::unheld(required, &environment.secrets)).map(DeploymentError::from))?;
        Ok(environment)
    }

    pub(crate) fn endpoints(&self, checkout: Option<&Checkout>) -> BTreeMap<Address, PublishedWorkload> { checkout.map_or_default(|checkout| checkout.endpoints(&self.project, self.document)) }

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

    pub(super) fn leased(&self) -> Result<&Lease, DeploymentError> { self.lease.as_deref().ok_or_else(|| DeploymentError::unresolved("a local Docker engine")) }
    pub(super) fn is_session(&self) -> bool { self.selection.scope != Scope::Installed }
    pub(super) fn instances(&self) -> &[Instance] { &self.selection.selected.resources.instances }
    pub(super) fn runs(&self, observed: &Observation, server: &Name) -> bool { observed.running(&self.project.container_name(server)).is_some() }

    pub(super) fn app_values<'held>(&'held self, app: &App, state: &'held Snapshot) -> LocalValues<'held> {
        self.suppliers(if let Source::Files(_) = app.source { Reader::Browser } else { Reader::Container }, state)
    }

    pub(super) fn daemon_values<'held>(&'held self, daemon: &daemon::Daemon<supervision::Scope>, state: &'held Snapshot) -> LocalValues<'held> {
        self.suppliers(Reader::Daemon, state).trusting(trust(EngineHome::new(daemon.scope, &self.host.home), &self.project))
    }

    pub(super) fn apps(&self) -> impl Iterator<Item = &'run App> {
        let selected = self.selection.selected.processes.iter().map(|run| run.process.app.name()).collect::<BTreeSet<_>>();
        self.document.apps.iter().filter(move |app| selected.contains(app.id.name()))
    }

    pub(super) fn needs_docker(&self) -> bool {
        let Intent { resources: Resources { containers, volumes, .. }, processes, .. } = &self.selection.selected;
        let is_used = !(containers.is_empty() && volumes.is_empty() && processes.is_empty() && self.instances().is_empty());
        is_used || self.selection.scope.commands().any(|program| program.kind() == Kind::Process) || self.external().any(|bound| bound.reconciled().is_some())
    }

    pub(super) fn external(&self) -> impl Iterator<Item = ExternalRequest<'run>> {
        ExternalRequest::declared(&self.view).filter(|bound| self.selection.selected.dependencies.declares(&bound.address.owner()))
    }

    pub(super) fn services(&'run self, docker: &'run ProjectClient, daemon: &'run Daemon, schemas: &SchemaInputs) -> Services<'run, &'run Self> {
        let requests = self.requests(schemas).filter(|request| request.server().is_ok()).collect();
        let session = self.lease.as_ref().map(|lease| &lease.owner);
        Services { site: self, context: self, docker, daemon, requests, containers: &self.selection.selected.resources.containers, session, .. }
    }

    pub(super) fn kept_containers(&self, state: &Snapshot, exchange: &MessageExchange) -> BTreeSet<String> {
        state.kept_units(&self.project, &exchange.awaited(), &self.selection.declared.dependencies)
    }

    pub(super) fn scopes(&self) -> BTreeSet<supervision::Scope> {
        let Resources { containers, daemons, .. } = &self.selection.selected.resources;
        let expiring = containers.iter().any(|container| container.lifetime.is_some()) || self.has_workloads();
        daemons.iter().map(|daemon| daemon.scope).chain(expiring.then_some(supervision::Scope::User)).collect()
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

    pub(crate) async fn start(&self) -> Attempt {
        let mut attempt = Attempt { state: Arc::clone(&self.recorded), ..Attempt::default() };
        let starting = async {
            let environment = self.clone().addressed().await?;
            (attempt.state, attempt.lease) = (Arc::clone(&environment.recorded), environment.lease.clone());
            if environment.lease.is_none() && environment.selection.selected.resources.daemons.is_empty() {
                return Ok(());
            }
            let files = self.run.bounded(async || environment.files(None).await).await?;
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

    pub(super) async fn addressed(self) -> Result<Self, DeploymentError> {
        let (addressees, is_joining) = (self.addressees(), self.lease.is_none() && self.needs_docker());
        let ports = self.recorded.checkout.as_ref().map(|checkout| &checkout.ports);
        let is_recorded = self.lease.is_some() && ports.is_some() || addressees.iter().all(|workload| ports.is_some_and(|ports| ports.contains_key(workload)));
        if is_joining {
            tracing::info!(project = self.project.name, "waiting for the session");
            let expires = self.recorded.copy.as_ref().and_then(|copy| copy.expires);
            expires.into_iter().for_each(|expires| tracing::info!(%expires, "this checkout holds a copy, and all of its data is removed then"));
        }
        let entering = (is_joining || !is_recorded).then(|| {
            self.occupied(self.guest(), async |claimed| {
                let ports = claimed.state().checkout.as_ref().map_or_default(|checkout| checkout.ports.clone());
                let (Records { ports: elsewhere, .. }, _) = Records::read(self.home()).await?;
                let (drawn, _reserved) = assign_ports(&ports, addressees.clone(), &ports.values().copied().collect(), &BTreeSet::new(), lasting(&elsewhere), async |port| reserve([port])).await?;
                claimed.claim.update(|state| state.checkout.as_mut().map_or_default(|checkout| checkout.ports.extend(drawn))).await?;
                Ok(claimed.state())
            })
        });
        let mut recorded = OptionFuture::from(entering).await.transpose()?.unwrap_or_else(|| Arc::clone(&self.recorded));
        let joining = async || self.join_session(Some(&self), recorded.checkout.as_ref()).await.map_err(|source| source.at(here(StepKind::Runtime)));
        let lease = if is_joining { Some(self.run.bounded(joining).await?) } else { self.lease.clone() };
        if let Some(lease) = &lease
            && let Some(checkout) = Arc::make_mut(&mut recorded).checkout.as_mut()
        {
            let ports = addressees.iter().map(|workload| (workload.clone(), checkout.ports.get(workload).copied())).collect();
            let opened = self.run.bounded(async || lease.perform(SessionAction::Listen(ports)).await).await?.ports;
            let moved = opened.iter().filter_map(|(workload, port)| Some((workload, checkout.ports.get(workload).filter(|former| *former != port)?, port)));
            moved.for_each(|(workload, former, port)| tracing::warn!(%workload, former, port, "another program holds the port of this address, so it has a new one"));
            checkout.ports.extend(opened);
        }
        Ok(Self { recorded, lease, ..self })
    }

    pub(super) async fn exchange(&self, state: &Snapshot, is_running: impl Fn(&Name) -> bool) -> MessageExchange { MessageExchange::read(self, self.instances(), state.into(), is_running).await }

    pub(super) async fn schemas(&self) -> Files {
        let served = DeclaredSchema::served(self.instances()).filter(|schema| self.selection.selected.dependencies.declares(&schema.owner));
        let declared = served.chain(self.external().filter_map(|bound| bound.schema()));
        let schemas = SchemaInputs::capture(async |folder: &Path| self.host.read_sql(folder).await, declared, self.run.parallel).await;
        let unresolved = self.requests(&schemas).flat_map(|request| request.refusals().collect::<Vec<_>>());
        let unread = schemas.unread().chain(unresolved).map(|(owner, failure)| (owner, self.located(failure))).collect();
        Files { schemas, unread, ..Files::default() }
    }

    pub(super) async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, (Findings, BTreeSet<Address>)), DeploymentError> {
        let (services, wanted, unfilled) = self.daemons()?;
        let reading = async {
            let plan = services.plan(&wanted).await?;
            let changes = plan.stages().flatten().filter_map(|change| Some((services.owner(&change.service.name)?, change)));
            let pending = self.selection.selected.resources.daemons.iter().map(|daemon| (Address::from(&daemon.id), services.unresolved(daemon, iter::empty())));
            let (mut findings, leaving) = Findings::of_services(&wanted, state, &pending.collect(), changes.filter(|(daemon, _)| self.is_ours(state, daemon)));
            findings.extend(unfilled);
            Ok::<_, DeploymentError>((findings, leaving))
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(self.host, &scopes), reading);
        both(installed, supervised)
    }

    fn guest(&self) -> Option<zirbana::local::Docker> { self.needs_docker().then_some(self.document.local.docker) }
    fn has_workloads(&self) -> bool { self.selection.selected.deferred().any(|program| program.kind() != Kind::Process) }

    fn addressees(&self) -> BTreeSet<Address> {
        let Intent { resources: Resources { containers, daemons, .. }, processes, .. } = &self.selection.selected;
        let services = containers.iter().map(|container| Address::from(&container.id)).chain(daemons.iter().map(|daemon| Address::from(&daemon.id)));
        let programs = processes.iter().map(|run| Address::from(&run.process)).chain(services).chain(self.selection.scope.commands().cloned()).collect::<BTreeSet<_>>();
        let dependencies = &self.selection.declared.dependencies;
        let connected = dependencies.connections().filter(|(reader, _)| programs.iter().any(|program| reader.contains(program))).map(|(_, peer)| peer);
        let named = programs.iter().flat_map(|program| dependencies.references(program)).chain(connected).cloned().collect::<BTreeSet<_>>();
        listening(&self.project, self.document).map(|(workload, ..)| workload).filter(|workload| programs.contains(workload) || named.contains(workload)).collect()
    }

    fn requests(&self, schemas: &SchemaInputs) -> impl Iterator<Item = ServiceRequest<'_>> {
        self.instances().iter().map(move |source| ServiceRequest::new(source, schemas, |owner| self.selection.selected.dependencies.declares(owner) && !schemas.is_unread(owner)))
    }

    async fn advance(&self, inputs: &Inputs, attempt: &mut Attempt) -> Result<(), DeploymentError> {
        let Intent { resources: Resources { containers, .. }, processes, .. } = &self.selection.selected;
        let continuous = processes.iter().filter(|run| !run.trigger.is_task()).map(|run| Address::from(&run.process));
        let components = continuous.chain(containers.iter().map(|container| Address::from(&container.id))).chain(self.instances().iter().map(Instance::address)).collect::<BTreeSet<_>>();
        let substituted = match &self.lease {
            Some(lease) => self.run.bounded(async || lease.perform(SessionAction::Hold(components.clone())).await).await?.substituted,
            None => BTreeSet::new(),
        };
        attempt.history.retain(|address| !substituted.contains(address));
        let attempting = self.occupied(self.guest(), async |claimed| {
            let (context, mut selection) = (self.run.bounded(async || self.record(claimed).await).await?, Selection::clone(&self.selection));
            selection.selected.processes.retain(|run| {
                let is_unbuilt = run.trigger != Trigger::Release && self.image(inputs, &run.process).is_none();
                !(substituted.contains(&run.address()) || is_unbuilt && attempt.history.completed(&run.address()).is_some())
            });
            let (environment, state) = (Self { context, selection: Arc::new(selection), ..self.clone() }, claimed.state());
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

    async fn record(&self, claimed: &Claimed<'_, Context<'_>>) -> Result<Context<'run>, DeploymentError> {
        let ports = self.recorded.checkout.as_ref().map_or_default(|checkout| checkout.ports.clone());
        claimed.claim.update(|state| state.checkout.as_mut().map_or_default(|checkout| checkout.ports.extend(ports))).await?;
        let leased = self.connections.iter().flat_map(|_| self.apps().flat_map(|app| app.resources.keys().filter_map(move |key| app.address(key)))).collect::<BTreeSet<_>>();
        claimed.intend_seeds(&leased.iter().collect()).await?;
        match &self.shell {
            Some(shell) => Ok(self.context.clone().with_secrets(Settings::settle(self, shell).await?)),
            None => Ok(self.context.clone()),
        }
    }
}

impl<'run> Deref for LocalEnvironment<'run> {
    type Target = Context<'run>;

    fn deref(&self) -> &Context<'run> { &self.context }
}

impl Site for &LocalEnvironment<'_> {}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn plan_checkout(&self) -> Result<Plan, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed).await?;
        let planned = self.run.bounded(async || Box::pin(environment.planned((&*environment.recorded).into())).await).await;
        planned.map(|(plan, _)| plan)
    }

    pub async fn apply_checkout(&self) -> Result<Applied, DeploymentError> {
        let environment = LocalEnvironment::open(self, Scope::Installed).await?;
        let applying = environment.occupied(environment.guest(), async |claimed| {
            let (plan, files) = self.run.bounded(async || environment.planned(claimed.claim.into()).await).await?;
            let graph = plan.changes.clone().map(|Changes(graph)| graph).ok_or_else(|| DeploymentError::unplanned(&plan.environment))?;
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

    pub(super) async fn join_session(&self, declared: Option<&Context<'_>>, recorded: Option<&Checkout>) -> Result<Arc<Lease>, DeploymentError> {
        let Self { run, host, project, .. } = self;
        let (docker, daemon) = LocalEngine::find(self.home())?.start(run, declared).await?;
        recorded.map_or(Ok(()), |checkout| checkout.require(Some(&daemon.id)))?;
        let process = SessionProcess::new(&host.home, &host.engine, CheckoutDocker::reached(&docker, daemon.id.clone())?)?;
        let mut connection = process.client().await?;
        let (held, session) = process.session(SessionKey::of(project)).await?;
        let lost = async move { DeploymentError::from(connection.closed().await).during("hold the session") };
        let (docker, owner) = (docker.project(project, run.parallel), process.owner(&project.name));
        Ok(Arc::new(Lease { docker, daemon, owner, session, held: Arc::new(Mutex::new(held)), led: nonpoison::Mutex::default(), lost: lost.boxed().shared() }))
    }
}
