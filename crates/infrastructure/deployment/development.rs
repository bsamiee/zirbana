use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Report;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::{container, literal};
use zirbana_docker::containers::ports::{self, published};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Owner, Project};
use zirbana_jobs::postgres::RelayGroup;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::catalog::{ServiceEngine, service_memory};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::Graph;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceError, ServiceManager};

use self::edits::Edits;
use self::graph::{Reading, here};
use self::guest::Guest;
use self::start::Starting;
use crate::application::process::Launch;
use crate::apply::execute;
use crate::changes::Protections;
use crate::containers::{self, ContainerHost, resolve_images};
use crate::disclosure::Kept;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, released};
use crate::inventory::supervision::Supervised;
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{located, manager, planned, refused, service, service_prefix};
use crate::ownership::{WorkloadLabel, checkout, labelled, session};
use crate::plan::local_resources;
use crate::record::{Record, assign_ports};
use crate::report::Plan;
use crate::requests::{Reply, defined};
use crate::rollout::{Applied, Outcome, waiting};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::Operations;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::worker::finish;
use crate::{Definition, DeploymentError, Exchange, worker};

// --- [MODULES] -------------------------------------------------------------------------

pub mod checkouts;
pub mod cleanup;
pub mod edits;
pub mod fixtures;
mod graph;
pub mod guest;
pub mod sessions;
mod start;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lifetime {
    Kept,
    Session,
    Command,
}

pub(crate) struct LocalEnvironment<'run> {
    document: &'run Document,
    host: &'run Host,
    recorded: Snapshot,
    resources: Resources,
    lifetime: Lifetime,
    project: Project,
    bound: NonZero<usize>,
}

#[derive(Debug, Default, Serialize)]
pub struct Session {
    #[serde(skip)]
    held: Kept<Option<Client<UnixStream>>>,
    #[serde(skip)]
    relays: Kept<Option<RelayGroup<String>>>,
    pub files: Vec<PathBuf>,
    pub processes: Vec<Launch>,
    pub earlier: Vec<Launch>,
    pub ports: BTreeMap<Name, BTreeMap<NonZero<u16>, NonZero<u16>>>,
    #[serde(serialize_with = "relocated")]
    pub moved: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
    #[serde(skip)]
    schemas: Kept<BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>>,
    #[serde(skip)]
    pub(crate) record: Kept<Record>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

fn relocated<S: Serializer>(moved: &BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(moved.iter().map(|((instance, port), before)| json!({ "instance": instance, "port": port, "from": before })))
}

#[derive(Debug, Serialize)]
#[serde(transparent)]
struct Followed<'held> {
    session: &'held Session,
    #[serde(skip)]
    told: &'held Session,
}

impl fmt::Display for Followed<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { session: Session { files, processes, earlier, ports, moved, outcome: Outcome { withheld, failures, .. }, .. }, told } = self;
        let is_new = |process: &&Launch| {
            let shown = |launch: &Launch| (launch.id.clone(), launch.image.clone(), launch.endpoint());
            told.processes.iter().all(|held| held.reference != process.reference || shown(held) != shown(process))
        };
        for (instance, published) in ports.iter().filter(|(instance, published)| !published.is_empty() && told.ports.get(*instance) != Some(*published)) {
            writeln!(out, "part {instance}: {}", published.iter().format_with(", ", |(port, native), entry| entry(&format_args!("{}:{native} for port {port}", Ipv4Addr::LOCALHOST))))?;
        }
        for (instance, port, before, published) in moved.iter().filter_map(|((instance, port), before)| Some((instance, port, before, ports.get(instance)?.get(port)?))) {
            writeln!(out, "port {port} of part {instance} moved from {before}, which another process holds, to {published}")?;
        }
        files.iter().filter(|path| !told.files.contains(path)).try_for_each(|path| writeln!(out, "file {}", path.display()))?;
        processes.iter().filter(is_new).try_for_each(|process| writeln!(out, "{process}"))?;
        write!(out, "{}", waiting(withheld))?;
        earlier.iter().try_for_each(|process| writeln!(out, "{} stays at its earlier version", process.reference))?;
        failures.iter().try_for_each(|failure| writeln!(out, "failed {}", Report::new(failure)))
    }
}

impl fmt::Display for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { Followed { session: self, told: &Self::default() }.fmt(out) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

impl Session {
    pub async fn start(run: &Run, document: &Document, host: &Host) -> Result<Self, DeploymentError> {
        let session = Self::begun(run, document, host).await?;
        let is_over = session.outcome.failures.iter().any(|failure| matches!(failure, DeploymentError::Ended { .. } | DeploymentError::Session { .. }));
        let is_serving = session.processes.iter().any(Launch::is_continuous) || document.apps.is_empty() && !session.ports.is_empty();
        if session.outcome.failures.is_empty() || is_serving && !is_over {
            return Ok(session);
        }
        session.finish(Ok(Self::default())).await
    }

    async fn begun(run: &Run, document: &Document, host: &Host) -> Result<Self, DeploymentError> {
        let environment = run.bounded(async || LocalEnvironment::declared(document, host, Lifetime::Session, run.parallel).await).await?;
        Box::pin(environment.start(run)).await
    }

    pub async fn wait(&mut self, home: &Path) -> DeploymentError {
        tokio::select! {
            ended = lost(&mut self.held.0) => ended,
            ended = cleaning(home) => ended,
        }
    }

    pub async fn follow(self, run: &Run, host: &Host, edits: Option<Edits>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        tokio::select! {
            ended = Box::pin(self.followed(run, host, edits, reply)) => ended,
            ended = cleaning(&host.home) => Err(ended),
        }
    }

    async fn followed(mut self, run: &Run, host: &Host, mut edits: Option<Edits>, reply: &mut dyn Reply) -> Result<(), DeploymentError> {
        let mut told = Self::default();
        let ended = loop {
            let waiting = async || {
                reply.send(&Followed { session: &self, told: &told })?;
                let edited = OptionFuture::from(edits.as_mut().map(|edits| edits.next(&self.schemas.0)));
                tokio::select! {
                    ended = lost(&mut self.held.0) => Err(ended),
                    Some(()) = edited => Ok(()),
                }
            };
            let waited = run.unlimited().bounded(waiting).await;
            match waited {
                Ok(()) => (self, told) = self.renewed(run, host).await,
                Err(DeploymentError::Ended { .. }) => break Ok(()),
                Err(failure) => break Err(failure),
            }
        };
        self.finish(ended).await
    }

    async fn renewed(mut self, run: &Run, host: &Host) -> (Self, Self) {
        let told = Self { files: self.files.clone(), processes: core::mem::take(&mut self.processes), ports: self.ports.clone(), ..Self::default() };
        let standing = told.processes.iter().filter(|held| held.is_continuous()).cloned().chain(core::mem::take(&mut self.earlier)).collect::<Vec<_>>();
        let start = async |lifetime: &Run, definition: &Definition| {
            let session = Box::pin(Self::begun(lifetime, definition.document(), host)).await?;
            let is_left = |held: &&Launch| {
                let is_declared = definition.document().app(held.reference.app.name()).is_some_and(|app| app.process(&held.reference.process).is_some());
                is_declared && session.processes.iter().all(|started| started.reference != held.reference)
            };
            let earlier = standing.iter().filter(is_left).cloned().collect();
            let failures = session.outcome.failures.into_iter().map(|failure| definition.with_source(failure)).collect();
            Ok::<_, DeploymentError>(Self { earlier, outcome: Outcome { failures, ..session.outcome }, ..session })
        };
        let started = Box::pin(defined(&run.renewed(), host, start)).await;
        let next = match started {
            Err(failure) => Self { earlier: standing, moved: BTreeMap::new(), outcome: Outcome { failures: vec![failure], ..Outcome::default() }, ..self },
            Ok(next) if next.relays.0.is_none() && !next.outcome.failures.is_empty() => Self { relays: self.relays, ..next },
            Ok(next) => {
                if let Some(Err(failure)) = OptionFuture::from(self.relays.0.map(|relays| finish(relays, Ok(())))).await {
                    tracing::warn!(error = %Report::new(failure), "could not end what delivered messages before the edit");
                }
                next
            }
        };
        (next, told)
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let result = DeploymentError::cleaned(result, DeploymentError::all(self.outcome.failures));
        match self.relays.0 {
            Some(relays) => finish(relays, result).await,
            None => result,
        }
    }
}

async fn cleaning(home: &Path) -> DeploymentError {
    cleanup::collect_if_due(home).await;
    pending().await
}

async fn lost(held: &mut Option<Client<UnixStream>>) -> DeploymentError {
    match held {
        Some(lease) => DeploymentError::Session { exchange: Exchange::Hold, source: lease.closed().await },
        None => pending().await,
    }
}

// --- [ENVIRONMENT]

impl<'run> LocalEnvironment<'run> {
    pub(crate) fn new(document: &'run Document, host: &'run Host, recorded: Snapshot, resources: Resources, lifetime: Lifetime, bound: NonZero<usize>) -> Self {
        Self { document, host, recorded, resources, lifetime, project: checkout(&document.backend, &host.root), bound }
    }

    pub(crate) async fn declared(document: &'run Document, host: &'run Host, lifetime: Lifetime, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let recorded = ClaimStore::local(document, host).read(&literal!(Name, LOCAL)).await?;
        let resources = local_resources(document, &recorded.native())?;
        let daemons = located(&Machine::Local, &host.path, resources.daemons, None, bound).await?;
        Ok(Self::new(document, host, recorded, Resources { daemons, ..resources }, lifetime, bound))
    }

    pub(crate) async fn inspect(&self) -> Result<Plan, DeploymentError> { self.planned(&self.recorded, true).await }

    pub(crate) async fn apply(&self, run: &Run) -> Result<Applied, DeploymentError> {
        self.claimed(run, async |claim| {
            let mut plan = run.bounded(async || self.planned(&claim.state(), false).await).await?;
            let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: plan.environment.clone() })?;
            let declared = graph.iter().map(|change| change.address.clone()).chain(self.document.apps.iter().map(|app| Address::from(&app.id))).collect::<BTreeSet<_>>();
            let forgetting = claim.update(|state| {
                state.guard(&Protections::stated(self.document, None), |_| true);
                state.forget(|address| declared.iter().any(|held| held.contains(address)));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await?;
            Ok(Applied { plan, outcome: Box::pin(self.converge(run, claim, graph, None)).await?.outcome })
        })
        .await
    }

    pub(crate) async fn start(&self, run: &Run) -> Result<Session, DeploymentError> {
        if self.lifetime == Lifetime::Command && !self.needs_docker() {
            return Ok(Session::default());
        }
        let lease =
            OptionFuture::from(self.needs_docker().then(|| run.bounded(async || Box::pin(self.lease(run)).await.map_err(|source| source.at(here(Some(Segment::Runtime))))))).await.transpose()?;
        self.claimed(run, async |claim| Box::pin(self.converge(run, claim, self.graph(&claim.state(), self.needs_docker(), Reading::default())?, lease)).await).await
    }

    async fn lease(&self, run: &Run) -> Result<(Client<UnixStream>, (Docker, Daemon)), DeploymentError> {
        let Self { host, recorded, project, .. } = self;
        tracing::info!(project = project.name, "waiting for the session");
        OptionFuture::from(self.guest().await?.map(|_| self.claimed(run, async |_| Ok(())))).await.transpose()?;
        let (docker, daemon) = self.reach().await?;
        recorded.checkout.as_ref().map_or(Ok(()), |checkout| checkout.require(daemon.info.id.as_deref()))?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let key = LeaseKey::try_new(&project.name).expect("a project's text");
        Ok((sessions::held(&host.home, &host.engine, &key).await?, (docker, daemon)))
    }

    async fn guest(&self) -> Result<Option<Guest<'_>>, DeploymentError> {
        let managing = self.needs_docker().then(|| Guest::managed(self.document.local.docker, self.host, &self.project));
        Ok(OptionFuture::from(managing).await.transpose()?.flatten())
    }

    async fn reach(&self) -> Result<(Docker, Daemon), DeploymentError> {
        if let Some(guest) = self.guest().await? {
            guest.converge(self.bound).await?;
        }
        Box::pin(guest::docker(EngineHome::User(&self.host.home))).await
    }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let guest = self.guest().await?.map(|guest| guest.asked);
        let entering = async || {
            let holding = checkouts::locked(EngineHome::User(&self.host.home), &self.project.name).await?;
            let claim = checkouts::entered(self.host, &holding, ClaimStore::local(self.document, self.host), guest).await?;
            Ok::<_, DeploymentError>((holding, claim))
        };
        let (_holding, claim) = run.bounded(entering).await?;
        let worked = Box::pin(work(&claim)).await;
        released(claim, worked).await
    }

    async fn converge(&self, run: &Run, claim: &Claim, graph: Graph<Address, Value>, leased: Option<(Client<UnixStream>, (Docker, Daemon))>) -> Result<Session, DeploymentError> {
        let (mut held, reached) = leased.unzip();
        let starting = Starting::new(self, claim, reached).await?;
        let (execution, ended) = execute(run, graph, BTreeMap::new(), claim, false, lost(&mut held), async |step| Box::pin(starting.perform(step)).await).await;
        Ok(Session { held: Kept(held), ..starting.ended(execution, ended) })
    }

    fn needs_docker(&self) -> bool { !self.resources.containers.is_empty() || !self.resources.instances.is_empty() || self.lifetime == Lifetime::Session && !self.document.apps.is_empty() }

    fn scopes(&self) -> BTreeSet<Scope> {
        let expiring = self.resources.containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })).then_some(Scope::User);
        self.resources.daemons.iter().map(|daemon| daemon.scope).chain(expiring).collect()
    }

    fn owner(&self) -> io::Result<Owner> { session(EngineHome::User(&self.host.home), &self.host.engine.version, &self.project.name) }

    async fn schemas(&self) -> (SchemaInputs, Vec<(Address, DeploymentError)>) { SchemaInputs::capture(&self.host.root, &self.resources.instances, self.bound).await }

    fn resolved(&self, inputs: &SchemaInputs) -> (Services<'_>, Vec<(Address, DeploymentError)>) {
        Services::resolve(&self.project, &self.resources.instances, &self.document.local.postgres, self.bound, inputs, |instance| {
            service_memory(instance.category, instance.placed).filter(|_| matches!(instance.placed, ServiceEngine::Valkey | ServiceEngine::Redis))
        })
    }

    fn keeps(&self, state: &Snapshot, address: &Address) -> bool { state.protection(address).is_some() && !self.resources.dependencies(self.document).declares(address) }

    fn daemons(&self) -> (ServiceManager, String, Vec<Service>) {
        let (host, prefix) = (self.host, service_prefix(&self.project));
        let wanted = self.resources.daemons.iter().map(|daemon| service(&prefix, daemon, &host.home, &host.root)).collect();
        (manager(Machine::Local, &host.home), prefix, wanted)
    }

    async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, Supervised), DeploymentError> {
        let (services, prefix, wanted) = self.daemons();
        let reading = async {
            let (observed, plan) = planned(&services, &prefix, &wanted).await?;
            let changes = plan.stages().flatten().filter_map(|change| Some((Address::from(Segment::Daemon(change.service.name.strip_prefix(&prefix)?.parse().ok()?)), change)));
            Ok::<_, NEVec<ServiceError>>(Supervised::read(&services, &wanted, &observed, changes.filter(|(daemon, _)| !self.keeps(state, daemon)))?)
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(self.host, &scopes), reading);
        let translated = |failures| refused(failures, &prefix, None);
        both(installed.map_err(translated), supervised.map_err(translated))
    }

    async fn operations(
        &self,
        services: &Services<'_>,
        (docker, daemon): (&Docker, &Daemon),
        observed: Observation,
        state: &Snapshot,
        claim: Option<&Claim>,
        refused: &BTreeSet<NonZero<u16>>,
    ) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, Operations), DeploymentError> {
        let (Self { document, host, project, resources, lifetime, bound, .. }, owner, declared) = (self, self.owner()?, self.resources.dependencies(self.document));
        let awaited = worker::awaited((docker, project), resources.instances.iter().map(Instance::name), &state.services, *bound).await?;
        let kept = state.kept_units(project, &awaited, |address| declared.declares(address));
        let serving = observed.containers.iter().filter(|held| name_of(held).is_some_and(|name| kept.contains(name))).filter_map(|held| held.id.clone()).collect();
        let images = resolve_images((docker, &daemon.platform), resources.containers.iter().map(|container| container.image.as_ref()), &host.registry(document, None)?, *bound).await?;
        let images = images.into_iter().map(|(reference, resolved)| (reference, resolved.map_err(Arc::new))).collect::<HashMap<_, _>>();
        let (placed, misplaced) = state.services.clone().place(resources.instances.iter().map(|instance| (instance, instance.placed)));
        let (drawn, undrawn) = services.credentials(placed, &state.volumes, &observed);
        let unusable = misplaced.into_iter().map(|(address, error)| (address, error.into())).chain(undrawn).unique_by(|(address, _)| address.clone()).collect();
        let reserve = async |port: Option<NonZero<u16>>| match port {
            Some(port) => ports::reserve(port).map(|held| held.map(|held| (port, held))),
            None => ports::unused(&BTreeSet::new()).next().transpose(),
        };
        let (record, replaced, _) = assign_ports(drawn, services.ports(), &published(&observed.containers), refused, reserve).await?;
        let durable = durable(&observed).map(str::to_owned).collect();
        let (retain_others, lifetime) = match lifetime {
            Lifetime::Kept => (false, ServiceLifetime::Durable),
            Lifetime::Session | Lifetime::Command => (true, ServiceLifetime::Session { owner: &owner, durable: &durable }),
        };
        let observed = Observation { serving, home: Some(owner.home.clone()), retain_others, ..observed };
        let image = |reference: &_| {
            let resolved = images.get(reference).ok_or_else(|| DockerError::Missing { subject: ToString::to_string(reference) })?;
            Ok(resolved.clone()?)
        };
        let stored = match self.lifetime {
            Lifetime::Kept => containers::kept(claim, &state.volumes, (docker, &self.project, &observed), None, &resources.containers, &image).await?,
            Lifetime::Session | Lifetime::Command => BTreeMap::new(),
        };
        let operations = services.changes(&ContainerHost { files: host, docker, daemon, declared: &resources.containers, ingress: None, private: None, kept: stored, lifetime }, &record, unusable, observed, image).await?;
        let plan = if operations.unread.is_empty() { operations.plan } else { operations.plan.without_removals() };
        Ok((record, replaced, Operations { plan, ..operations }))
    }
}

fn durable(observed: &Observation) -> impl Iterator<Item = &str> {
    let outlasts = |labels: Option<&_>| labelled(labels, WorkloadLabel::ServiceEngine).is_some() && labelled(labels, Label::Session).is_none();
    observed.containers.iter().filter(move |held| outlasts(labels(held))).filter_map(name_of)
}
