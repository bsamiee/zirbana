use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Serialize, Serializer};
use serde_json::Value;
use tokio::net::UnixStream;
use tokio::sync::OnceCell;
use zirbana::app::App;
use zirbana::errors::{Site, Subject};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL, Segment};
use zirbana::{container, literal};
use zirbana_docker::containers::ports::{self, published};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Owner, Project};
use zirbana_jobs::postgres::RunningRelay;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::catalog::{ServiceEngine, service_memory};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::Graph;
use zirbana_service_manager::supervision::Scope;
use zirbana_service_manager::{Service, ServiceManager};

use self::edits::Edits;
use self::graph::{Reading, here};
use self::guest::Guest;
use self::sessions::Broker;
use self::start::Starting;
use crate::accounts::{Secrets, requirements};
use crate::application::process::Launch;
use crate::apply::{Schedule, execute};
use crate::changes::Protections;
use crate::containers::{self, ContainerHost, resolve_images};
use crate::disclosure::Kept;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, released};
use crate::inventory::supervision::Supervised;
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{configured, located, manager, planned, refused, service_prefix};
use crate::ownership::{WorkloadLabel, checkout, home_identity, labelled};
use crate::plan::local_resources;
use crate::record::{Record, assign_ports};
use crate::report::Plan;
use crate::requests::{Reply, defined, development::Up};
use crate::rollout::{Applied, Outcome, waiting};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::Operations;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::values::{Values, deferred};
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
    pub(crate) held: Secrets,
    anonymous: OnceCell<zirbana_registry::Client>,
    registry: OnceCell<zirbana_registry::Client>,
}

#[derive(Debug, Default, Serialize, schemars::JsonSchema)]
pub struct Session {
    #[serde(skip)]
    checkout: Option<(Name, PathBuf)>,
    #[serde(skip)]
    held: Kept<Option<Client<UnixStream>>>,
    #[serde(skip)]
    relays: Kept<Vec<RunningRelay>>,
    pub files: Vec<PathBuf>,
    pub processes: Vec<Launch>,
    pub earlier: Vec<Launch>,
    pub ports: BTreeMap<Name, BTreeMap<NonZero<u16>, NonZero<u16>>>,
    #[serde(serialize_with = "relocated")]
    #[schemars(with = "Vec<MovedPort<'static>>")]
    pub moved: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
    #[serde(skip)]
    schemas: Kept<BTreeMap<PathBuf, Arc<BTreeMap<PathBuf, Vec<u8>>>>>,
    #[serde(skip)]
    pub(crate) record: Kept<Record>,
    #[serde(flatten)]
    pub outcome: Outcome,
}

#[derive(Serialize, schemars::JsonSchema)]
struct MovedPort<'name> {
    instance: &'name Name,
    port: NonZero<u16>,
    from: NonZero<u16>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(transparent)]
pub struct Followed<'held> {
    pub session: &'held Session,
    #[serde(skip)]
    told: &'held Session,
}

impl fmt::Display for Followed<'_> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { session: Session { files, processes, earlier, ports, moved, outcome: Outcome { withheld, failures, .. }, .. }, told } = self;
        let is_new =
            |process: &&Launch| told.processes.iter().all(|held| held.reference != process.reference || held.id != process.id || held.image != process.image || held.endpoint() != process.endpoint());
        ports.iter().filter(|(instance, published)| !published.is_empty() && told.ports.get(*instance) != Some(*published)).try_for_each(|(instance, published)| {
            writeln!(out, "part {instance}: {}", published.iter().format_with(", ", |(port, native), entry| entry(&format_args!("{}:{native} for port {port}", Ipv4Addr::LOCALHOST))))
        })?;
        moved
            .iter()
            .filter_map(|((instance, port), before)| Some((instance, port, before, ports.get(instance)?.get(port)?)))
            .try_for_each(|(instance, port, before, published)| writeln!(out, "port {port} of part {instance} moved from {before}, which another process holds, to {published}"))?;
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

// --- [SESSIONS]

impl Session {
    pub async fn start(run: &Run, document: &Document, host: &Host) -> Result<Self, DeploymentError> {
        let session = Secrets::fresh(Self::begun(run, document, host)).await?;
        let is_serving = session.processes.iter().any(Launch::is_continuous) || document.apps.is_empty() && !session.ports.is_empty();
        let fatal = session.outcome.failures.iter().find(|failure| !is_serving || matches!(failure, DeploymentError::Ended { .. } | DeploymentError::Session { .. }));
        match fatal {
            None => Ok(session),
            Some(_) => session.finish(Ok(Self::default())).await,
        }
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

    pub async fn follow(self, run: &Run, host: &Host, edits: Option<Edits>, reply: &mut dyn Reply<Up>) -> Result<(), DeploymentError> {
        tokio::select! {
            ended = Box::pin(self.followed(run, host, edits, reply)) => ended,
            ended = cleaning(&host.home) => Err(ended),
        }
    }

    async fn followed(mut self, run: &Run, host: &Host, mut edits: Option<Edits>, reply: &mut dyn Reply<Up>) -> Result<(), DeploymentError> {
        let mut told = Self::default();
        let lifetime = run.unlimited();
        let ended = loop {
            let waiting = async || {
                reply.send(&Followed { session: &self, told: &told })?;
                let edited = OptionFuture::from(edits.as_mut().map(|edits| edits.next(&self.schemas.0)));
                tokio::select! {
                    ended = lost(&mut self.held.0) => Err(ended),
                    Some(()) = edited => Ok(()),
                }
            };
            let waited = lifetime.bounded(waiting).await;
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
        let standing = told.processes.iter().filter(|held| held.is_continuous()).chain(&self.earlier);
        let start = async |lifetime: &Run, definition: &Definition| {
            let backend = &definition.document().backend;
            let changed = self.checkout.as_ref().filter(|(current, root)| current != backend || *root != host.root);
            changed.map_or(Ok(()), |(current, root)| {
                Err(Site::from(Subject::Backend).refuse(format!("changed from `{current}` in `{}` to `{backend}` in `{}`. Restart `up` to use the new checkout", root.display(), host.root.display())))
            })?;
            let session = Box::pin(Self::begun(lifetime, definition.document(), host)).await?;
            let is_left = |held: &&Launch| {
                let is_declared = definition.document().app(held.reference.app.name()).is_some_and(|app| app.process(&held.reference.process).is_some());
                is_declared && session.processes.iter().all(|started| started.reference != held.reference)
            };
            let earlier = standing.clone().filter(is_left).cloned().collect();
            let failures = session.outcome.failures.into_iter().map(|failure| definition.with_source(failure)).collect();
            Ok::<_, DeploymentError>(Self { earlier, outcome: Outcome { failures, ..session.outcome }, ..session })
        };
        let started = Box::pin(defined(&run.renewed(), host, start)).await;
        let next = match started {
            Err(failure) => Self { earlier: standing.cloned().collect(), moved: BTreeMap::new(), outcome: Outcome { failures: vec![failure], ..Outcome::default() }, ..self },
            Ok(next) if next.relays.0.is_empty() && !next.outcome.failures.is_empty() => Self { relays: self.relays, ..next },
            Ok(next) => {
                finish(self.relays.0, Ok(())).await.unwrap_or_else(|failure| tracing::warn!(error = %Report::new(failure), "could not end what delivered messages before the edit"));
                next
            }
        };
        (next, told)
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let result = DeploymentError::cleaned(result, DeploymentError::all(self.outcome.failures));
        finish(self.relays.0, result).await
    }
}

// --- [ENVIRONMENT]

impl<'run> LocalEnvironment<'run> {
    pub(crate) fn new(document: &'run Document, host: &'run Host, recorded: Snapshot, resources: Resources, lifetime: Lifetime, bound: NonZero<usize>, held: Secrets) -> Self {
        Self { document, host, recorded, resources, lifetime, project: checkout(&document.backend, &host.root), bound, held, anonymous: OnceCell::new(), registry: OnceCell::new() }
    }

    pub(crate) async fn declared(document: &'run Document, host: &'run Host, lifetime: Lifetime, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let store = ClaimStore::local(document, host);
        let name = literal!(Name, LOCAL);
        let apps = lifetime == Lifetime::Session;
        let active = |address: &Address| apps || matches!(address.root(), Segment::Container(_) | Segment::Daemon(_));
        let mut settings = requirements::application(document, None, |_| apps).into_iter().filter(|(_, subject)| matches!(subject, Subject::Declared(address) if active(address))).peekable();
        let secrets = Secrets::application_if(document, None, host, settings.peek().is_some());
        let (recorded, held) = tokio::join!(store.read(&name), secrets);
        let (recorded, held) = (recorded?, held?);
        let values = Values { document, environment: None, secrets: &held.names };
        let programs = crate::values::programs(document, None).filter(|(address, ..)| active(address));
        let missing = requirements::unheld(settings, |variable| held.names.contains_key(variable), false);
        let refused = values.unavailable(programs).into_iter().chain(missing.err().into_iter().flatten());
        DeploymentError::all(refused.map(DeploymentError::from))?;
        let resources = local_resources(document, &recorded.native())?;
        let daemons = located(&Machine::Local, &host.path, resources.daemons, None, bound).await?.complete()?;
        Ok(Self::new(document, host, recorded, Resources { daemons, ..resources }, lifetime, bound, held))
    }

    async fn registry(&self) -> Result<(&zirbana_registry::Client, impl Future<Output = Result<&zirbana_registry::Client, DeploymentError>>), DeploymentError> {
        let first = match self.document.secret_sources(None).suppliers {
            zirbana::secrets::Source::Environment(_) => self.supplier_registry().await?,
            _ => self.anonymous.get_or_try_init(async || Secrets::default().registry(self.document, self.host)).await?,
        };
        Ok((first, self.supplier_registry()))
    }

    async fn supplier_registry(&self) -> Result<&zirbana_registry::Client, DeploymentError> {
        self.registry.get_or_try_init(async || Ok(Secrets::suppliers(self.document, None, self.host).await?.registry(self.document, self.host)?)).await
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
        let docker = self.needs_docker();
        let lease = OptionFuture::from(docker.then(|| run.bounded(async || Box::pin(self.lease(run)).await.map_err(|source| source.at(here(Some(Segment::Runtime))))))).await.transpose()?;
        match self.lifetime {
            Lifetime::Command if lease.is_none() => Ok(Session::default()),
            _ => self.claimed(run, async |claim| Box::pin(self.converge(run, claim, self.graph(&claim.state(), docker, Reading::default())?, lease)).await).await,
        }
    }

    async fn lease(&self, run: &Run) -> Result<(Client<UnixStream>, (Docker, Daemon, Owner)), DeploymentError> {
        let Self { host, recorded, project, .. } = self;
        tracing::info!(project = project.name, "waiting for the session");
        OptionFuture::from(self.guest().await?.map(|_| self.claimed(run, async |_| Ok(())))).await.transpose()?;
        let (docker, daemon) = self.reach().await?;
        recorded.checkout.as_ref().map_or(Ok(()), |checkout| checkout.require(daemon.info.id.as_deref()))?;
        let key = LeaseKey::try_new(&project.name).map_err(|source| DeploymentError::Session { exchange: Exchange::Hold, source })?;
        let broker = Broker::observed(&host.home, &host.engine, &docker, &daemon)?;
        let owner = broker.owner(&project.name)?;
        let held = broker.hold(&key).await?;
        Ok((held, (docker, daemon, owner)))
    }

    async fn guest(&self) -> Result<Option<Guest<'_>>, DeploymentError> {
        let managing = self.needs_docker().then(|| Guest::managed(self.document.local.docker, self.host, &self.project));
        Ok(OptionFuture::from(managing).await.transpose()?.flatten())
    }

    async fn reach(&self) -> Result<(Docker, Daemon), DeploymentError> {
        OptionFuture::from(self.guest().await?.map(async |guest| guest.converge(self.bound).await)).await.transpose()?;
        Box::pin(guest::docker(EngineHome::User(&self.host.home))).await
    }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let entering = async || {
            let guest = self.guest().await?.map(|guest| guest.asked);
            let holding = checkouts::locked(EngineHome::User(&self.host.home), &self.project.name).await?;
            let claim = checkouts::entered(self.host, &holding, ClaimStore::local(self.document, self.host), guest).await?;
            Ok::<_, DeploymentError>((holding, claim))
        };
        let (_holding, claim) = run.bounded(entering).await?;
        let worked = Box::pin(work(&claim)).await;
        released(claim, worked).await
    }

    async fn converge(&self, run: &Run, claim: &Claim, graph: Graph<Address, Value>, leased: Option<(Client<UnixStream>, (Docker, Daemon, Owner))>) -> Result<Session, DeploymentError> {
        let (mut held, reached) = leased.unzip();
        let inputs = run.bounded(async || Ok::<_, DeploymentError>(self.schemas().await)).await?;
        let starting = Starting::new(self, claim, reached, inputs);
        claim.begin(claim.id(), None);
        let schedule = Schedule { lost: Some(Box::pin(lost(&mut held))), finish: Some(Box::pin(starting.finish())), .. };
        let (execution, ended) = execute(run, graph, claim, schedule, async |step| Box::pin(starting.perform(step)).await).await;
        Ok(Session { held: Kept(held), ..Box::pin(starting.ended(execution, ended)).await })
    }

    fn apps(&self) -> &'run [App] {
        match self.lifetime {
            Lifetime::Session => &self.document.apps,
            Lifetime::Kept | Lifetime::Command => &[],
        }
    }

    fn needs_docker(&self) -> bool { !self.resources.containers.is_empty() || !self.resources.instances.is_empty() || !self.resources.volumes.is_empty() || !self.apps().is_empty() }

    fn scopes(&self) -> BTreeSet<Scope> {
        let expiring = self.resources.containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })).then_some(Scope::User);
        self.resources.daemons.iter().map(|daemon| daemon.scope).chain(expiring).chain(self.has_workloads().then_some(Scope::User)).collect()
    }

    fn has_workloads(&self) -> bool {
        self.resources.daemons.iter().any(|daemon| daemon.schedule.is_some()) || self.resources.containers.iter().any(|container| container.run == container::Run::Manual)
    }

    fn owner(&self, docker: &Docker, daemon: &Daemon) -> Result<Option<Owner>, DeploymentError> {
        (self.lifetime != Lifetime::Kept).then(|| Ok(Broker::observed(&self.host.home, &self.host.engine, docker, daemon)?.owner(&self.project.name)?)).transpose()
    }

    async fn schemas(&self) -> (SchemaInputs, Vec<(Address, DeploymentError)>) { SchemaInputs::capture(self.host, &self.resources.instances, self.bound, |_| true).await }

    fn resolved(&self, inputs: &SchemaInputs) -> (Services<'_>, Vec<(Address, DeploymentError)>) {
        Services::resolve(
            &self.project,
            &self.resources.instances,
            &self.document.local.postgres,
            self.bound,
            inputs,
            |instance| instance.memory.or_else(|| service_memory(instance.category, instance.placed).filter(|_| matches!(instance.placed, ServiceEngine::Valkey | ServiceEngine::Redis))),
            |_| true,
        )
    }

    fn keeps(&self, state: &Snapshot, address: &Address) -> bool { state.protection(address).is_some() && !self.resources.dependencies(self.document).declares(address) }

    fn daemons(&self) -> Result<(ServiceManager, String, Vec<Service>, Vec<(Address, DeploymentError)>), DeploymentError> {
        let (host, prefix) = (self.host, service_prefix(&self.project));
        let driver = self.has_workloads().then(|| crate::workloads::Local::service(host, self.document, &self.project)).transpose()?;
        let values = Values { document: self.document, environment: None, secrets: &self.held.names };
        let (wanted, failures) = configured(&prefix, &self.resources.daemons, &host.home, &host.root, values, |_| true);
        Ok((manager(Machine::Local, &host.home), prefix, wanted.into_iter().chain(driver).collect(), failures))
    }

    async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, Supervised), DeploymentError> {
        let (services, prefix, wanted, unresolved) = self.daemons()?;
        let translated = |failures| refused(failures, &prefix, None);
        let reading = async {
            let (observed, plan) = planned(&services, &prefix, &wanted).await.map_err(translated)?;
            let changes = plan.stages().flatten().filter_map(|change| Some((Address::from(Segment::Daemon(change.service.name.strip_prefix(&prefix)?.parse().ok()?)), change)));
            let mut read = Supervised::read(&services, &wanted, &observed, state, &self.resources.daemons, changes.filter(|(daemon, _)| !self.keeps(state, daemon)));
            read.failures.extend(unresolved.into_iter().map(|(owner, error)| error.at(owner)));
            Ok::<_, DeploymentError>(read)
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(self.host, &scopes), reading);
        both(installed.map_err(translated), supervised)
    }

    async fn operations(
        &self,
        services: &Services<'_>,
        (docker, daemon, owner): (&Docker, &Daemon, Option<&Owner>),
        observed: Observation,
        state: &Snapshot,
        claim: Option<&Claim>,
        refused: &BTreeSet<NonZero<u16>>,
    ) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, Operations), DeploymentError> {
        let (Self { host, project, resources, bound, .. }, declared) = (self, self.resources.dependencies(self.document));
        let awaited = worker::awaited((docker, project), resources.instances.iter().map(Instance::name), &state.services, *bound).await?;
        let kept = state.kept_units(project, &awaited, |address| declared.declares(address));
        let serving = observed.containers.iter().filter(|held| name_of(held).is_some_and(|name| kept.contains(name))).filter_map(|held| held.id.clone()).collect();
        let resolving = async || resolve_images((docker, &daemon.platform), resources.containers.iter().map(|container| container.image.as_ref()), self.registry().await?, *bound).await;
        let images = OptionFuture::from((!resources.containers.is_empty()).then(resolving)).await.transpose()?.unwrap_or_default();
        let (placed, misplaced) = state.services.clone().place(resources.instances.iter().map(|instance| (instance, instance.placed)));
        let renames = self.document.renames(None);
        let (drawn, undrawn) = services.credentials(placed, &state.volumes, None, &observed, claim.map(|_| (docker, &renames))).await;
        let unusable = misplaced.into_iter().map(|(address, error)| (address, error.into())).chain(undrawn).unique_by(|(address, _)| address.clone()).collect();
        let reserve = async |port: Option<NonZero<u16>>| match port {
            Some(port) => ports::reserve(port).map(|held| held.map(|held| (port, held))),
            None => ports::unused(&BTreeSet::new()).next().transpose(),
        };
        let (record, replaced, _) = assign_ports(drawn, services.ports(), &published(&observed.containers), refused, reserve).await?;
        let durable = durable(&observed).map(str::to_owned).collect();
        let home = owner.map_or_else(|| home_identity(EngineHome::User(&host.home)), |owner| Ok(owner.home.clone()))?;
        let lifetime = owner.map_or(ServiceLifetime::Durable, |owner| ServiceLifetime::Session { owner, durable: &durable });
        let observed = Observation { serving, home: Some(home), retain_others: owner.is_some(), ..observed };
        let image = |reference: &_| {
            let resolved = images.get(reference).ok_or_else(|| DockerError::Missing { subject: ToString::to_string(reference) })?;
            Ok(resolved.clone()?)
        };
        let mounts = containers::mounts(claim, &state.volumes, (docker, project, &observed), None, &resources.containers, &image).await?;
        let values = Values { document: self.document, environment: None, secrets: &self.held.names };
        let environments = resources
            .containers
            .iter()
            .filter(|container| !deferred(container.env.values()))
            .map(|container| {
                let address = Address::from(&container.id);
                let environment = values.fixed(&address, &container.env);
                (address, environment)
            })
            .collect();
        let operations = services
            .changes(
                &ContainerHost {
                    files: host,
                    docker,
                    daemon,
                    machine: None,
                    declared: &resources.containers,
                    ingress: None,
                    private: None,
                    mounts,
                    environments,
                    authorities: BTreeMap::new(),
                    lifetime,
                },
                &record,
                unusable,
                observed,
                image,
            )
            .await?;
        let plan = match operations.unread.as_slice() {
            [] => operations.plan,
            _ => operations.plan.without_removals(),
        };
        Ok((record, replaced, Operations { plan, ..operations }))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn relocated<S: Serializer>(moved: &BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(moved.iter().map(|((instance, port), before)| MovedPort { instance, port: *port, from: *before }))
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

fn durable(observed: &Observation) -> impl Iterator<Item = &str> {
    let outlasts = |labels: Option<&_>| labelled(labels, WorkloadLabel::ServiceEngine).is_some() && labelled(labels, Label::Session).is_none();
    observed.containers.iter().filter(move |held| outlasts(labels(held))).filter_map(name_of)
}
