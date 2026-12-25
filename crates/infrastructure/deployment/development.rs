use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use tokio::net::UnixStream;
use validated::Validated;
use zirbana::container;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana_docker::containers::ports::{self, published};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, DockerError, Label, Project};
use zirbana_jobs::postgres::RelayGroup;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::catalog::{ServiceEngine, service_memory};
use zirbana_placement::resources::Resources;
use zirbana_provisioning::graph::Graph;
use zirbana_service_manager::ServiceError;

use self::graph::{Reading, here};
use self::start::Starting;
use crate::application::process::Launch;
use crate::apply::execute;
use crate::changes::protected;
use crate::containers::{ContainerHost, resolve_images};
use crate::host::paths::EngineHome;
use crate::host::{Host, Run, released};
use crate::inventory::supervision::Supervised;
use crate::machines::bootstrap::{Installation, installations};
use crate::machines::daemons::{located, manager, planned, refused, service, service_prefix};
use crate::ownership::{WorkloadLabel, checkout, labelled, session};
use crate::plan::local_resources;
use crate::record::{Record, assign_ports};
use crate::report::Plan;
use crate::rollout::{Applied, Outcome, waiting};
use crate::services::Services;
use crate::services::containers::ServiceLifetime;
use crate::services::ports::Operations;
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, ClaimStore, Snapshot, local};
use crate::worker::finish;
use crate::{DeploymentError, Exchange};

// --- [MODULES] -------------------------------------------------------------------------

pub mod checkouts;
pub mod cleanup;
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
    resources: Resources,
    lifetime: Lifetime,
    project: Project,
    bound: NonZero<usize>,
}

#[derive(Default, Serialize)]
pub struct Session {
    #[serde(skip)]
    held: Option<Client<UnixStream>>,
    #[serde(skip)]
    relays: Option<RelayGroup<String>>,
    #[serde(skip)]
    home: PathBuf,
    pub files: Vec<PathBuf>,
    pub processes: Vec<Launch>,
    pub ports: BTreeMap<Name, BTreeMap<NonZero<u16>, NonZero<u16>>>,
    #[serde(serialize_with = "relocated")]
    pub moved: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
    #[serde(skip)]
    pub(crate) record: Record,
    #[serde(flatten)]
    pub outcome: Outcome,
}

impl fmt::Debug for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Session").field("ports", &self.ports).field("processes", &self.processes.len()).finish_non_exhaustive() }
}

fn relocated<S: Serializer>(moved: &BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(moved.iter().map(|((instance, port), before)| json!({ "instance": instance, "port": port, "from": before })))
}

impl fmt::Display for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { files, processes, ports, moved, outcome: Outcome { withheld, failures, .. }, .. } = self;
        for (instance, published) in ports.iter().filter(|(_, published)| !published.is_empty()) {
            writeln!(out, "part {instance}: {}", published.iter().format_with(", ", |(port, native), entry| entry(&format_args!("{}:{native} for port {port}", Ipv4Addr::LOCALHOST))))?;
        }
        let moved = moved.iter().filter_map(|((instance, port), before)| Some((instance, port, before, ports.get(instance)?.get(port)?)));
        { moved }.try_for_each(|(instance, port, before, published)| writeln!(out, "port {port} of part {instance} moved from {before}, which another process holds, to {published}"))?;
        files.iter().try_for_each(|path| writeln!(out, "file {}", path.display()))?;
        processes.iter().try_for_each(|process| writeln!(out, "{process}"))?;
        write!(out, "{}", waiting(withheld))?;
        failures.iter().try_for_each(|failure| writeln!(out, "failed {}", Report::new(failure)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

impl Session {
    pub async fn start(run: &Run, document: &Document, host: &Host) -> Result<Self, DeploymentError> {
        let environment = run.bounded(async || LocalEnvironment::declared(document, host, Lifetime::Session, run.parallel).await).await?;
        let mut session = Box::pin(environment.start(run)).await?;
        let is_over = session.outcome.failures.iter().any(|failure| matches!(failure, DeploymentError::Ended { .. } | DeploymentError::Session { .. }));
        let is_serving = session.processes.iter().any(Launch::continuous) || document.apps.is_empty() && !session.ports.is_empty();
        if session.outcome.failures.is_empty() || is_serving && !is_over {
            return Ok(session);
        }
        let failures = core::mem::take(&mut session.outcome.failures);
        session.finish(DeploymentError::all(failures).map(|()| Self::default())).await
    }

    pub async fn wait(&mut self) -> DeploymentError {
        let Self { held, home, .. } = self;
        let ending = async {
            match held {
                Some(lease) => DeploymentError::Session { exchange: Exchange::Hold, source: lease.closed().await },
                None => pending().await,
            }
        };
        let cleaning = async {
            cleanup::collect_if_due(home).await;
            pending().await
        };
        tokio::select! {
            ended = ending => ended,
            ended = cleaning => ended,
        }
    }

    pub async fn hold(mut self, run: &Run) -> Result<(), DeploymentError> {
        let result = run.held(async || Err(self.wait().await)).await;
        self.finish(result).await
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let result = DeploymentError::cleaned(result, DeploymentError::all(self.outcome.failures));
        match self.relays {
            Some(relays) => finish(relays, result).await,
            None => result,
        }
    }
}

// --- [ENVIRONMENT]

impl<'run> LocalEnvironment<'run> {
    pub(crate) fn new(document: &'run Document, host: &'run Host, resources: Resources, lifetime: Lifetime, bound: NonZero<usize>) -> Self {
        Self { document, host, resources, lifetime, project: checkout(&document.backend, &host.root), bound }
    }

    pub(crate) async fn declared(document: &'run Document, host: &'run Host, lifetime: Lifetime, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let recorded = local(host, &checkout(&document.backend, &host.root), document).await?;
        let resources = local_resources(document, &recorded.native())?;
        let daemons = located(&Machine::Local, &host.path, resources.daemons, None, bound).await?;
        Ok(Self::new(document, host, Resources { daemons, ..resources }, lifetime, bound))
    }

    pub(crate) async fn inspect(&self) -> Result<Plan, DeploymentError> {
        let state = local(self.host, &self.project, self.document).await?;
        self.planned(&state, true).await
    }

    pub(crate) async fn apply(&self, run: &Run) -> Result<Applied, DeploymentError> {
        self.claimed(run, async |claim| {
            let plan = run.bounded(async || self.planned(&claim.state(), false).await).await?;
            let graph = plan.changes.clone().ok_or_else(|| DeploymentError::Unplanned { name: plan.environment.clone() })?;
            let declared = graph.iter().map(|change| change.address.clone()).chain(self.document.apps.iter().map(|app| Address::from(&app.id))).collect::<BTreeSet<_>>();
            let forgetting = claim.update(|state| {
                state.guard(&protected(self.document, None), |_| true);
                state.forget(|address| declared.iter().any(|held| held.contains(address)));
                Ok::<_, DeploymentError>(())
            });
            forgetting.await?;
            let session = self.converge(run, claim, graph, None).await?;
            Ok(Applied { plan, outcome: session.outcome })
        })
        .await
    }

    pub(crate) async fn start(&self, run: &Run) -> Result<Session, DeploymentError> {
        if self.lifetime == Lifetime::Command && !self.needs_docker() {
            return Ok(Session { home: self.host.home.clone(), ..Session::default() });
        }
        let lease = OptionFuture::from(self.needs_docker().then(|| run.bounded(async || self.lease().await.map_err(|source| source.at(here(Some(Segment::Runtime))))))).await.transpose()?;
        self.claimed(run, async |claim| self.converge(run, claim, self.graph(&claim.state(), self.needs_docker(), &Reading::default())?, lease).await).await
    }

    async fn lease(&self) -> Result<Client<UnixStream>, DeploymentError> {
        let Self { document, host, project, bound, .. } = self;
        tracing::info!(project = project.name, "waiting for the session");
        guest::converge(document, host, true, *bound).await?;
        let (_, daemon) = guest::docker(EngineHome::User(&host.home)).await?;
        checkouts::registered(&host.home, &project.name).await?.map_or(Ok(()), |checkout| checkout.require(daemon.info.id.as_deref()))?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let key = LeaseKey::try_new(&project.name).expect("a project's text");
        sessions::held(&host.home, &host.engine, &key).await
    }

    async fn claimed<T>(&self, run: &Run, work: impl AsyncFnOnce(&Claim) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (_holding, claim) = run.bounded(async || checkouts::claimed(self.host, &self.project, ClaimStore::checkout(&self.host.home, &self.project.name).renaming(self.document)).await).await?;
        let worked = async {
            let keeping = claim.update(|state| {
                state.keep_key(&Snapshot::fresh_key());
                Ok::<_, DeploymentError>(())
            });
            keeping.await?;
            Box::pin(work(&claim)).await
        };
        let worked = worked.await;
        released(claim, worked).await
    }

    async fn converge(&self, run: &Run, claim: &Claim, graph: Graph<Address, Value>, lease: Option<Client<UnixStream>>) -> Result<Session, DeploymentError> {
        let starting = Starting::new(self, claim, lease).await?;
        let (execution, ended) = execute(run, graph, BTreeMap::new(), claim, false, starting.lost(), async |step| Box::pin(starting.perform(step)).await).await;
        Ok(starting.ended(execution, ended))
    }

    fn needs_docker(&self) -> bool { !self.resources.containers.is_empty() || !self.resources.instances.is_empty() || self.lifetime == Lifetime::Session && !self.document.apps.is_empty() }

    fn scopes(&self) -> BTreeSet<Scope> {
        let expiring = self.resources.containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })).then_some(Scope::User);
        self.resources.daemons.iter().map(|daemon| daemon.scope).chain(expiring).collect()
    }

    fn owned(&self) -> Result<Project, DeploymentError> { Ok(self.project.clone().owned_by(session(EngineHome::User(&self.host.home), &self.host.engine.version, &self.project.name)?)) }

    async fn schemas(&self) -> (SchemaInputs, Vec<(Address, DeploymentError)>) { SchemaInputs::capture(&self.host.root, &self.resources.instances, self.bound).await }

    fn resolved(&self, inputs: &SchemaInputs) -> (Services<'_>, Vec<(Address, DeploymentError)>) {
        Services::resolve(&self.project, &self.resources.instances, &self.document.local.postgres, self.bound, inputs, |instance| {
            service_memory(instance.category, instance.placed).filter(|_| matches!(instance.placed, ServiceEngine::Valkey | ServiceEngine::Redis))
        })
    }

    fn keeps(&self, state: &Snapshot, address: &Address) -> bool { state.protection(address).is_some() && !self.resources.dependencies(self.document).declares(address) }

    async fn supervision(&self, state: &Snapshot) -> Result<(Vec<Installation>, Supervised), DeploymentError> {
        let (host, prefix, services) = (self.host, service_prefix(&self.project), manager(Machine::Local, &self.host.home));
        let wanted = self.resources.daemons.iter().map(|daemon| service(&prefix, daemon, &host.home, &host.root)).collect::<Vec<_>>();
        let reading = async {
            let (observed, plan) = planned(&services, &prefix, &wanted).await?;
            let changes = plan.stages().flatten().filter_map(|change| Some((Address::from(Segment::Daemon(change.service.name.strip_prefix(&prefix)?.parse().ok()?)), change)));
            Ok::<_, NEVec<ServiceError>>(Supervised::read(&services, &wanted, &observed, changes.filter(|(daemon, _)| !self.keeps(state, daemon)))?)
        };
        let scopes = self.scopes();
        let (installed, supervised) = tokio::join!(installations(host, &scopes), reading);
        let installed = installed.map_or_else(Validated::Fail, Validated::Good);
        installed.map2(supervised.map_or_else(Validated::Fail, Validated::Good), |installed, supervised| (installed, supervised)).ok().map_err(|failures| refused(failures, &prefix, None))
    }

    fn disposable(&self, observed: Observation, state: &Snapshot) -> Observation {
        let declared = self.resources.dependencies(self.document);
        let kept = state.kept_units(&self.project, |address| declared.declares(address));
        let serving = observed.containers.iter().filter(|held| name_of(held).is_some_and(|name| kept.contains(name))).filter_map(|held| held.id.clone()).collect();
        Observation { serving, ..observed }
    }

    async fn operations(
        &self,
        services: &Services<'_>,
        docker: &Docker,
        daemon: &Daemon,
        observed: Observation,
        previous: Record,
        refused: &BTreeSet<NonZero<u16>>,
    ) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, Operations), DeploymentError> {
        let Self { host, resources, lifetime, bound, .. } = self;
        let owner = session(EngineHome::User(&host.home), &host.engine.version, &self.project.name)?;
        let images = resolve_images((docker, &daemon.platform), resources.containers.iter().map(|container| &container.image), host, *bound).await?;
        let (placed, misplaced) = previous.place(resources.instances.iter().map(|instance| (instance, instance.placed)));
        let (drawn, undrawn) = services.credentials(placed, &observed);
        let unusable = misplaced.into_iter().map(|(address, error)| (address, error.into())).chain(undrawn).unique_by(|(address, _)| address.clone()).collect();
        let reserve = async |port: Option<NonZero<u16>>| match port {
            Some(port) => ports::reserve(port).map(|held| held.map(|held| (port, held))),
            None => ports::unused(&BTreeSet::new()).next().transpose(),
        };
        let (record, replaced, _) = assign_ports(drawn, services.ports(), &published(&observed.containers), refused, reserve).await?;
        let durable = observed.containers.iter().filter(|container| labelled(labels(container), WorkloadLabel::ServiceEngine).is_some() && labelled(labels(container), Label::Session).is_none());
        let durable = durable.filter_map(name_of).map(str::to_owned).collect();
        let (retain_others, lifetime) = match lifetime {
            Lifetime::Kept => (false, ServiceLifetime::Durable),
            Lifetime::Session | Lifetime::Command => (true, ServiceLifetime::Session { owner: &owner, durable: &durable }),
        };
        let observed = Observation { home: Some(owner.home.clone()), retain_others, ..observed };
        let image = |reference: &_| match images.get(reference) {
            Some(Ok(image)) => Ok(image.clone()),
            Some(Err(error)) => Err(DeploymentError::Reported(Report::new(error).to_string())),
            None => Err(DockerError::Missing { subject: ToString::to_string(reference) }.into()),
        };
        let operations =
            services.changes(&ContainerHost { files: host, docker, daemon, declared: &resources.containers, ingress: None, private: None, lifetime }, &record, unusable, observed, image).await?;
        let plan = if operations.unread.is_empty() { operations.plan } else { operations.plan.without_removals() };
        Ok((record, replaced, Operations { plan, ..operations }))
    }
}
