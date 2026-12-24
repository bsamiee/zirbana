use core::fmt;
use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::OptionFuture;
use itertools::Itertools;
use nonempty_collections::NEVec;
use tokio::net::UnixStream;
use validated::Validated;
use zirbana::app::source::Source;
use zirbana::daemon::Scope;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::LOCAL;
use zirbana::{container, literal};
use zirbana_docker::containers::ports::published;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::{Daemon, Docker, Label, Project};
use zirbana_leases::{Client, LeaseKey};
use zirbana_machine::Machine;
use zirbana_placement::PlanError;
use zirbana_placement::resources::Resources;
use zirbana_state::environment::Claim;
use zirbana_state::journal::Revision;

use crate::application::image::capture;
use crate::application::process::Launch;
use crate::application::{launched, seeds};
use crate::development::checkouts::CheckoutDocker;
use crate::host::paths::EngineHome;
use crate::host::{Host, released};
use crate::machines::bootstrap::{Installation, install_local, installations};
use crate::machines::daemons::{located, manager, refused, service, service_prefix};
use crate::ownership::{WorkloadLabel, checkout, labelled, session};
use crate::plan::local_resources;
use crate::record::{Deployed, Record, assign_ports};
use crate::report::{Local, Plan};
use crate::services::containers::ServiceLifetime;
use crate::services::ports::{Operations, apply_with_ports};
use crate::services::postgres::schemas::SchemaInputs;
use crate::services::{Services, record_services};
use crate::worker::{Maintenance, routes};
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
    held: Option<(Client<UnixStream>, Maintenance)>,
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
        Box::pin(environment.start()).await?.1.map_err(DeploymentError::observations)
    }

    pub async fn wait(&mut self) -> DeploymentError {
        let Some((lease, work)) = &mut self.held else { return pending().await };
        tokio::select! {
            source = lease.closed() => DeploymentError::Session { exchange: Exchange::Hold, source },
            failure = work.wait() => failure,
        }
    }

    pub async fn hold(mut self, run: &mut crate::host::Run) -> Result<(), DeploymentError> {
        let result = run.held(async || Err(self.wait().await)).await;
        self.finish(result).await
    }

    pub(crate) async fn finish<T>(self, result: Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        match self.held {
            Some((_lease, work)) => work.finish(result).await,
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
        let resources = local_resources(document)?;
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
        NEVec::try_from_vec(failures).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        Services::resolve(&self.project, &self.resources.instances, &self.document.local.postgres, self.bound, &inputs)
    }

    async fn supervision(&self) -> Result<(Vec<Installation>, zirbana_service_manager::plan::Plan), DeploymentError> {
        let (host, prefix, services) = (self.host, service_prefix(&self.project), manager(Machine::Local, &self.host.home));
        let wanted = self.resources.daemons.iter().map(|daemon| service(&prefix, daemon, &host.home, &host.root)).collect::<Vec<_>>();
        let scopes = self.scopes();
        let (installed, planned) = tokio::join!(installations(host, &scopes), async { services.plan(&prefix, &wanted, &services.observe(&prefix, &wanted, self.bound).await?) });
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
        let placed = previous.place(self.resources.instances.iter().map(|instance| (instance, instance.placed)))?;
        let (record, replaced) = assign_ports(services.credentials(placed, &observed)?, services.ports(), &published(&observed.containers), refused)?;
        let durable = observed.containers.iter().filter(|container| labelled(labels(container), WorkloadLabel::ServiceEngine).is_some() && labelled(labels(container), Label::Session).is_none());
        let durable = durable.filter_map(name_of).map(str::to_owned).collect();
        let (retain_others, lifetime) = match self.lifetime {
            Lifetime::Kept => (false, ServiceLifetime::Durable),
            Lifetime::Session | Lifetime::Command => (true, ServiceLifetime::Session { owner: &owner, durable: &durable }),
        };
        let observed = Observation { home: Some(owner.home.clone()), retain_others, ..observed };
        let operations = services.changes(&record, (self.host, docker, daemon), (&self.resources.containers, None, None), observed, lifetime, None).await?;
        Ok((record, replaced, operations))
    }

    pub(crate) async fn plan(&self) -> Result<Plan, DeploymentError> {
        let Self { document, host, project, bound, .. } = self;
        let (home, services) = (EngineHome::User(&host.home), self.services().await?);
        let (supervised, guested) = tokio::join!(self.supervision(), guest::needed(document, host, self.needs_docker()));
        let supervised = Validated::from(supervised).map2(Validated::from(guested.map_err(DeploymentError::from)), |supervised, guest| (supervised, guest));
        let ((install, daemons), guest) = supervised.ok().map_err(DeploymentError::observations)?;
        let daemons = daemons.then(guest::agent(host, document.local.docker.start).await?);
        let restarted = guest::restarted(home, guest.as_ref()).await?;
        let (observed, containers) = match guest::observe(home).await? {
            Some((docker, daemon)) => {
                let observed = docker.observe_project(project, *bound).await?;
                let record = host.recorded(&document.backend, project).await?.contents.record;
                let (_, _, operations) = self.changes(&services, (&docker, &daemon), observed.clone(), record, &services.reserved_ports()).await?;
                (Some(observed), Some(operations))
            }
            None => (None, (!self.needs_docker()).then(Operations::default)),
        };
        let (acquisitions, containers) = containers.map(|Operations { images, plan, .. }| (images, plan)).unzip();
        let services = services.names().cloned().collect();
        let (acquisitions, deferred_services) = (acquisitions.unwrap_or_default(), containers.is_none());
        let report = Local { guest, restarted, install, acquisitions, containers, services, deferred_services, daemons };
        Ok(Plan::local(document, &self.resources, &report, observed.as_ref()))
    }

    pub(crate) async fn start(&self) -> Result<(Plan, Result<Session, NEVec<DeploymentError>>), DeploymentError> {
        let services = self.services().await?;
        let store = self.host.state(&self.document.backend, &self.project);
        let _holding = self.host.register(&self.project).await?;
        let mut claim = store.open(&literal!(Name, LOCAL), &self.host.claimant("run the local environment")?).await?;
        let started = Box::pin(self.converge(&services, &mut claim)).await;
        released(claim, started).await
    }

    async fn converge(&self, services: &Services<'_>, claim: &mut Claim<'_, Deployed>) -> Result<(Plan, Result<Session, NEVec<DeploymentError>>), DeploymentError> {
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
                cleanup::record_log_limits(&host.home, &resources.daemons, &prefix).await?;
                supervised
            }
        };
        let files = OptionFuture::from(input.as_ref().map(|input| input.write(host, &document.apps))).await.transpose()?.unwrap_or_default();
        let (guest, restarted) = guest::converge(document, host, self.needs_docker(), *bound).await?;
        let daemons = daemons.then(guest::agent(host, document.local.docker.start).await?);
        let engine = match (self.needs_docker(), lifetime) {
            (true, _) => Some(guest::docker(home).await?.ok_or_else(|| guest::stopped(home))?),
            (false, Lifetime::Kept) => guest::observe(home).await?,
            (false, Lifetime::Session | Lifetime::Command) => None,
        };
        let report =
            Local { guest, restarted, install, containers: Some(zirbana_docker::projects::plan::Plan::default()), services: services.names().cloned().collect(), daemons, ..<Local>::default() };
        let mut plan = Plan::local(document, resources, &report, None);
        #[expect(clippy::expect_used, reason = "A backend project's text holds its backend's name, which is never empty")]
        let label = LeaseKey::try_new(&project.name).expect("a project's text");
        let lease = OptionFuture::from(engine.as_ref().filter(|_| *lifetime != Lifetime::Kept).map(|_| sessions::held(&host.home, &host.engine, &label))).await.transpose()?;
        let serving = OptionFuture::from(engine.as_ref().map(|(docker, daemon)| Box::pin(self.serve(services, (docker, daemon), claim, &mut plan))));
        let (served, supervised) = tokio::join!(serving, supervisor.apply(&report.daemons, *bound));
        let served = Validated::from(served.transpose()).map2(Validated::from(supervised.map_err(DeploymentError::from)), |moved, ()| moved.unwrap_or_default()).ok();
        let started = match (served, engine, lease) {
            (Err(failures), ..) => Err(failures),
            (Ok(moved), Some((docker, daemon)), Some(lease)) => {
                let running = async {
                    let (record, mut relay) = (claim.state().contents.record.clone(), relay);
                    let ports = services.names().map(|name| Ok((name.clone(), record.stored(name)?.instance.ports.clone()))).collect::<Result<_, PlanError>>()?;
                    relay.retain(&docker, &record, *bound, |_| true).await?;
                    let work = relay.start(&record)?;
                    let launching = OptionFuture::from(
                        (*lifetime == Lifetime::Session).then(|| Box::pin(launched((&docker, &daemon, project), (document, input.as_ref()), host, resources, (claim, &record), *bound))),
                    );
                    match launching.await.transpose() {
                        Ok(processes) => Ok(Session { held: Some((lease, work)), files, processes: processes.unwrap_or_default(), ports, moved, record }),
                        Err(error) => work.finish(Err(error)).await,
                    }
                };
                running.await.map_err(NEVec::new)
            }
            (Ok(_), ..) => Ok(Session { files, ..Session::default() }),
        };
        Ok((plan, started))
    }

    async fn serve(
        &self,
        services: &Services<'_>,
        (docker, daemon): (&Docker, &Daemon),
        claim: &mut Claim<'_, Deployed>,
        plan: &mut Plan,
    ) -> Result<BTreeMap<(Name, NonZero<u16>), NonZero<u16>>, DeploymentError> {
        let Self { document, host, resources, project, bound, .. } = self;
        let (records, id) = (host.records(project), daemon.info.id.as_deref());
        let mut bound_docker = CheckoutDocker::read(&records).await?;
        bound_docker.iter().try_for_each(|held| held.require(&host.root, id))?;
        let mut moved = BTreeMap::new();
        let names = services.names().cloned().collect::<Vec<_>>();
        let stored = claim.state().contents.record.clone();
        let (record, failed) = apply_with_ports((docker, daemon, project), &names, *bound, services.reserved_ports(), stored, async |_, _, refused, previous| {
            let observed = docker.observe_project(project, *bound).await?;
            let networks = observed.networks.iter().map(|network| network.labels.as_ref());
            let mut owned = networks.chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
            if self.needs_docker() || !observed.containers.is_empty() || owned.any(|labels| labelled(labels, Label::Project) == Some(project.name.as_str())) {
                CheckoutDocker::bind(&mut bound_docker, (&records, &host.root), (docker, id))?;
            }
            plan.observe_local(&observed);
            let (record, replaced, operations) = self.changes(services, (docker, daemon), observed, previous, refused).await?;
            record_services(claim, &record).await?;
            replaced.into_iter().for_each(|(port, was)| _ = moved.entry(port).or_insert(was));
            plan.execute_local(&operations);
            Ok((record, operations))
        })
        .await?;
        record_services(claim, &record).await?;
        NEVec::try_from_vec(failed).map_or(Ok(()), |errors| Err(DeploymentError::Driver(errors)))?;
        let failures = seeds::reconcile(services, (docker, &record), &BTreeSet::new(), (document, &resources.instances), (Revision::new(host.started), None), claim).await?;
        DeploymentError::all(failures).map(|()| moved)
    }
}
