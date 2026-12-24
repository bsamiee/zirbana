use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use futures::future::OptionFuture;
use itertools::Itertools;
use tokio::net::UnixStream;
use validated::Validated;
use zirbana::app::source::Source;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, LOCAL};
use zirbana::{container, literal};
use zirbana_docker::containers::ports::published;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Label, Project};
use zirbana_jobs::postgres::RelayGroup;
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::resources::Resources;

use crate::application::image::capture;
use crate::application::process::Launch;
use crate::application::{launched, seeds};
use crate::development::checkouts::CheckoutDocker;
use crate::errors::both;
use crate::host::paths::EngineHome;
use crate::host::{Host, released};
use crate::machines::bootstrap::{Installation, install_local, installations};
use crate::machines::daemons::{located, manager, refused, service, service_prefix};
use crate::ownership::{WorkloadLabel, checkout, labelled, session};
use crate::plan::local_resources;
use crate::record::{Instance, Record, assign_ports};
use crate::report::{Local, Plan};
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{Operations, start};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::{Services, record_instance};
use crate::state::{Claim, ClaimStore, local};
use crate::worker::{finish, routes};
use crate::{DeploymentError, Exchange};

// --- [MODULES] -------------------------------------------------------------------------

pub mod checkouts;
pub mod cleanup;
pub mod fixtures;
pub mod guest;
pub mod queries;
pub mod sessions;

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

#[derive(Default)]
pub struct Session {
    held: Option<(Client<UnixStream>, RelayGroup<String>)>,
    pub files: Vec<PathBuf>,
    pub processes: Vec<Launch>,
    pub ports: BTreeMap<Name, BTreeMap<NonZero<u16>, NonZero<u16>>>,
    pub moved: BTreeMap<(Name, NonZero<u16>), NonZero<u16>>,
    pub(crate) record: Record,
}

impl fmt::Debug for Session {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Session").field("ports", &self.ports).field("processes", &self.processes.len()).finish_non_exhaustive() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SESSIONS]

impl Session {
    pub async fn start(document: &Document, host: &Host, bound: NonZero<usize>) -> Result<Self, DeploymentError> {
        let environment = LocalEnvironment::declared(document, host, Lifetime::Session, bound).await?;
        Box::pin(environment.start()).await?.1
    }

    pub async fn wait(&mut self) -> DeploymentError {
        match &mut self.held {
            Some((lease, _)) => DeploymentError::Session { exchange: Exchange::Hold, source: lease.closed().await },
            None => pending().await,
        }
    }

    pub async fn hold(mut self, run: &crate::host::Run) -> Result<(), DeploymentError> {
        let result = run.held(async || Err(self.wait().await)).await;
        self.finish(result).await
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match self.held {
            Some((_lease, relays)) => finish(relays, result).await,
            None => result,
        }
    }

    pub fn services(&self) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            for (instance, ports) in self.ports.iter().filter(|(_, ports)| !ports.is_empty()) {
                writeln!(out, "part {instance}: {}", ports.iter().format_with(", ", |(port, published), entry| entry(&format_args!("{}:{published} for port {port}", Ipv4Addr::LOCALHOST))))?;
            }
            let moved = self.moved.iter().filter_map(|((instance, port), before)| Some((instance, port, before, self.ports.get(instance)?.get(port)?)));
            { moved }.try_for_each(|(instance, port, before, published)| writeln!(out, "port {port} of part {instance} moved from {before}, which another process holds, to {published}"))
        })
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

    fn needs_docker(&self) -> bool { !self.resources.containers.is_empty() || !self.resources.instances.is_empty() || self.lifetime == Lifetime::Session && !self.document.apps.is_empty() }

    fn scopes(&self) -> BTreeSet<Scope> {
        let expiring = self.resources.containers.iter().any(|container| matches!(container.lifetime, container::Lifetime::Expiring { .. })).then_some(Scope::User);
        self.resources.daemons.iter().map(|daemon| daemon.scope).chain(expiring).collect()
    }

    async fn services(&self) -> Result<Services<'_>, DeploymentError> {
        let (inputs, failures) = SchemaInputs::capture(&self.host.root, &self.resources.instances, self.bound).await;
        let (services, refused) = Services::resolve(&self.project, &self.resources.instances, &self.document.local.postgres, self.bound, &inputs);
        DeploymentError::owned(failures.into_iter().chain(refused).map(|(owner, error)| (Some(owner), error))).map(|()| services)
    }

    async fn supervision(&self) -> Result<(Vec<Installation>, zirbana_service_manager::plan::Plan), DeploymentError> {
        let (host, prefix, services) = (self.host, service_prefix(&self.project), manager(Machine::Local, &self.host.home));
        let wanted = self.resources.daemons.iter().map(|daemon| service(&prefix, daemon, &host.home, &host.root)).collect::<Vec<_>>();
        let scopes = self.scopes();
        let (installed, planned) = tokio::join!(installations(host, &scopes), async { services.plan(&prefix, &wanted, &services.observe(&prefix, &wanted).await?) });
        let installed = installed.map_or_else(Validated::Fail, Validated::Good);
        installed.map2(planned.map_or_else(Validated::Fail, Validated::Good), |installed, planned| (installed, planned)).ok().map_err(|failures| refused(failures, &prefix, None))
    }

    async fn changes(
        &self,
        services: &Services<'_>,
        (docker, daemon): (&Docker, &Daemon),
        observed: Observation,
        previous: Record,
        refused: &BTreeSet<NonZero<u16>>,
    ) -> Result<(Record, BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, Operations), DeploymentError> {
        let owner = session(EngineHome::User(&self.host.home), &self.host.engine.version, &self.project.name)?;
        let (placed, misplaced) = previous.place(self.resources.instances.iter().map(|instance| (instance, instance.placed)));
        let (drawn, undrawn) = services.credentials(placed, &observed);
        let unusable = misplaced.into_iter().map(|(address, error)| (address, error.into())).chain(undrawn).unique_by(|(address, _)| address.clone()).collect();
        let (record, replaced) = assign_ports(drawn, services.ports(), &published(&observed.containers), refused)?;
        let durable = observed.containers.iter().filter(|container| labelled(labels(container), WorkloadLabel::ServiceEngine).is_some() && labelled(labels(container), Label::Session).is_none());
        let durable = durable.filter_map(name_of).map(str::to_owned).collect();
        let (retain_others, lifetime) = match self.lifetime {
            Lifetime::Kept => (false, ServiceLifetime::Durable),
            Lifetime::Session | Lifetime::Command => (true, ServiceLifetime::Session { owner: &owner, durable: &durable }),
        };
        let observed = Observation { home: Some(owner.home.clone()), retain_others, ..observed };
        let operations = services.changes((&record, unusable), (self.host, docker, daemon), (&self.resources.containers, None, None), observed, lifetime, None).await?;
        Ok((record, replaced, operations))
    }

    pub(crate) async fn plan(&self) -> Result<Plan, DeploymentError> {
        let Self { document, host, project, bound, .. } = self;
        let (home, services) = (EngineHome::User(&host.home), self.services().await?);
        let (supervised, guested) = tokio::join!(self.supervision(), guest::needed(document, host, self.needs_docker()));
        let ((install, daemons), guest) = both(supervised, guested)?;
        let daemons = daemons.then(guest::agent(host, document.local.docker.start).await?);
        let restarted = guest::restarted(home, guest.as_ref()).await?;
        let (observed, containers) = match guest::observe(home).await? {
            Some((docker, daemon)) => {
                let observed = docker.observe_project(project, *bound).await?;
                let record = local(host, project, document).await?.contents.record;
                let (_, _, operations) = self.changes(&services, (&docker, &daemon), observed.clone(), record, &services.reserved_ports()).await?;
                (Some(observed), Some(operations.plan))
            }
            None => (None, (!self.needs_docker()).then(Default::default)),
        };
        let services = services.names().cloned().collect();
        let deferred_services = containers.is_none();
        let report = Local { guest, restarted, install, containers, services, deferred_services, daemons };
        Ok(Plan::local(document, &self.resources, &report, observed.as_ref())?)
    }

    pub(crate) async fn start(&self) -> Result<(Plan, Result<Session, DeploymentError>), DeploymentError> {
        let services = self.services().await?;
        let store = ClaimStore::checkout(self.host, &self.project, self.document);
        let _holding = self.host.register(&self.project).await?;
        let claim = store.open(&literal!(Name, LOCAL), zirbana_state::Scope::everything(), &self.host.claimant("run the local environment")).await?;
        let started = Box::pin(self.converge(&services, &claim)).await;
        released(claim, started).await
    }

    async fn converge(&self, services: &Services<'_>, claim: &Claim) -> Result<(Plan, Result<Session, DeploymentError>), DeploymentError> {
        let Self { document, host, resources, lifetime, project, bound } = self;
        let (home, prefix, supervisor) = (EngineHome::User(&host.home), service_prefix(project), manager(Machine::Local, &host.home));
        let relay = routes(&resources.instances, &document.backend)?;
        let built = *lifetime == Lifetime::Session && document.apps.iter().any(|app| !matches!(app.source, Source::Image(_)));
        let input = OptionFuture::from(built.then(|| capture(host, &document.apps, *bound))).await.transpose()?;
        let (install, daemons) = match lifetime {
            Lifetime::Command => Default::default(),
            Lifetime::Kept | Lifetime::Session => {
                supervisor.recover(&prefix, *bound).await?;
                let supervised = self.supervision().await?;
                install_local(host, &self.scopes()).await?;
                supervised
            }
        };
        let files = OptionFuture::from(input.as_ref().map(|input| input.write(host, &document.apps))).await.transpose()?.unwrap_or_default();
        let (guest, restarted) = guest::converge(document, host, self.needs_docker(), *bound).await?;
        let daemons = daemons.then(guest::agent(host, document.local.docker.start).await?);
        let engine = match (self.needs_docker(), lifetime) {
            (true, _) => Some(guest::docker(home).await?),
            (false, Lifetime::Kept) => guest::observe(home).await?,
            (false, Lifetime::Session | Lifetime::Command) => None,
        };
        let report = Local { guest, restarted, install, containers: Some(zirbana_docker::projects::plan::Plan::default()), services: services.names().cloned().collect(), daemons, ..Local::default() };
        let mut plan = Plan::local(document, resources, &report, None)?;
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let label = LeaseKey::try_new(&project.name).expect("a project's text");
        let leased = engine.as_ref().filter(|_| *lifetime != Lifetime::Kept);
        let mut lease = OptionFuture::from(leased.map(|_| sessions::held(&host.home, &host.engine, &label))).await.transpose()?;
        let starting = async {
            let serving = OptionFuture::from(engine.as_ref().map(|(docker, daemon)| Box::pin(self.serve(services, (docker, daemon), claim, &mut plan))));
            let (served, supervised) = tokio::join!(serving, supervisor.apply(&report.daemons, *bound));
            match (both(served.transpose(), supervised.map_err(DeploymentError::from)), leased) {
                (Err(failures), _) => Err(failures),
                (Ok((moved, ())), Some((docker, daemon))) => {
                    let (record, mut relay) = (claim.state().contents.record.clone(), relay);
                    let ports = services.names().map(|name| Ok((name.clone(), record.stored(name)?.instance.ports.clone()))).collect::<Result<_, PlanError>>()?;
                    relay.retain((docker, project), &record, *bound).await?;
                    let relays = relay.start(&record).await?;
                    let launching = OptionFuture::from(
                        (*lifetime == Lifetime::Session).then(|| Box::pin(launched((docker, daemon, project), (document, input.as_ref()), host, resources, (claim, &record), *bound))),
                    );
                    match launching.await.transpose() {
                        Ok(processes) => Ok((Some(relays), Session { files, processes: processes.unwrap_or_default(), ports, moved: moved.unwrap_or_default(), record, ..Session::default() })),
                        Err(error) => finish(relays, Err(error)).await,
                    }
                }
                (Ok(_), None) => Ok((None, Session { files, ..Session::default() })),
            }
        };
        let started = tokio::select! {
            biased;
            Some(source) = OptionFuture::from(lease.as_mut().map(Client::closed)) => Err(DeploymentError::Session { exchange: Exchange::Hold, source }),
            started = starting => started,
        };
        Ok((plan, started.map(|(relays, session)| Session { held: lease.zip(relays), ..session })))
    }

    async fn serve(&self, services: &Services<'_>, (docker, daemon): (&Docker, &Daemon), claim: &Claim, plan: &mut Plan) -> Result<BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, DeploymentError> {
        let Self { document, host, resources, project, bound, .. } = self;
        let (records, id) = (host.records(project), daemon.info.id.as_deref());
        let bound_docker = CheckoutDocker::read(&records).await?;
        bound_docker.iter().try_for_each(|held| held.require(&host.root, id))?;
        let bound_docker = Mutex::new(bound_docker);
        let (moved, observed_plan, failed) = (Mutex::new(BTreeMap::new()), Mutex::new(plan), Mutex::new(Vec::new()));
        let prepare = async |refused: &BTreeSet<NonZero<u16>>, owners: Option<&BTreeSet<Address>>| {
            let observed = docker.observe_project(project, *bound).await?;
            let networks = observed.networks.iter().map(|network| network.labels.as_ref());
            let mut owned = networks.chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
            if self.needs_docker() || !observed.containers.is_empty() || owned.any(|labels| labelled(labels, Label::Project) == Some(project.name.as_str())) {
                CheckoutDocker::bind(&mut bound_docker.lock().unwrap_or_else(PoisonError::into_inner), (&records, &host.root), (docker, id))?;
            }
            observed_plan.lock().unwrap_or_else(PoisonError::into_inner).observe_local(&observed);
            let (record, replaced, operations) = self.changes(services, (docker, daemon), observed, claim.state().contents.record.clone(), refused).await?;
            let drawn = services.names().filter(|name| owners.is_none_or(|owners| owners.contains(&services.address(name))));
            let drawn = drawn.filter_map(|name| Some((name.clone(), record.instances.get(name)?.clone()))).collect::<Vec<_>>();
            let drawing = |state: &mut crate::state::Snapshot| {
                state.contents.record.instances.extend(drawn);
                Ok::<_, DeploymentError>(())
            };
            claim.update(drawing).await?;
            let mut moved = moved.lock().unwrap_or_else(PoisonError::into_inner);
            replaced.into_iter().for_each(|(port, was)| _ = moved.entry(port).or_insert(was));
            observed_plan.lock().unwrap_or_else(PoisonError::into_inner).execute_local(&operations);
            Ok((record, operations))
        };
        let recorded = async |name: &Name, held: &Instance| record_instance(claim, name, held).await;
        let settled = |owner: &Address, result: Result<(), DeploymentError>| failed.lock().unwrap_or_else(PoisonError::into_inner).extend(result.err().map(|error| (Some(owner.clone()), error)));
        start((docker, project), *bound, services.reserved_ports(), prepare, recorded, settled).await?;
        DeploymentError::owned(core::mem::take(&mut *failed.lock().unwrap_or_else(PoisonError::into_inner)))?;
        let record = claim.state().contents.record.clone();
        let failures = seeds::reconcile(services, (docker, &record), (document, &resources.instances), None, true, claim, settled).await?;
        let unsettled = failed.into_inner().unwrap_or_else(PoisonError::into_inner);
        DeploymentError::owned(failures.into_iter().map(|(owner, error)| (Some(owner), error)).chain(unsettled)).map(|()| moved.into_inner().unwrap_or_else(PoisonError::into_inner))
    }
}
