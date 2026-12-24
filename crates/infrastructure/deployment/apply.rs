mod graph;
mod hosts;
mod releases;

use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::PoisonError;

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use secrecy::ExposeSecret;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Ready, Stop};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::Workload;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::{Target, Visibility};
use zirbana_compute::machines::NetworkAttachment;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Hosting;
use zirbana_postgres::installation::Installation;
use zirbana_provisioning::execution::{ChangeError, Event, Execution, Failure, Fault, Outputs, Run as Execute, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::PinnedImage;
use zirbana_state::records::Fingerprint;
use zirbana_state::{Files, StateFailure, StateKey};

use self::releases::AppRelease;
use crate::accounts::Secrets;
use crate::accounts::credentials::ROOT_KEY;
use crate::host::paths::{Directory, EngineHome, Location};
use crate::host::{Host, Run, store};
use crate::ingress::Ingress;
use crate::journal::{NativeReceipt, OperationAction, OperationId, OperationTarget, ReleaseSource};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::plan::{Deployment, Executable, Opening};
use crate::release::Release;
use crate::report::Plan;
use crate::rollout::{Applied, MachineApplied, Outcome, Promotion, PublishedService};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, ClaimStore, DeploymentIdentity, Snapshot};
use crate::suppliers::{Suppliers, change, expected, failed};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Deploying<'run> {
    operator: &'run Operator<'run>,
    named: &'run Environment,
    host: &'run Host,
    plan: &'run Plan,
    placement: &'run Placement,
    images: &'run HashMap<Reference, PinnedImage>,
    captured: &'run SchemaInputs,
    reviewed: Option<&'run Executable>,
    release: &'run Release<'run>,
    claim: &'run Claim,
    topology: Topology<'run>,
    connections: Connections<'run>,
    stop: CancellationToken,
    bound: NonZero<usize>,
    is_complete: bool,
    refused: Vec<(Address, String)>,
    gateway: Option<Id<{ Kind::Machine }>>,
    routed_containers: BTreeSet<Id<{ Kind::Container }>>,
    desired: BTreeSet<String>,
    hosts: &'run BTreeMap<&'run Name, hosts::Host<'run>>,
    apps: BTreeMap<&'run Name, AppRelease<'run>>,
    databases: BTreeMap<&'run Name, OnceCell<HostedEndpoint>>,
    ingress: OnceCell<Ingress<'run>>,
    checksums: OnceCell<Vec<u8>>,
}

// --- [SERVICES] ------------------------------------------------------------------------

pub(crate) async fn environment_store(document: &Document, host: &Host, held: &Secrets) -> Result<ClaimStore, DeploymentError> {
    let backend = &document.backend;
    match &document.state {
        None => Ok(ClaimStore::new(Files::new(EngineHome::User(&host.home).path(Location::Directory(Directory::Store))), backend, None)),
        Some(bucket) => {
            let root = held
                .names
                .get(ROOT_KEY)
                .and_then(|value| value.expose_secret().trim().parse::<StateKey>().ok())
                .ok_or_else(|| DeploymentError::Unsupported { target: backend.clone(), reason: format!("{ROOT_KEY} must contain a post-quantum age identity to open the state bucket") })?;
            Ok(ClaimStore::new(store(bucket, &held.names).await?, backend, Some(root)))
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn access(operator: &Operator<'_>, named: &Environment, bound: NonZero<usize>) -> Result<(BTreeMap<Name, Result<servers::Access, DeploymentError>>, Snapshot), DeploymentError> {
    let state = operator.state().await?;
    let connections = operator.connections(named);
    let reached = stream::iter(named.machines.iter().filter(|machine| machine.uses_ssh()))
        .map(async |machine| {
            let opened = servers::observe(&connections, machine, &state).await;
            (machine.id.name().clone(), opened)
        })
        .buffer_unordered(bound.get())
        .collect()
        .await;
    Ok((reached, state))
}

pub(crate) async fn admit_operators(run: &Run, plan: &Plan, opening: &Opening<'_>, promotion: Option<Promotion>) -> Result<Option<Promotion>, DeploymentError> {
    let Opening { operator, named, basis } = opening;
    let topology = Topology { backend: &operator.document.backend, environment: named, accounts: &operator.accounts };
    let current = operator
        .claimed(run, format_args!("apply {}", named.id.name()), async |claim| {
            claim.require_basis(*basis).await?;
            let networks = plan.inventory().map(|evidence| &evidence.connectivity).into_iter().flatten();
            let excluded = networks.filter_map(|(name, network)| {
                Some((Address::from(Segment::Network(name.clone())).child(Segment::Ingress), network.internet_access.as_ref().filter(|access| !access.admits_operators())?))
            });
            let (excluded, state) = (excluded.collect::<BTreeMap<_, _>>(), claim.state());
            let changes = excluded.keys().map(|address| change(&state, address.clone(), Action::Update, Value::Null));
            let graph = Graph::new(changes, &state.records).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))?;
            let admitting = Execute { limit: run.parallel, stop: CancellationToken::new(), records: claim.into(), events: Some(&|address, event| reported(address, &event)), .. };
            let admitted = graph.execute(&admitting, async |step, _| {
                let access = excluded.get(&step.change.address).ok_or_else(|| DeploymentError::Unplaced { environment: named.id.name().clone() })?;
                Box::pin(topology.admit(&access.desired, step, &claim.state())).await
            });
            failed(Box::pin(admitted).await)?;
            Ok(claim.state().basis()?)
        })
        .await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.map(|expected| if expected == *basis { current } else { expected }), ..promotion }))
}

// --- [APPLICATION]

pub(crate) async fn apply(run: &Run, mut plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let (operator, target) = (&deployment.operator, deployment.named.id.name());
    let storage = run.bounded(async || operator.store().await).await?;
    let claim = storage.open(target, &operator.host.claimant(format_args!("apply {target}"))).await?;
    let approved = plan.executable.take();
    let result = async {
        for expected in promotion.and_then(|promotion| promotion.expected).into_iter().chain([deployment.basis]) {
            claim.require_basis(expected).await?;
        }
        let state = claim.state();
        if deployment.execution.is_some()
            && state.execution == deployment.execution
            && state.pending().is_none()
            && let Some(release) = state.applied()
        {
            return Ok(Outcome { release: Some(release.clone()), ..Outcome::default() });
        }
        let source = promotion.map(|promotion| promotion.source);
        Box::pin(deploy(run, deployment, (&plan, approved.as_deref()), source, &claim)).await
    };
    let result = result.await;
    crate::host::released(claim, result).await.map(|outcome| Applied { plan, outcome })
}

async fn deploy(run: &Run, deployment: Deployment<'_>, (plan, reviewed): (&Plan, Option<&Executable>), source: Option<ReleaseSource>, claim: &Claim) -> Result<Outcome, DeploymentError> {
    let Deployment { operator, named, placement, mut machines, images, input, schemas: captured, execution, .. } = deployment;
    let (operator, document) = (&operator, operator.document);
    let authenticated = Host { auth_config: operator.held.docker_auth_config.clone(), ..operator.host.clone() };
    let inventory = plan.inventory().ok_or_else(|| DeploymentError::Unplaced { environment: named.id.name().clone() })?;
    let facts = |name: &Name| inventory.machines.get(name).and_then(|machine| machine.host.as_ref());
    let mut hosts = named.machines.iter().map(|machine| (machine.id.name(), hosts::Host::new(machine, machines.remove(machine.id.name()), facts(machine.id.name())))).collect::<BTreeMap<_, _>>();
    let topology = Topology { backend: &document.backend, environment: named, accounts: &operator.accounts };
    let state = claim.state();
    let unread = inventory.unresolved().filter_map(|(subject, reason)| Some((subject?, reason)));
    let moved = placement.resources.instances.iter().filter_map(|instance| {
        let on = instance.placed.machine()?;
        let prior = state.contents.volumes.get(instance.name()).filter(|prior| *prior != on.name())?;
        Some((instance.address(), format!("{} holds data on {prior}. Moving it to {on} requires a volume transfer", instance.name())))
    });
    let owned = placement.resources.instances.iter().map(|instance| {
        let engine = if let Hosting::Machine { engine, .. } = instance.placed.hosting { engine } else { ServiceEngine::Postgres };
        (instance, engine)
    });
    let (_, misplaced) = state.contents.record.clone().place(owned);
    let invalid = placement.resources.instances.iter().filter_map(|instance| Some((instance.address(), installed(instance, &state).err()?)));
    let failed = misplaced.into_iter().map(|(owner, error)| (owner, error.into())).chain(invalid).chain(topology.unattachable());
    let mut refused = unread.chain(moved).chain(failed.map(|(owner, error): (_, DeploymentError)| (owner, std::error::Report::new(error).to_string()))).collect::<Vec<_>>();
    let is_accepted = |address: &Address| refused.iter().all(|(refused, _)| refused != address);
    for instance in placement.resources.instances.iter().filter(|instance| is_accepted(&instance.address())) {
        let Hosting::Machine { engine, on } = &instance.placed.hosting else { continue };
        let host = hosts.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        host.target.instances.push(zirbana_placement::services::Instance { placed: *engine, ..instance.clone() });
    }
    for container in placement.resources.containers.iter().filter(|container| is_accepted(&(&container.id).into())) {
        let host = hosts.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        host.target.containers.push(zirbana::container::Container { on: (), ..container.clone() });
    }
    let intended = Intended::new(document, named, &placement, plan, &images, &captured, &claim.state())?;
    let (release, operation) = intended.begin(&authenticated, (input, inventory), (source, execution), &operator.held.names, claim).await?;
    refused.extend(release.unsettled.iter().cloned());
    let runs = |app: &Id<{ Kind::App }>| {
        placement.processes.iter().filter(|placed| placed.process.app == *app).flat_map(|placed| placed.on.keys().into_iter().map(|on| on.name().clone())).collect::<BTreeSet<_>>()
    };
    let mut deploying = Deploying {
        operator,
        named,
        host: &authenticated,
        plan,
        placement: &placement,
        images: &images,
        captured: &captured,
        reviewed,
        release: &release,
        claim,
        topology,
        connections: operator.connections(named),
        stop: CancellationToken::new(),
        bound: run.parallel,
        is_complete: placement.refused.is_empty() && !inventory.partial() && refused.is_empty(),
        refused,
        gateway: crate::ingress::owner(named, &placement, &claim.state())?,
        routed_containers: placement.routes.iter().filter_map(|route| if let Target::Declared(address) = &route.route.target { address.try_into().ok() } else { None }).collect(),
        desired: BTreeSet::new(),
        hosts: &hosts,
        apps: document.apps.iter().map(|app| (app, runs(&app.id))).filter(|(_, on)| !on.is_empty()).map(|(app, on)| (app.id.name(), AppRelease::new(app, on))).collect(),
        databases: placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(|instance| (instance.name(), OnceCell::new())).collect(),
        ingress: OnceCell::new(),
        checksums: OnceCell::new(),
    };
    deploying.desired = deploying.wanted().map(|(.., name)| name).collect();
    let (graph, refusals) = deploying.graph()?;
    let limits = BTreeMap::from([(None, NonZero::<usize>::MAX)]);
    let executing = Execute { limit: run.parallel, limits, stop: deploying.stop.clone(), records: claim.into(), events: Some(&|address, event| reported(address, &event)), .. };
    let mut applying = Box::pin(graph.execute(&executing, async |step, _| {
        let stopped = async {
            deploying.stop.cancelled().await;
            sleep(Duration::from(Stop::within())).await;
        };
        tokio::select! {
            performed = Box::pin(deploying.perform(step, refusals.get(&step.change.address))) => performed,
            () = stopped => step.bounded(pending()).await?,
        }
    }));
    let (mut applied, ended) = tokio::select! {
        applied = &mut applying => (applied, None),
        cancel = run.interrupted() => {
            deploying.stop.cancel();
            (applying.await, Some(cancel))
        }
    };
    if ended.is_some() {
        deploying.recover(&mut applied).await;
    }
    let is_finished = applied.failed.is_empty() && applied.withheld.is_empty() && ended.is_none();
    deploying.conclude(&intended, &operation, is_finished).await?;
    Ok(deploying.report(run, release.identity.clone(), applied, ended))
}

pub(crate) fn reported(address: &Address, event: &Event<'_, Address, DeploymentError>) {
    match event {
        Event::Started { .. } => tracing::info!(%address, "started"),
        Event::Submitted { object } => tracing::info!(%address, object, "ordered"),
        Event::Completed(_) => tracing::info!(%address, "completed"),
        Event::Failed(failure) => tracing::warn!(%address, error = %std::error::Report::new(failure), "failed"),
        Event::Withheld { needs } => tracing::info!(%address, needs = %needs.iter().format(", "), "withheld"),
    }
}

// --- [CHANGES]

impl Deploying<'_> {
    async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>, refusal: Option<&String>) -> Result<Outputs, DeploymentError> {
        if let Some(reason) = refusal {
            return Err(DeploymentError::Reported(reason.clone()));
        }
        let address = &step.change.address.clone();
        let performed = match address.segments() {
            [Segment::Machine(name), Segment::Runtime] => step.bounded(Box::pin(self.prepare(name))).await?,
            [Segment::Machine(name), Segment::Services] => step.bounded(Box::pin(self.serve(name, step))).await?,
            [Segment::Machine(name), Segment::Daemons] => step.bounded(Box::pin(self.supervise(name))).await?,
            [Segment::Machine(name), Segment::Release] => step.bounded(Box::pin(self.finish_containers(name))).await?,
            [Segment::Machine(name), Segment::Ingress] => step.bounded(Box::pin(self.open_gateway(name))).await?,
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => step.bounded(self.connect_tunnel(address)).await?,
            [Segment::Instance(name)] => step.bounded(self.database(name, step)).await?,
            [Segment::Instance(name), Segment::Release] => step.bounded(Box::pin(self.release_shares(name))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(self.acquire(name)).await?,
            [Segment::App(_), Segment::Process(_)] => step.bounded(self.run_process(&ProcessReference::try_from(address)?)).await?,
            [Segment::App(_) | Segment::Container(_), Segment::Ingress] => step.bounded(self.publish(&address.parent().unwrap_or_else(|| address.clone()))).await?,
            [Segment::App(name), Segment::Release] => self.release_app(name, step.incomplete().into_iter().cloned().collect()).await,
            [Segment::Route(host)] => step.bounded(self.announce(host, expected(Kind::Route).unwrap_or_default())).await?,
            _ if step.change.recorded || matches!(address.segments(), [Segment::Network(_), ..]) => return self.supply(step).await,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    async fn supply(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let gateway = if let [Segment::Machine(name), Segment::Forwarding] = step.change.address.segments() { Some(self.host(name)?) } else { None };
        let login = OptionFuture::from(gateway.filter(|host| self.topology.gateways().any(|name| name == host.machine.id.name())).map(|host| self.login(host))).await.transpose()?;
        let suppliers = Suppliers {
            topology: self.topology,
            connections: &self.connections,
            project: &self.operator.project,
            ingress: self.named.public_ingress(&self.placement.routes),
            claim: self.claim,
            dockers: &BTreeMap::new(),
        };
        Box::pin(suppliers.perform(step, login)).await
    }

    fn withheld(&self) -> impl Iterator<Item = (Address, String)> { self.refused.iter().filter(|(subject, _)| !matches!(subject.segments(), [Segment::Environment(_), ..])).cloned() }

    async fn recover(&self, execution: &mut Execution<Address, DeploymentError>) {
        let within = Duration::from(Ready::within());
        let recovering = self.hosts.iter().filter_map(|(name, host)| Some((name, host.runtime.get()?))).map(async |(machine, runtime)| {
            if let Err(errors) = runtime.docker.clone().with_request_timeout(within).recover_replacements(&self.operator.project).await {
                errors.iter().for_each(|error| tracing::error!(%machine, %error, "container recovery failed"));
            }
        });
        join_all(recovering).await;
        let routes = crate::ingress::routed(self.placement);
        let releasing = self.apps.values().map(|state| (Address::from(&state.app.id), state.app.id.name())).filter(|(id, _)| execution.withheld.contains_key(&id.child(Segment::Release)));
        let releasing = releasing.map(async |(id, name)| {
            let hosts = routes.get(&id).into_iter().flatten().map(|route| &route.address.fqdn).collect::<BTreeSet<_>>();
            let concerns = |address: &&Address| match address.segments() {
                [Segment::App(app), part] => app == name && *part != Segment::Release,
                [Segment::Route(host)] => hosts.contains(host),
                _ => false,
            };
            let needs = execution.withheld.keys().chain(execution.failed.keys()).filter(concerns).cloned().collect();
            Some((id.child(Segment::Release), timeout(within, Box::pin(self.release_app(name, needs))).await.ok()?))
        });
        for (address, released) in join_all(releasing).await.into_iter().flatten() {
            execution.withheld.remove(&address);
            match released {
                Ok(()) => drop(execution.completed.insert(address, Outputs::default())),
                Err(error) => drop(execution.failed.insert(address, Failure::Effect(error))),
            }
        }
    }

    async fn conclude(&self, intended: &Intended<'_>, operation: &OperationId, is_finished: bool) -> Result<(), DeploymentError> {
        let listed = self.hosts.iter().filter(|_| is_finished).filter_map(|(&name, host)| Some((name, host.runtime.get()?, self.reviewed?))).map(async |(name, runtime, reviewed)| {
            let project = &self.operator.project;
            reviewed.running_services(name, project, &runtime.docker.project_containers(project).await?)
        });
        let service_containers = join_all(listed).await.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let attachments = self.topology.attachments(&self.claim.state())?;
        let completed = self.hosts.values().filter(|_| is_finished).filter_map(|host| Some((&host.machine.id, host.runtime.get()?.daemon.info.id.clone()?))).collect::<Vec<_>>();
        self.claim
            .update(|state| {
                let guard = intended.guard(state, &attachments)?;
                state.journal_mut().receive(operation, NativeReceipt::ReleaseGuard { digest: guard })?;
                if !is_finished {
                    return Ok(());
                }
                let now = Timestamp::now();
                for (id, identity) in &completed {
                    let applied = self.release.operation(OperationTarget::Machine((*id).clone()), OperationAction::Apply);
                    state.journal_mut().intend(&applied, now, Some((*id).clone()))?;
                    state.journal_mut().complete(&applied, NativeReceipt::Machine { identity: identity.clone() }, now)?;
                }
                state.contents.service_containers = service_containers;
                state.commit_release(operation, guard, now).map(drop)
            })
            .await
            .map_err(|error: StateFailure| error.into())
    }

    fn report(&self, run: &Run, release: DeploymentIdentity, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<Cancel>) -> Outcome {
        let state = self.claim.state();
        let launched = self.apps.values().flat_map(|app| core::mem::take(&mut *app.launched.lock().unwrap_or_else(PoisonError::into_inner)));
        let mut launched = grouped::<_, _, Vec<_>>(launched.map(|(on, launch)| (on, [launch])));
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let instances = host.target.instances.iter().filter_map(|instance| Some((instance.name(), state.contents.record.instances.get(instance.name())?)));
            let services = instances.flat_map(|(instance, held)| {
                held.ports.iter().map(move |(&port, published)| PublishedService { instance: instance.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied { host: host.runtime.get()?.connection.host().to_owned(), services: services.collect(), processes: launched.remove(name).unwrap_or_default() };
            Some((name.clone(), applied))
        });
        let machines = machines.collect();
        let finished = completed.keys().filter_map(|address| if let [Segment::App(name), Segment::Release] = address.segments() { Some(name.clone()) } else { None });
        let (released, removed) = finished.partition(|name| self.apps.contains_key(name));
        let (pending, failed): (Vec<_>, Vec<_>) = failed.into_iter().partition_map(|(address, failure)| match failure {
            Failure::Change(ChangeError { fault: Fault::Unfinished(_), .. }) | Failure::Effect(DeploymentError::Change(ChangeError { fault: Fault::Unfinished(_), .. })) if ended.is_some() =>
                Either::Left((address, BTreeSet::new())),
            Failure::Change(error) => Either::Right(DeploymentError::from(error)),
            Failure::Effect(error) => Either::Right(error.at(address)),
        });
        let withheld = withheld.into_iter().chain(pending).collect();
        let failures = failed.into_iter().chain(ended.map(|cancel| run.ended(cancel))).collect();
        Outcome { release: Some(release), released, removed, machines, withheld, failures }
    }
}

// --- [IDENTITY]

struct Intended<'run> {
    document: &'run Document,
    named: &'run Environment,
    placement: &'run Placement,
    services: Value,
    schemas: Vec<crate::report::Schema>,
    images: BTreeMap<String, String>,
    containers: BTreeMap<String, String>,
}

impl<'run> Intended<'run> {
    fn new(
        document: &'run Document,
        named: &'run Environment,
        placement: &'run Placement,
        plan: &Plan,
        images: &HashMap<Reference, PinnedImage>,
        captured: &SchemaInputs,
        state: &Snapshot,
    ) -> Result<Self, DeploymentError> {
        let inventory = plan.inventory();
        let services = placement.resources.instances.iter().map(|instance| {
            let name = instance.name();
            let location = match &instance.placed.hosting {
                Hosting::Machine { engine, on } => {
                    let image = installed(instance, state).ok().flatten().map_or_else(|| engine.image().clone(), |installation| zirbana_placement::postgres::image(&installation));
                    Some((engine, on, crate::containers::pinned(&image).reference))
                }
                Hosting::Provider(_) => None,
            };
            (name, instance.placed.major, location, inventory.and_then(|inventory| inventory.managed.get(name)).map(|change| &change.configuration))
        });
        let services = serde_json::to_value(services.collect::<Vec<_>>())?;
        let containers = placement.resources.containers.iter().filter_map(|container| Some((container.id.to_string(), images.get(&container.image)?.digest.to_string())));
        let images = images.iter().map(|(reference, image)| (reference.to_string(), image.digest.to_string())).collect();
        Ok(Self { document, named, placement, services, schemas: captured.digests().collect(), images, containers: containers.collect() })
    }

    async fn begin(
        &self,
        host: &Host,
        built: (Option<crate::application::image::BuildInput>, &crate::inventory::Inventory),
        (source, execution): (Option<ReleaseSource>, Option<Fingerprint>),
        names: &BTreeMap<String, secrecy::SecretString>,
        claim: &Claim,
    ) -> Result<(Release<'run>, OperationId), DeploymentError> {
        let Self { document, named, placement, .. } = *self;
        let scheduled = placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        let apps = document.apps.iter().filter(|app| scheduled.contains(&app.id)).collect::<Vec<_>>();
        let processes = placement.processes.iter().map(|run| (&run.process, &run.on)).collect::<Vec<_>>();
        let declared = (&document.schema, &document.backend, &document.hosted, &document.network, &document.telemetry, &apps, named);
        let intent = (declared, processes, &self.services, &placement.ingress, source, &self.schemas, &self.images);
        let owned = placement.resources.instances.iter().map(|instance| {
            let engine = if let Hosting::Machine { engine, .. } = instance.placed.hosting { engine } else { ServiceEngine::Postgres };
            (instance, engine)
        });
        claim
            .update(|state| {
                state.contents.declared = Some(Box::new(state.contents.declaration((&state.records, state.journal()), named)));
                let release = Release::new((document, named), host, &placement.processes, &intent, names, state, built)?;
                state.contents.record = core::mem::take(&mut state.contents.record).place(owned).0;
                let operation = release.begin(state, source, Timestamp::now())?;
                state.execution = execution;
                let guard = self.guard(state, &BTreeMap::new())?;
                state.journal_mut().receive(&operation, NativeReceipt::ReleaseGuard { digest: guard })?;
                Ok((release, operation))
            })
            .await
    }

    fn guard(&self, state: &mut Snapshot, attachments: &BTreeMap<Name, NetworkAttachment>) -> Result<Fingerprint, StateFailure> {
        let Self { document, named, placement, services, schemas, containers, .. } = self;
        let place = named.place.iter().filter(|rule| !matches!(&rule.workload, Workload::Declared(address) if address.kind() == Kind::Process)).cloned().collect();
        let infrastructure = Environment { apps: None, place, routes: Vec::new(), overrides: Vec::new(), telemetry: None, prometheus: Vec::new(), backup: None, ..(*named).clone() };
        let public = placement.routes.iter().filter(|route| route.route.visibility == Visibility::Public);
        let public = public.map(|route| (&route.address.fqdn, (named.route_zone(&route.route), &route.route.edge))).collect::<BTreeMap<_, _>>();
        let guarded = (infrastructure, &document.hosted, &document.network, services, &placement.ingress, schemas, containers, attachments, public);
        let held = &state.contents;
        let servers = state.records.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Machine(_)])).map(|(address, record)| (address, record.outputs())).collect::<BTreeMap<_, _>>();
        let inputs = serde_json::to_value((&guarded, (servers, &held.hosts, &held.volumes, &held.record)))?;
        state.fingerprint(&inputs)
    }
}

fn installed(instance: &zirbana_placement::services::Instance<zirbana_placement::services::InstancePlacement>, state: &Snapshot) -> Result<Option<Installation>, DeploymentError> {
    let stored = state.contents.record.instances.get(instance.name()).and_then(|held| held.postgres.as_deref());
    let requested = instance.placed.machine().and_then(|_| instance.postgres_installation().transpose()).transpose();
    let installation = requested.and_then(|requested| requested.map(|requested| if stored.is_some() { requested.preserving(stored) } else { Ok(requested) }).transpose());
    installation.map_err(crate::services::postgres::invalid(instance.name()))
}
