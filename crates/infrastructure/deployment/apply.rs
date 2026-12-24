pub(crate) mod graph;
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
use oci_spec::distribution::Reference;
use secrecy::SecretString;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Ready, Stop};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::Target;
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::placement::Placement;
use zirbana_placement::services::Hosting;
use zirbana_provisioning::execution::{ChangeError, Event, Execution, Failure, Fault, Outputs, Run as Execute, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::PinnedImage;
use zirbana_state::StateFailure;

use self::graph::{CONTAINERS, Planning};
use self::releases::{AppRelease, ReleaseRecord};
use crate::host::{Host, Run};
use crate::ingress::Ingress;
use crate::inventory::ssh;
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::plan::works::{installed, owned};
use crate::plan::{Deployment, Opening};
use crate::release::{Contents, Release};
use crate::report::Plan;
use crate::rollout::{Applied, MachineApplied, Outcome, Promotion, PublishedService};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, DeploymentIdentity, ReleaseSource, Snapshot, environment};
use crate::suppliers::{Suppliers, change, failed};
use crate::{Cancel, DeploymentError};

// --- [TYPES] ---------------------------------------------------------------------------

struct Deploying<'run> {
    operator: &'run Operator<'run>,
    named: &'run Environment,
    host: &'run Host,
    plan: &'run Plan,
    placement: &'run Placement,
    planning: Planning<'run>,
    images: &'run HashMap<Reference, PinnedImage>,
    captured: &'run SchemaInputs,
    release: &'run Release<'run>,
    claim: &'run Claim,
    topology: Topology<'run>,
    connections: Connections<'run>,
    stop: CancellationToken,
    bound: NonZero<usize>,
    routed_containers: BTreeSet<Id<{ Kind::Container }>>,
    desired: BTreeSet<String>,
    units: BTreeSet<String>,
    hosts: &'run BTreeMap<&'run Name, hosts::Host<'run>>,
    apps: BTreeMap<&'run Name, AppRelease<'run>>,
    removed: BTreeMap<Name, ReleaseRecord>,
    databases: BTreeMap<&'run Name, OnceCell<HostedEndpoint>>,
    ingress: OnceCell<Ingress<'run>>,
    checksums: OnceCell<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) async fn access(operator: &Operator<'_>, named: &Environment, state: Result<Snapshot, DeploymentError>, bound: NonZero<usize>) -> Result<(BTreeMap<Name, Result<servers::Access, DeploymentError>>, Snapshot), DeploymentError> {
    let state = state?;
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
    let Opening { operator, named, basis, .. } = opening;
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
    let command = format_args!("apply {target}{}", deployment.apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
    let claim = storage.open(target, deployment.scope.clone(), &operator.host.claimant(command)).await?;
    let is_reviewed = plan.executable.take().is_some();
    let graph = plan.changes().cloned().ok_or_else(|| DeploymentError::Unplaced { environment: target.clone() })?;
    let result = async {
        if let Some(expected) = promotion.and_then(|promotion| promotion.expected) {
            claim.require_basis(expected).await?;
        }
        claim.require_parts(&deployment.scope, &deployment.basis).await?;
        let state = claim.state();
        if is_reviewed && state.pending().is_none() && graph.changes().next().is_none() {
            return Ok(Outcome { release: state.applied().cloned(), ..Outcome::default() });
        }
        Box::pin(deploy(run, deployment, (&plan, graph), promotion.and_then(|promotion| promotion.source), &claim)).await
    };
    let result = result.await;
    crate::host::released(claim, result).await.map(|outcome| Applied { plan, outcome })
}

async fn deploy(run: &Run, deployment: Deployment<'_>, (plan, graph): (&Plan, Graph<Address, Value>), source: Option<ReleaseSource>, claim: &Claim) -> Result<Outcome, DeploymentError> {
    let Deployment { operator, named, apps, placement, machines, images, builds, schemas: captured, works, contents, refusals, .. } = deployment;
    let (operator, document) = (&operator, operator.document);
    let authenticated = Host { auth_config: operator.held.docker_auth_config.clone(), ..operator.host.clone() };
    let inventory = plan.inventory().ok_or_else(|| DeploymentError::Unplaced { environment: named.id.name().clone() })?;
    let state = claim.state();
    let planning = Planning {
        document,
        named,
        project: &operator.project,
        topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
        placement: &placement,
        inventory,
        machines: &machines,
        state: &state,
        works: &works.known,
        contents: &contents,
        gateway: crate::ingress::owner(named, &placement, &state)?,
        is_whole: apps.is_empty(),
    };
    let mut hosts = named.machines.iter().map(|machine| (machine.id.name(), hosts::Host::new(machine, machines.get(machine.id.name()), inventory))).collect::<BTreeMap<_, _>>();
    let is_accepted = |address: &Address| !refusals.contains_key(address);
    for instance in placement.resources.instances.iter().filter(|instance| is_accepted(&instance.address())) {
        let Hosting::Machine { engine, on } = &instance.placed.hosting else { continue };
        let host = hosts.get_mut(on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: on.name().clone() })?;
        host.target.instances.push(zirbana_placement::services::Instance { placed: *engine, ..instance.clone() });
    }
    for container in placement.resources.containers.iter().filter(|container| is_accepted(&(&container.id).into()) && planning.includes(&(&container.id).into())) {
        let host = hosts.get_mut(container.on.name()).ok_or_else(|| DeploymentError::Unplaced { environment: container.on.name().clone() })?;
        host.target.containers.push(zirbana::container::Container { on: (), ..container.clone() });
    }
    claim.retain().await?;
    let covered = if apps.is_empty() { BTreeSet::from([environment()]) } else { apps.iter().map(Address::from).collect() };
    let release = begin(&planning, &authenticated, (&images, &captured), (builds, &covered), (source, &works.key), claim).await?;
    let begun = claim.state();
    let runs = |app: &Id<{ Kind::App }>| {
        placement.processes.iter().filter(|placed| placed.process.app == *app).flat_map(|placed| placed.on.keys().into_iter().map(|on| on.name().clone())).collect::<BTreeSet<_>>()
    };
    let releases = planning.deployed().filter_map(|app| Some((app, contents.get(app.id.name())?)));
    let releases = releases.map(|(app, held)| Ok((app.id.name(), AppRelease::new(app, held, runs(&app.id), &begun)?))).collect::<Result<_, DeploymentError>>()?;
    let removed = planning.undeclared().into_iter().map(|name| ReleaseRecord::new(&Segment::App(name.clone()).into(), None, &begun).map(|record| (name, record))).collect::<Result<_, _>>()?;
    let mut deploying = Deploying {
        operator,
        named,
        host: &authenticated,
        plan,
        placement: &placement,
        planning,
        images: &images,
        captured: &captured,
        release: &release,
        claim,
        topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
        connections: operator.connections(named),
        stop: CancellationToken::new(),
        bound: run.parallel,
        routed_containers: placement.routes.iter().filter_map(|route| if let Target::Declared(address) = &route.route.target { address.try_into().ok() } else { None }).collect(),
        desired: BTreeSet::new(),
        units: BTreeSet::new(),
        hosts: &hosts,
        apps: releases,
        removed,
        databases: placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(|instance| (instance.name(), OnceCell::new())).collect(),
        ingress: OnceCell::new(),
        checksums: OnceCell::new(),
    };
    deploying.desired = deploying.wanted().map(|(.., name)| name).collect();
    let workloads = graph.iter().filter(|change| !deploying.planning.units(&change.address).is_empty()).map(|change| change.address.clone()).collect::<Vec<_>>();
    deploying.units = workloads.iter().flat_map(|address| deploying.planning.units(address)).collect();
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
    deploying.conclude(&covered, (&workloads, is_finished)).await?;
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
        match address.segments() {
            [Segment::Route(host)] => return Box::pin(self.announce(host, step)).await,
            [Segment::App(_), Segment::Process(_)] => return Box::pin(self.run_process(&ProcessReference::try_from(address)?, step)).await,
            [Segment::Container(_), Segment::Ingress] => return Box::pin(self.publish_container(&address.parent().unwrap_or_else(|| address.clone()), step)).await,
            [Segment::App(name), Segment::Release] => {
                let released = Box::pin(self.release_app(name, step.incomplete().into_iter().cloned().collect())).await?;
                if let Some(state) = self.apps.get(name) {
                    state.record.complete(self.claim, released.clone()).await?;
                }
                return Ok(released);
            }
            _ => (),
        }
        if let ([Segment::Machine(name), Segment::Ingress], Action::Remove) = (address.segments(), step.change.action) {
            return Box::pin(self.leave_gateway(name, step)).await;
        }
        let performed = match address.segments() {
            [Segment::Machine(name), Segment::Runtime] => step.bounded(Box::pin(self.prepare(name))).await?,
            [Segment::Machine(name), Segment::Services] => step.bounded(Box::pin(self.serve(name, step))).await?,
            [Segment::Machine(name), Segment::Daemons] => step.bounded(Box::pin(self.supervise(name))).await?,
            [Segment::Machine(name), Segment::Artifacts] => step.bounded(Box::pin(self.discard(name))).await?,
            [Segment::Machine(name), Segment::Release] => step.bounded(Box::pin(self.finish_containers(name))).await?,
            [Segment::Machine(name), Segment::Ingress] if step.change.action != Action::Remove => step.bounded(Box::pin(self.open_gateway(name))).await?,
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => step.bounded(self.connect_tunnel(address)).await?,
            [Segment::Instance(_)] => step.bounded(self.database(address, step)).await?,
            [Segment::Instance(_), Segment::Release] => step.bounded(Box::pin(self.release_shares(address))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(self.acquire(name)).await?,
            [Segment::App(name), Segment::Ingress] => step.bounded(Box::pin(self.publish_app(name))).await?,
            _ if step.change.recorded || matches!(address.segments(), [Segment::Network(_), ..]) => return self.supply(step).await,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    fn owns(&self, unit: &str) -> bool { self.planning.is_whole || self.units.contains(unit) }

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

    async fn recover(&self, execution: &mut Execution<Address, DeploymentError>) {
        let within = Duration::from(Ready::within());
        let recovering = self.hosts.iter().filter_map(|(name, host)| Some((name, host.runtime.get()?))).map(async |(machine, runtime)| {
            if let Err(errors) = runtime.docker.clone().with_request_timeout(within).recover_replacements(&self.operator.project, |unit| self.owns(unit)).await {
                errors.iter().for_each(|error| tracing::error!(%machine, %error, "container recovery failed"));
            }
        });
        join_all(recovering).await;
        let routes = crate::ingress::routed(self.placement);
        let releasing = self.apps.values().filter(|state| execution.withheld.contains_key(&state.record.address)).map(async |state| {
            let (id, name, record) = (Address::from(&state.app.id), state.app.id.name(), &state.record);
            let hosts = routes.get(&id).into_iter().flatten().map(|route| &route.address.fqdn).collect::<BTreeSet<_>>();
            let concerns = |address: &&Address| match address.segments() {
                [Segment::App(app), part] => app == name && *part != Segment::Release,
                [Segment::Route(host)] => hosts.contains(host),
                _ => false,
            };
            let needs = execution.withheld.keys().chain(execution.failed.keys()).filter(concerns).cloned().collect();
            let released = timeout(within, Box::pin(self.release_app(name, needs))).await.ok()?;
            let completed = match released {
                Ok(outputs) => record.complete(self.claim, outputs.clone()).await.map(|()| outputs),
                Err(error) => Err(error),
            };
            Some((&record.address, completed))
        });
        for (address, released) in join_all(releasing).await.into_iter().flatten() {
            execution.withheld.remove(address);
            match released {
                Ok(outputs) => drop(execution.completed.insert(address.clone(), outputs)),
                Err(error) => drop(execution.failed.insert(address.clone(), Failure::Effect(error))),
            }
        }
    }

    async fn conclude(&self, covered: &BTreeSet<Address>, (workloads, is_finished): (&[Address], bool)) -> Result<(), DeploymentError> {
        let project = &self.operator.project;
        let listed = self.hosts.values().filter_map(|host| host.runtime.get()).map(async |runtime| runtime.docker.project_containers(project).await);
        let listed = join_all(listed).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let running = listed.iter().flat_map(|containers| ssh::current(project, containers)).filter_map(|(name, held)| Some((name.into_owned(), held.id.clone()?))).collect::<BTreeMap<_, _>>();
        let held = |address: &Address| self.planning.units(address).into_iter().filter_map(|unit| running.get(&unit).map(|id| (unit, id.clone()))).collect::<BTreeMap<_, _>>();
        let held = workloads.iter().filter(|address| self.claim.writes(address)).map(|address| Ok((address, serde_json::to_value(held(address))?))).collect::<Result<Vec<_>, serde_json::Error>>()?;
        let concluding = self.claim.update(|state| {
                for (address, containers) in held {
                    let outcome = state.records.get_mut(address).and_then(|record| record.standing.as_mut()?.outcome.as_mut()?.as_mut().ok());
                    outcome.into_iter().for_each(|outputs| drop(outputs.values.insert(CONTAINERS.to_owned(), containers.clone())));
                }
                if !is_finished {
                    return Ok(());
                }
                if self.planning.is_complete() {
                    let is_workload =
                        |address: &Address| matches!(address.segments().first(), Some(Segment::App(_) | Segment::Container(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_)));
                    state.records.retain(|address, record| record.open().is_some() || !is_workload(address) || self.planning.includes_placed(address));
                }
                state.commit_release(covered).map(drop)
            });
        Ok(concluding.await.map_err(|error: StateFailure| error)?)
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

async fn begin<'run>(
    Planning { document, named, placement, inventory, contents, .. }: &Planning<'run>,
    host: &Host,
    (images, captured): (&HashMap<Reference, PinnedImage>, &SchemaInputs),
    (builds, covered): (crate::application::image::Builds<'run>, &BTreeSet<Address>),
    (source, key): (Option<ReleaseSource>, &SecretString),
    claim: &Claim,
) -> Result<Release<'run>, DeploymentError> {
    let (images, schemas) = (images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect::<BTreeMap<_, _>>(), captured.digests().collect::<Vec<_>>());
    let beginning = claim.update(|state| {
        let services = placement.resources.instances.iter().map(|instance| {
            let location = match &instance.placed.hosting {
                Hosting::Machine { engine, on } => {
                    let image = installed(instance, state).ok().flatten().map_or_else(|| engine.image().clone(), |installation| zirbana_placement::postgres::image(&installation));
                    Some((*engine, on, crate::containers::pinned(&image).reference))
                }
                Hosting::Provider(_) => None,
            };
            (instance.name(), instance.placed.major, location, inventory.managed.get(instance.name()).map(|change| &change.configuration))
        });
        let services = serde_json::to_value(services.collect::<Vec<_>>())?;
        let declared = (&document.schema, &document.backend, &document.hosted, &document.network, &document.telemetry, crate::release::without_apps(named));
        let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app));
        let beside = beside.filter_map(|app| Some((app.clone(), Contents::read(state.record(&Address::from(Segment::App(app.clone())).child(Segment::Release))?.standing.as_ref()?)?.identity)));
        let stated = (declared, services, &placement.ingress, &schemas, &images);
        let beside = beside.collect::<BTreeMap<_, _>>();
        if claim.writes(&environment()) {
            state.keep_key(key);
            state.contents.declared = Some(Box::new(state.contents.declaration(&state.records, named)));
        }
        let release = Release::begin(host, (contents, beside), (&stated, source), (builds, covered), state)?;
        state.contents.record = core::mem::take(&mut state.contents.record).place(owned(placement)).0;
        Ok(release)
    });
    beginning.await
}
