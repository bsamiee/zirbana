pub(crate) mod graph;
mod hosts;
mod releases;

use core::future::pending;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use futures::future::{OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use zirbana::app::process::{Ready, Stop};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::Target;
use zirbana_code_hosts::Commit;
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::services::Hosting;
use zirbana_provisioning::execution::{ChangeError, Event, Execution, Failure, Fault, Outputs, Run as Execute, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_registry::PinnedImage;
use zirbana_state::records::Revision;
use zirbana_state::{Scope, StateFailure};

use self::graph::{CONTAINERS, Planning};
use self::hosts::Host;
use self::releases::AppRelease;
use crate::DeploymentError;
use crate::application::image::Builds;
use crate::host::{Run, released};
use crate::ingress::{Ingress, dns};
use crate::inventory::{Stays, ssh};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::network::Topology;
use crate::operator::Operator;
use crate::plan::works::{installed, owned};
use crate::plan::{Deployment, Opening};
use crate::release::{Contents, is_resumed, is_switched, without_apps};
use crate::report::Plan;
use crate::rollout::{Applied, MachineApplied, Outcome, Promotion, PublishedService};
use crate::services::postgres::schemas::SchemaInputs;
use crate::state::{Claim, DeploymentIdentity, Snapshot, covers, environment};
use crate::suppliers::{Suppliers, change, failed};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
struct Deploying<'run> {
    #[deref]
    planning: Planning<'run>,
    operator: &'run Operator<'run>,
    host: &'run crate::host::Host,
    images: &'run HashMap<Reference, PinnedImage>,
    captured: &'run SchemaInputs,
    builds: &'run Builds<'run>,
    refusals: &'run BTreeMap<Address, String>,
    release: DeploymentIdentity,
    claim: &'run Claim,
    connections: Connections<'run>,
    bound: NonZero<usize>,
    routed_containers: BTreeSet<Id<{ Kind::Container }>>,
    units: BTreeSet<String>,
    hosts: &'run BTreeMap<&'run Name, Host<'run>>,
    apps: BTreeMap<Name, AppRelease<'run>>,
    databases: BTreeMap<&'run Name, OnceCell<HostedEndpoint>>,
    ingress: OnceCell<Ingress<'run>>,
    checksums: OnceCell<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

pub(crate) async fn access(
    operator: &Operator<'_>,
    named: &Environment,
    state: Result<Snapshot, DeploymentError>,
    bound: NonZero<usize>,
) -> Result<(BTreeMap<Name, Result<servers::Access, DeploymentError>>, Snapshot), DeploymentError> {
    let (state, connections) = (state?, operator.connections(named));
    let hosts = named.machines.iter().filter(|machine| machine.uses_ssh());
    let reached = stream::iter(hosts).map(async |machine| (machine.id.name().clone(), servers::observe(&connections, machine, &state).await)).buffer_unordered(bound.get()).collect().await;
    Ok((reached, state))
}

pub(crate) async fn admit_operators(run: &Run, plan: &Plan, opening: &Opening<'_>, promotion: Option<Promotion>) -> Result<Option<Promotion>, DeploymentError> {
    let Opening { operator, named, basis, .. } = opening;
    let topology = Topology { backend: &operator.document.backend, environment: named, accounts: &operator.accounts };
    let networks = plan.inventory().map(|evidence| &evidence.connectivity).into_iter().flatten();
    let excluded = networks
        .filter_map(|(name, network)| Some((Address::from(Segment::Network(name.clone())).child(Segment::Ingress), network.internet_access.as_ref().filter(|access| !access.admits_operators())?)));
    let excluded = excluded.collect::<BTreeMap<_, _>>();
    let claim = operator.claim(run, Scope::write(excluded.keys()).reading([environment()]), format_args!("apply {}", named.id.name())).await?;
    let admitted = async {
        claim.require_basis(*basis).await?;
        let state = claim.state();
        let changes = excluded.keys().map(|address| change(&state, address.clone(), Action::Update, Value::Null));
        let graph = Graph::new(changes, &state.records).map_err(|invalid| DeploymentError::Reported(invalid.to_string()))?;
        let (admitted, ended) = execute(graph, BTreeMap::new(), run.parallel, &claim, async { run.ended(run.interrupted().await) }, async |step| {
            let access = excluded.get(&step.change.address).ok_or_else(|| DeploymentError::Unplaced { environment: named.id.name().clone() })?;
            Box::pin(topology.admit(&access.desired, step, &claim.state())).await
        })
        .await;
        ended.map_or_else(|| failed(admitted), Err)?;
        Ok(claim.state().basis()?)
    };
    let admitted = admitted.await;
    let current = released(claim, admitted).await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.map(|expected| if expected == *basis { current } else { expected }), ..promotion }))
}

// --- [APPLICATION]

pub(crate) async fn apply(run: &Run, mut plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let target = deployment.named.id.name();
    let command = format_args!("apply {target}{}", deployment.apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
    let claim = deployment.operator.claim(run, deployment.scope.clone(), command).await?;
    let is_reviewed = plan.executable.take().is_some();
    let graph = plan.changes.clone().ok_or_else(|| DeploymentError::Unplaced { environment: target.clone() })?;
    let result = async {
        if let Some(expected) = promotion.and_then(|promotion| promotion.expected) {
            claim.require_basis(expected).await?;
        }
        claim.require_parts(&deployment.basis).await?;
        let state = claim.state();
        if is_reviewed && state.pending().is_none() && graph.changes().next().is_none() {
            return Ok(Outcome { release: state.applied().cloned(), ..Outcome::default() });
        }
        Box::pin(deploy(run, &deployment, &plan, graph, promotion.and_then(|promotion| promotion.source), &claim)).await
    };
    let result = result.await;
    released(claim, result).await.map(|outcome| Applied { plan, outcome })
}

async fn deploy(run: &Run, deployment: &Deployment<'_>, plan: &Plan, graph: Graph<Address, Value>, source: Option<Commit>, claim: &Claim) -> Result<Outcome, DeploymentError> {
    let Deployment { operator, named, apps, placement, machines, images, builds, schemas, works, contents, refusals, .. } = deployment;
    let document = operator.document;
    let host = crate::host::Host { auth_config: operator.held.docker_auth_config.clone(), ..operator.host.clone() };
    let state = claim.state();
    let protected = crate::changes::protected(document, Some(named));
    let planning = Planning {
        document,
        named,
        project: &operator.project,
        topology: Topology { backend: &document.backend, environment: named, accounts: &operator.accounts },
        placement,
        inventory: plan.inventory().ok_or_else(|| DeploymentError::Unplaced { environment: named.id.name().clone() })?,
        machines,
        state: &state,
        works: &works.known,
        contents,
        gateway: crate::ingress::owner(named, placement, &state)?,
        protected: &protected,
        is_whole: apps.is_empty(),
    };
    let hosts = named.machines.iter().map(|machine| (machine.id.name(), Host::new(machine, &planning, refusals))).collect::<BTreeMap<_, _>>();
    let covered = if apps.is_empty() { BTreeSet::from([environment()]) } else { apps.iter().map(Address::from).collect() };
    claim.retain().await?;
    let release = begin(&planning, deployment, Revision::new(host.started), source, &covered, claim).await?;
    let begun = claim.state();
    let releases = planning.deployed().filter_map(|app| Some((app.id.name().clone(), Some(app), Some(contents.get(app.id.name())?))));
    let releases = releases.chain(planning.undeclared().into_iter().map(|name| (name, None, None)));
    let releases = releases.map(|(name, app, held)| Ok((name.clone(), AppRelease::new(&name, app, held, &planning, &begun)?))).collect::<Result<_, DeploymentError>>()?;
    let workloads = graph.iter().map(|change| (change.address.clone(), planning.units(&change.address))).filter(|(_, units)| !units.is_empty()).collect::<BTreeMap<_, _>>();
    let hosted = placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_)));
    let deploying = Deploying {
        planning,
        operator,
        host: &host,
        images,
        captured: schemas,
        builds,
        refusals,
        release,
        claim,
        connections: operator.connections(named),
        bound: run.parallel,
        routed_containers: placement.routes.iter().filter_map(|route| if let Target::Declared(address) = &route.route.target { address.try_into().ok() } else { None }).collect(),
        units: workloads.values().flatten().cloned().collect(),
        hosts: &hosts,
        apps: releases,
        databases: hosted.map(|instance| (instance.name(), OnceCell::new())).collect(),
        ingress: OnceCell::new(),
        checksums: OnceCell::new(),
    };
    let limits = BTreeMap::from([(None, NonZero::<usize>::MAX)]);
    let interrupted = async { run.ended(run.interrupted().await) };
    let (mut applied, ended) = execute(graph, limits, run.parallel, claim, interrupted, async |step| deploying.perform(step).await).await;
    if ended.is_some() {
        deploying.recover(&mut applied).await;
    }
    let is_finished = applied.failed.is_empty() && applied.withheld.is_empty() && ended.is_none();
    deploying.conclude(is_finished.then_some(&covered), &workloads).await?;
    Ok(deploying.report(applied, ended).await)
}

pub(crate) async fn execute(
    graph: Graph<Address, Value>,
    limits: BTreeMap<Option<String>, NonZero<usize>>,
    limit: NonZero<usize>,
    claim: &Claim,
    interrupted: impl Future<Output = DeploymentError>,
    perform: impl AsyncFn(&mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError>,
) -> (Execution<Address, DeploymentError>, Option<DeploymentError>) {
    let stop = CancellationToken::new();
    let executing = Execute { limit, limits, stop: stop.clone(), records: claim.into(), events: Some(&|address, event| reported(address, &event)), .. };
    let mut applying = Box::pin(graph.execute(&executing, async |step, _| {
        let stopped = async {
            stop.cancelled().await;
            sleep(Duration::from(Stop::within())).await;
        };
        tokio::select! {
            performed = Box::pin(perform(step)) => performed,
            () = stopped => step.bounded(pending()).await?,
        }
    }));
    tokio::select! {
        applied = &mut applying => (applied, None),
        ended = interrupted => {
            stop.cancel();
            (applying.await, Some(ended))
        }
    }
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

pub(crate) const fn is_unfinished(failure: &Failure<Address, DeploymentError>) -> bool {
    matches!(failure, Failure::Change(ChangeError { fault: Fault::Unfinished(_), .. }) | Failure::Effect(DeploymentError::Change(ChangeError { fault: Fault::Unfinished(_), .. })))
}

// --- [CHANGES]

impl Deploying<'_> {
    async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address.clone();
        self.refusals.get(address).map_or(Ok(()), |reason| Err(DeploymentError::Reported(reason.clone())))?;
        let performed = match address.segments() {
            [Segment::Route(host)] => return Box::pin(self.announce(host, step)).await,
            [Segment::App(_), Segment::Process(_)] => return Box::pin(self.run_process(&ProcessReference::try_from(address)?, step)).await,
            [Segment::App(name), Segment::Release] => return Box::pin(self.release_app(name, step)).await,
            [container @ Segment::Container(_), Segment::Ingress] => return Box::pin(self.publish_container(&container.clone().into(), step)).await,
            [Segment::Machine(name), Segment::Ingress] if step.change.action == Action::Remove => return Box::pin(self.leave_gateway(name, step)).await,
            [Segment::Machine(name), Segment::Release] => return Box::pin(self.finish_containers(name, step)).await,
            [Segment::Machine(name), Segment::Runtime] => step.bounded(Box::pin(self.prepare(name))).await?,
            [Segment::Machine(name), Segment::Services] => step.bounded(Box::pin(self.serve(name, step))).await?,
            [Segment::Machine(name), Segment::Daemons] => step.bounded(Box::pin(self.supervise(name))).await?,
            [Segment::Machine(name), Segment::Artifacts] => step.bounded(Box::pin(self.discard(name))).await?,
            [Segment::Machine(name), Segment::Ingress] => step.bounded(Box::pin(self.open_gateway(name))).await?,
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => step.bounded(self.connect_tunnel(address)).await?,
            [Segment::Instance(_)] => step.bounded(self.database(address, step)).await?,
            [Segment::Instance(_), Segment::Release] => step.bounded(Box::pin(self.release_shares(address))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(self.acquire(name)).await?,
            [Segment::App(name), Segment::Ingress] => step.bounded(Box::pin(self.publish_app(name))).await?,
            [Segment::Network(_), ..] => return self.supply(step).await,
            _ if step.change.part_of.is_none() && step.change.recorded => return self.supply(step).await,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    fn owns(&self, unit: &str) -> bool { self.is_whole || self.units.contains(unit) }

    async fn supply(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let gateway = match step.change.address.segments() {
            [Segment::Machine(name), Segment::Forwarding] if self.topology.gateways().any(|gateway| gateway == name) => Some(self.host(name)?),
            _ => None,
        };
        let login = OptionFuture::from(gateway.map(|host| self.login(host))).await.transpose()?;
        let suppliers = Suppliers {
            topology: self.topology,
            connections: &self.connections,
            project: self.project,
            ingress: self.named.public_ingress(&self.placement.routes),
            claim: self.claim,
            dockers: &BTreeMap::new(),
        };
        Box::pin(suppliers.perform(step, login)).await
    }

    async fn recover(&self, execution: &mut Execution<Address, DeploymentError>) {
        let within = Some(Duration::from(Ready::within()));
        let recovering = self.hosts.iter().filter_map(|(name, host)| Some((name, host.runtime.get()?))).map(async |(machine, runtime)| {
            if let Err(errors) = runtime.docker(within).recover_replacements(self.project, |unit| self.owns(unit)).await {
                errors.iter().for_each(|error| tracing::error!(%machine, %error, "container recovery failed"));
            }
        });
        join_all(recovering).await;
        let state = self.claim.state();
        let interrupted = self.apps.values().filter(|held| held.app.is_some() && (execution.withheld.contains_key(&held.address) || execution.failed.get(&held.address).is_some_and(is_unfinished)));
        let releasing = interrupted.filter_map(|held| {
            let concerns = |address: &&Address| **address != held.address && self.concerns(held, address);
            let needs = execution.withheld.keys().chain(execution.failed.keys()).filter(concerns).cloned().collect::<BTreeSet<_>>();
            let is_waiting = needs.is_empty() && self.expiry(&state, |address| self.concerns(held, address)).is_ok_and(|remaining| remaining.is_some());
            (!is_waiting).then_some(async move { (held.address.clone(), self.settle_app(held, needs, within).await) })
        });
        for (address, settled) in join_all(releasing).await {
            (execution.withheld.remove(&address), execution.failed.remove(&address));
            match settled {
                Ok(outputs) => drop(execution.completed.insert(address, outputs)),
                Err(error) => drop(execution.failed.insert(address, Failure::Effect(error))),
            }
        }
    }

    async fn conclude(&self, finished: Option<&BTreeSet<Address>>, workloads: &BTreeMap<Address, BTreeSet<String>>) -> Result<(), DeploymentError> {
        let listed = join_all(self.hosts.values().filter_map(|host| host.runtime.get()).map(async |runtime| runtime.docker.project_containers(self.project).await));
        let listed = listed.await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let running = listed.iter().flat_map(|containers| ssh::current(self.project, containers)).filter_map(|(name, held)| Some((name.into_owned(), held.id.clone()?))).collect::<BTreeMap<_, _>>();
        let held = workloads.iter().filter(|(address, _)| self.claim.writes(address));
        let held = held.map(|(address, units)| Ok((address, serde_json::to_value(units.iter().filter_map(|unit| running.get_key_value(unit)).collect::<BTreeMap<_, _>>())?)));
        let held = held.collect::<Result<Vec<_>, serde_json::Error>>()?;
        let concluding = self.claim.update(|state| {
            for (address, containers) in held {
                let outcome = state.records.get_mut(address).and_then(|record| record.standing.as_mut()?.outcome.as_mut()?.as_mut().ok());
                outcome.into_iter().for_each(|outputs| drop(outputs.values.insert(CONTAINERS.to_owned(), containers.clone())));
            }
            let Some(covered) = finished else { return Ok(()) };
            if self.is_complete() {
                state.forget(|address| self.includes_placed(address) || !self.claim.writes(address));
                let is_read = |address: &Address| self.inventory.undeclared.iter().any(|(left, stays)| *stays == Stays::Read && left.contains(address));
                state.records.retain(|address, _| !(is_read(address) && self.claim.writes(address)));
            }
            state.prune(|address| covers(covered, address) && self.claim.writes(address));
            state.commit_release(covered).map(drop)
        });
        Ok(concluding.await.map_err(|error: StateFailure| error)?)
    }

    async fn report(&self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Outcome {
        let state = self.claim.state();
        let launched = join_all(self.apps.values().map(async |held| core::mem::take(&mut *held.launched.lock().await))).await;
        let mut launched = grouped::<_, _, Vec<_>>(launched.into_iter().flatten().map(|(on, launch)| (on, [launch])));
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let instances = host.target.instances.iter().filter_map(|instance| Some((instance.name(), state.services.instances.get(instance.name())?)));
            let services = instances.flat_map(|(instance, held)| {
                held.ports.iter().map(move |(&port, published)| PublishedService { instance: instance.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied { host: host.runtime.get()?.connection.host().to_owned(), services: services.collect(), processes: launched.remove(name).unwrap_or_default() };
            Some((name.clone(), applied))
        });
        let machines = machines.collect();
        let finished = completed.keys().filter_map(|address| if let [Segment::App(name), Segment::Release] = address.segments() { Some(name.clone()) } else { None });
        let (released, removed) = finished.partition(|name| self.apps.get(name).is_some_and(|held| held.app.is_some()));
        Outcome { release: Some(self.release.clone()), released, removed, machines, ..Outcome::unfinished(failed, withheld, ended) }
    }

    fn expiry(&self, state: &Snapshot, concerns: impl Fn(&Address) -> bool) -> Result<Option<Duration>, DeploymentError> {
        if self.leaving()?.is_empty() { Ok(None) } else { dns::expiry(state, concerns) }
    }
}

// --- [IDENTITY]

async fn begin(
    planning: &Planning<'_>,
    deployment: &Deployment<'_>,
    revision: Revision,
    source: Option<Commit>,
    covered: &BTreeSet<Address>,
    claim: &Claim,
) -> Result<DeploymentIdentity, DeploymentError> {
    let Planning { document, named, placement, inventory, contents, .. } = planning;
    let images = deployment.images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect::<BTreeMap<_, _>>();
    let schemas = deployment.schemas.digests().collect::<Vec<_>>();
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
        let declared = (&document.schema, &document.backend, &document.hosted, &document.network, &document.telemetry, without_apps(named));
        let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app));
        let beside = beside.filter_map(|app| Some((app, Contents::read(state.record(&Address::from(Segment::App(app.clone())).child(Segment::Release))?.standing.as_ref()?).ok()?.identity)));
        let identities = beside.chain(contents.iter().map(|(app, held)| (app, held.identity))).collect::<BTreeMap<_, _>>();
        if claim.writes(&environment()) {
            state.keep_key(&deployment.works.key);
            state.declared = Some(Box::new(state.declaration(named)));
        }
        let stated = (declared, services, &placement.ingress, &schemas, &images);
        let fingerprint = state.fingerprint(&(stated, identities, deployment.builds.repository.map(ToString::to_string)))?;
        let held = state.resumed(covered).filter(|held| held.fingerprint == fingerprint && source.is_none_or(|source| held.source == Some(source)));
        let identity = held.cloned().unwrap_or(DeploymentIdentity { revision, fingerprint, source });
        for (address, record) in state.records.iter_mut().filter(|(address, _)| covers(covered, address) && claim.writes(address)) {
            let [Segment::App(app), Segment::Release] = address.segments() else { continue };
            if !is_resumed(record, contents.get(app))? && !is_switched(record)? {
                record.reject(format!("release {} replaced it", identity.revision));
            }
        }
        state.begin_release(&identity, covered)?;
        state.services = core::mem::take(&mut state.services).place(owned(placement)).0;
        Ok(identity)
    });
    beginning.await
}
