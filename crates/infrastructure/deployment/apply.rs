use core::{future::pending, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::nonpoison::Mutex;

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use serde_json::Value;
use tokio::{sync::OnceCell, time::sleep};
use tokio_util::sync::CancellationToken;
use zirbana::reference::{Address, Kind, ProcessReference, Segment};
use zirbana::{app::process::Ready, errors::grouped, names::Name};
use zirbana_placement::connection::HostedEndpoint;
use zirbana_placement::services::{Hosting, ServicePlacement};
use zirbana_provisioning::execution::{self, Event, Execution, Outputs, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::supervision::Stop;
use zirbana_state::{Scope, records::Revision};

use self::graph::{Assignment, Planning};
use self::{hosts::Host, releases::AppRelease};
use crate::DeploymentError;
use crate::changes::{Protections, change, machine_address, protected};
use crate::continuity::replacement;
use crate::ingress::{Ingress, Publication, dns};
use crate::inventory::{Stays, ssh};
use crate::plan::resources::{service_engines, service_image};
use crate::plan::{Deployment, Opening, Planner};
use crate::release::{Contents, is_resumed, is_switched, without_apps};
use crate::requests::{self, Failure, Phase};
use crate::rollout::{Applied, MachineApplied, Outcome, Promotion, PublishedService};
use crate::state::{CONTAINERS, Claim, DeploymentIdentity, Progress, Snapshot, covered, covers, environment};
use crate::suppliers::Suppliers;
use crate::{disclosure::Kept, host::Run};
use crate::{machines::connections::Connections, network::Topology};
use crate::{report::Plan, rollback::needed};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod graph;
mod hosts;
mod releases;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
struct Deploying<'run> {
    #[deref]
    planning: Planning<'run>,
    deployment: &'run Deployment<'run>,
    host: &'run crate::host::Host,
    release: DeploymentIdentity,
    claim: &'run Claim,
    connections: Connections<'run>,
    restoring_routes: Vec<(Address, Publication, OnceCell<()>)>,
    workloads: BTreeMap<Address, Vec<(&'run Name, String)>>,
    hosts: &'run BTreeMap<&'run Name, Host<'run>>,
    apps: BTreeMap<Name, AppRelease<'run>>,
    databases: BTreeMap<&'run Name, OnceCell<HostedEndpoint>>,
    leaving: Mutex<BTreeSet<Address>>,
    ingress: OnceCell<Ingress<'run>>,
    checksums: OnceCell<Vec<u8>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

pub(crate) async fn admit_operators(run: &Run, plan: &Plan, opening: &Opening<'_>, promotion: Option<Promotion>) -> Result<Option<Promotion>, DeploymentError> {
    let Opening { planner: Planner { operator, named, review, .. }, ingress, state: planned } = opening;
    let topology = Topology { ingress: *ingress, ..operator.topology(named) };
    let networks = plan.inventory().map(|evidence| &evidence.connectivity).into_iter().flatten();
    let excluded = networks.filter(|(_, network)| network.internet_access.as_ref().is_some_and(|access| !access.admits_operators()));
    let excluded = excluded.map(|(name, _)| Address::from(Segment::Network(name.clone())).child(Segment::Ingress)).collect::<BTreeSet<_>>();
    let saved = review.saved();
    let (scope, basis) = match saved {
        Some(saved) => (saved.scope.clone(), saved.opening(&excluded, planned)?),
        None => {
            let scope = Scope::write(&excluded).reading([environment()]).reading(planned.moving.values());
            let basis = planned.parts(&scope)?;
            (scope, basis)
        }
    };
    let admitting = operator.reviewed(run, scope.clone(), format!("apply {}", named.id.name()), async |inspection| {
        let state = inspection.state();
        state.require_basis(named.id.name(), &scope, promotion.and_then(|promotion| promotion.expected), &basis, &planned.moving)?;
        crate::rotation::ensure_idle(&state, named.id.name())?;
        crate::continuity::service_restore::ensure_idle(&state)?;
        crate::continuity::data::ensure_idle(&state)?;
        promotion.filter(Promotion::delivers).into_iter().try_for_each(|_| crate::rollback::permitted(&state, named.id.name()))?;
        let changes = excluded.iter().map(|address| change(&state, address.clone(), Action::Update, Value::Null));
        let graph = Graph::new(changes, &state.records)?;
        let claim = inspection.accept().await?;
        if let Some(saved) = saved {
            claim.begin(saved.revision.id, Some(saved.review_basis()?.fingerprint));
        }
        let admitted = execute(run, graph, BTreeMap::new(), claim, false, pending(), async |step| Box::pin(topology.converge(None, step, &state)).await);
        completed(admitted.await)?;
        Ok(claim.state().basis()?)
    });
    let current = admitting.await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.and(Some(current)), ..promotion }))
}

// --- [APPLICATION]

pub(crate) async fn apply(run: &Run, mut plan: Plan, deployment: Deployment<'_>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let Planner { operator, named, apps, .. } = &deployment.assignment.planner;
    let target = named.id.name();
    let command = format_args!("apply {target}{}", apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
    let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: target.clone() })?;
    let moves = &plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: target.clone() })?.renamed;
    let applying = operator.reviewed(run, deployment.scope.clone(), command, async |review| {
        let state = review.state();
        state.require_basis(target, &deployment.scope, promotion.and_then(|promotion| promotion.expected), &deployment.basis, moves)?;
        crate::rotation::ensure_idle(&state, target)?;
        crate::continuity::service_restore::ensure_idle(&state)?;
        crate::continuity::data::ensure_idle(&state)?;
        promotion.filter(Promotion::delivers).into_iter().try_for_each(|_| crate::rollback::permitted(&state, target))?;
        let claim = review.accept().await?;
        if let Some(reviewed) = deployment.reviewed.filter(|_| graph.changes().next().is_none())
            && match state.progress(reviewed) {
                Progress::Applied(_) => true,
                Progress::Pending => false,
                Progress::Unstarted => state.unsettled(&deployment.scope).is_none(),
            }
        {
            let release = state.release(reviewed).or_else(|| state.resumed(&covered(apps))).cloned();
            if claim.writes(&environment())
                && let Some(held) = release.as_ref().filter(|held| state.whole_release() == Some(*held))
            {
                Box::pin(crate::runs::retain_deployment(run, operator, claim, held.revision.id, !named.preview && promotion.as_ref().is_some_and(Promotion::delivers))).await?;
            }
            return Ok(Outcome { release, ..Outcome::default() });
        }
        Box::pin(deploy(run, &deployment, &plan, graph, promotion, claim)).await
    });
    let outcome = applying.await?;
    Ok(Applied { plan, outcome })
}

pub(crate) async fn apply_claimed(run: &Run, mut plan: Plan, deployment: Deployment<'_>, claim: &Claim) -> Result<Applied, DeploymentError> {
    let name = deployment.assignment.planner.named.id.name();
    let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
    claim.require_current().await?;
    (claim.state().parts(&deployment.scope)? == deployment.basis).ok_or_else(|| DeploymentError::Stale { environment: name.clone(), reason: "the recorded deployment changed".to_owned() })?;
    let outcome = Box::pin(deploy(run, &deployment, &plan, graph, None, claim)).await?;
    Ok(Applied { plan, outcome })
}

async fn deploy(run: &Run, deployment: &Deployment<'_>, plan: &Plan, graph: Graph<Address, Value>, promotion: Option<Promotion>, claim: &Claim) -> Result<Outcome, DeploymentError> {
    let Deployment { assignment, refusals, .. } = deployment;
    let Assignment { planner: Planner { operator, named, apps, .. }, placement, contents, .. } = assignment;
    let (state, protected) = (claim.state(), protected(operator.document, Some(named)));
    let planning = Planning::new(assignment, plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: named.id.name().clone() })?, &state)?;
    for (address, needs) in &plan.awaiting_restore {
        run.progressed(requests::Progress::Change { address: address.clone(), phase: Phase::Withheld { needs: needs.clone() } });
    }
    Box::pin(replacement::pause(operator, claim, &planning.waiting, run.parallel)).await?;
    let hosts = named.machines.iter().map(|machine| (machine.id.name(), Host::new(machine, assignment, &planning, refusals))).collect::<BTreeMap<_, _>>();
    let covered = match assignment.planner.review {
        crate::plan::Review::Rotation(workloads) => workloads.clone(),
        crate::plan::Review::Recovery(_) => apps.iter().map(Address::from).collect(),
        _ if !plan.awaiting_restore.is_empty() => planning
            .deployed()
            .map(|app| Address::from(&app.id))
            .filter(|owner| planning.waits_for(owner).is_none())
            .chain(planning.undeclared().into_iter().map(|name| Segment::App(name).into()))
            .collect(),
        _ => covered(apps),
    };
    let release = begin(&planning, deployment, &graph, promotion, &covered, claim).await?;
    if covered.contains(&environment()) {
        Box::pin(crate::runs::retain_deployment(run, operator, claim, release.revision.id, !named.preview && promotion.as_ref().is_some_and(Promotion::delivers))).await?;
    }
    let begun = claim.state();
    let releases = planning.deployed().filter_map(|app| Some((app.id.name().clone(), Some(app), Some(contents.get(app.id.name())?))));
    let releases = releases.chain(planning.undeclared().into_iter().map(|name| (name, None, None)));
    let releases = releases.map(|(name, app, held)| Ok((name.clone(), AppRelease::new(&name, app, held, assignment, &protected, &begun)?))).collect::<Result<_, DeploymentError>>()?;
    let workloads = graph.iter().map(|change| (change.address.clone(), planning.placed(&change.address))).filter(|(_, units)| !units.is_empty()).collect();
    let hosted = placement.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_)));
    let restoring_routes = planning.unfinished()?.into_iter().map(|(address, publication)| (address, publication, OnceCell::new())).collect();
    let deploying = Deploying {
        planning,
        deployment,
        host: operator.host,
        release,
        claim,
        connections: operator.connections(named).resuming(|name| Some(hosts.get(name)?.standing?.connection.clone())),
        restoring_routes,
        workloads,
        hosts: &hosts,
        apps: releases,
        databases: hosted.map(|instance| (instance.name(), OnceCell::new())).collect(),
        leaving: Mutex::default(),
        ingress: OnceCell::new(),
        checksums: OnceCell::new(),
    };
    let limits = BTreeMap::from([(None, NonZero::<usize>::MAX)]);
    let (mut applied, ended) = execute(run, graph, limits, claim, false, pending(), async |step| deploying.perform(step).await).await;
    let unrecovered = if ended.is_some() { deploying.recover(&mut applied).await } else { Vec::new() };
    let routed = deploying.recover_containers(&applied).await;
    let unfinished = applied.failed.keys().chain(applied.withheld.keys()).cloned().collect::<BTreeSet<_>>();
    let settled = unrecovered.is_empty() && routed.is_empty() && plan.awaiting_restore.is_empty();
    let concluded = deploying.conclude(&unfinished, &covered, settled).await;
    let mut outcome = deploying.report(applied, ended.filter(|_| !unfinished.is_empty())).await;
    outcome.failures.extend(unrecovered.into_iter().chain(routed).chain(concluded.err()));
    outcome.withheld.extend(plan.awaiting_restore.clone());
    Ok(outcome)
}

pub(crate) async fn execute(
    run: &Run,
    graph: Graph<Address, Value>,
    limits: BTreeMap<Option<String>, NonZero<usize>>,
    claim: &Claim,
    settles: bool,
    lost: impl Future<Output = DeploymentError>,
    perform: impl AsyncFn(&mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError>,
) -> (Execution<Address, DeploymentError>, Option<DeploymentError>) {
    let (stop, abandoned) = (CancellationToken::new(), CancellationToken::new());
    let events = |address: &Address, event: Event<'_, Address, DeploymentError>| {
        reported(run, address, &event);
        if matches!(event, Event::Failed(failure) if failure.is_superseded()) {
            stop.cancel();
        }
    };
    let executing = execution::Run { limit: run.parallel, limits, stop: stop.clone(), records: Some(claim), release: claim.begun(), events: Some(&events), settles };
    let mut applying = Box::pin(graph.execute(&executing, async |step, _| {
        step.bounded(claim.admit()).await??;
        tokio::select! {
            performed = Box::pin(perform(step)) => performed,
            () = abandoned.cancelled() => step.bounded(pending()).await?,
        }
    }));
    let ended = tokio::select! {
        biased;
        () = stop.cancelled() => None,
        failure = lost => Some(failure),
        cancel = run.interrupted() => Some(run.ended(cancel)),
        applied = &mut applying => return (applied, None),
    };
    stop.cancel();
    let hurrying = async {
        tokio::select! {
            () = sleep(<Stop>::GRACE) => (),
            () = run.signalled() => (),
        }
        abandoned.cancel();
        pending().await
    };
    let applied = tokio::select! {
        applied = applying => applied,
        applied = hurrying => applied,
    };
    (applied, ended)
}

pub(crate) fn completed((Execution { completed, failed, .. }, ended): (Execution<Address, DeploymentError>, Option<DeploymentError>)) -> Result<BTreeMap<Address, Outputs>, DeploymentError> {
    ended.map_or(Ok(()), Err)?;
    DeploymentError::all(failed.into_iter().map(|(address, error)| error.at(address))).map(|()| completed)
}

fn reported(run: &Run, address: &Address, event: &Event<'_, Address, DeploymentError>) {
    let phase = match event {
        Event::Started { request, resumed } => Phase::Started { request: *request, resumed: *resumed },
        Event::Waiting { needs, retry_in } => Phase::Waiting { needs: needs.iter().copied().cloned().collect(), retry_in: *retry_in },
        Event::Submitted { object } => Phase::Submitted { object: object.map(str::to_owned) },
        Event::Completed => Phase::Completed,
        Event::Failed(failure) => Phase::Failed { failure: Failure::new(failure, None, None) },
        Event::Withheld { needs } => Phase::Withheld { needs: (*needs).clone() },
    };
    run.progressed(requests::Progress::Change { address: address.clone(), phase });
}

// --- [CHANGES]

impl Deploying<'_> {
    fn hosted(&self) -> BTreeMap<&Name, &HostedEndpoint> { self.databases.iter().filter_map(|(&name, cell)| Some((name, cell.get()?))).collect() }

    async fn perform(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let address = &step.change.address;
        self.deployment.refusals.get(address).map_or(Ok(()), |reason| Err(DeploymentError::Reported(reason.clone())))?;
        let performed = match address.segments() {
            [Segment::Route(host)] => return Box::pin(self.announce(host, step)).await,
            [Segment::App(_), Segment::Process(_)] => return Box::pin(self.run_process(&ProcessReference::try_from(address)?, step)).await,
            [Segment::App(name), Segment::Release] => return Box::pin(self.release_app(name, step)).await,
            [Segment::Container(name)]
                if self.routes_container(address) || self.placement.resources.containers.iter().any(|container| container.id.name() == name && crate::values::deferred(container.env.values())) =>
            {
                return step.bounded(Box::pin(self.bound_container(address))).await?;
            }
            [container @ Segment::Container(_), Segment::Ingress] => return Box::pin(self.publish_container(&container.clone().into(), step)).await,
            [Segment::Machine(name), Segment::Ingress, Segment::Release] => return Box::pin(self.leave_gateway(name, step)).await,
            [Segment::Machine(name), Segment::Release] => return Box::pin(self.finish_containers(name, step)).await,
            [Segment::Machine(name), Segment::Runtime] => return step.bounded(Box::pin(self.prepare(name, step))).await?,
            [Segment::Disk(name), Segment::Filesystem] => return Box::pin(self.mount_disk(name, step)).await,
            [Segment::Machine(name), Segment::Services] => step.bounded(Box::pin(self.serve(name, step))).await?,
            [Segment::Volume(name)] => step.bounded(Box::pin(self.volume(name, step.request.id))).await?,
            [Segment::Daemon(name)] if self.placement.resources.daemons.iter().any(|daemon| daemon.id.name() == name && crate::values::daemon_deferred(daemon)) => {
                return step.bounded(Box::pin(self.bound_daemon(address))).await?;
            }
            [Segment::Machine(name), Segment::Daemons] => step.bounded(Box::pin(self.supervise(name, step))).await?,
            [Segment::Machine(name), Segment::Artifacts] => step.bounded(Box::pin(self.discard(name))).await?,
            [Segment::Machine(name), Segment::Ingress] => step.bounded(Box::pin(self.open_gateway(name))).await?,
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => step.bounded(self.connect_tunnel(address, step)).await?,
            [Segment::Instance(_)] => step.bounded(self.database(address, step)).await?,
            [Segment::Instance(_), Segment::Release] => step.bounded(Box::pin(self.release_shares(address))).await?,
            [Segment::App(name), Segment::Artifacts] => step.bounded(self.acquire(name)).await?,
            [Segment::App(name), Segment::Ingress] => step.bounded(Box::pin(self.route_app(name))).await?,
            [Segment::Network(_), ..] => return self.supply(step).await,
            _ if step.change.part_of.is_none() && step.change.recorded => return self.supply(step).await,
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    fn owns(&self, machine: &Name, unit: &str) -> bool { self.is_whole() && self.waiting.is_empty() || self.workloads.values().flatten().any(|(on, name)| *on == machine && name == unit) }

    async fn supply(&self, step: &mut Step<'_, Address, DeploymentError>) -> Result<Outputs, DeploymentError> {
        let gateway = match step.change.address.segments() {
            [Segment::Machine(name), Segment::Forwarding] if self.topology.gateways().any(|(gateway, _)| gateway == name) => Some(self.host(name)?),
            _ => None,
        };
        let login = OptionFuture::from(gateway.map(|host| self.login(host, step))).await.transpose()?;
        let suppliers = Suppliers { ingress: self.named.public_ingress(&self.placement.routes), ..self.operator.suppliers(&self.connections, self.claim, self.state) };
        Box::pin(suppliers.perform(step, login)).await
    }

    async fn recover(&self, execution: &mut Execution<Address, DeploymentError>) -> Vec<DeploymentError> {
        let within = Some(Duration::from(Ready::within()));
        let recovering = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?))).map(async |(name, runtime)| {
            let recovered = runtime.docker(within).recover_replacements(&self.operator.project, |unit| self.owns(name, unit)).await;
            recovered.map_err(|errors| DeploymentError::from(errors).at(Segment::Machine(name.clone())))
        });
        let unrecovered = join_all(recovering).await.into_iter().filter_map(Result::err).collect();
        let state = self.claim.state();
        let is_interrupted = |held: &AppRelease<'_>| execution.withheld.contains_key(&held.address) || execution.failed.get(&held.address).is_some_and(DeploymentError::is_unfinished);
        let is_reached = |held: &AppRelease<'_>| {
            let runs = self.placement.processes.iter().filter(|run| held.concerns(&Address::from(&run.process)));
            runs.flat_map(|run| run.on.keys()).all(|on| self.hosts.get(on.name()).is_some_and(|host| host.runtime.initialized()))
        };
        let interrupted = self.apps.values().filter(|held| held.app.is_some() && is_interrupted(held) && is_reached(held));
        let releasing = interrupted.filter_map(|held| {
            let concerns = |address: &&Address| **address != held.address && held.concerns(address);
            let needs = execution.withheld.keys().chain(execution.failed.keys()).filter(concerns).cloned().collect::<BTreeSet<_>>();
            let is_waiting = needs.is_empty() && self.expiry(&state, |address| held.concerns(address)).is_ok_and(|remaining| remaining.is_some());
            (!is_waiting).then_some(async move { (held.address.clone(), self.settle_app(held, needs, within).await) })
        });
        for (address, settled) in join_all(releasing).await {
            drop((execution.withheld.remove(&address), execution.failed.remove(&address)));
            match settled {
                Ok(outputs) => drop(execution.completed.insert(address, outputs)),
                Err(error) => drop(execution.failed.insert(address, error)),
            }
        }
        unrecovered
    }

    async fn recover_containers(&self, execution: &Execution<Address, DeploymentError>) -> Vec<DeploymentError> {
        let within = Some(Duration::from(Ready::within()));
        let interrupted = execution
            .failed
            .keys()
            .chain(execution.withheld.keys())
            .filter_map(|address| match address.segments() {
                [container @ Segment::Container(_), Segment::Ingress] => Some(Address::from(container.clone())),
                [Segment::Container(_)] if self.routes_container(address) => Some(address.clone()),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        let restoring = interrupted.iter().map(async |owner| Box::pin(self.restore_container(owner, within)).await.map_err(|error| error.at(owner.clone())));
        join_all(restoring).await.into_iter().filter_map(Result::err).collect()
    }

    async fn conclude(&self, unfinished: &BTreeSet<Address>, covered: &BTreeSet<Address>, settled: bool) -> Result<(), DeploymentError> {
        if unfinished.is_empty() && self.is_complete() {
            let settling = self.hosts.values().filter_map(|host| Some(self.settle_firewall(host, host.runtime.get()?)));
            let reports = join_all(settling).await;
            DeploymentError::all(reports.into_iter().filter_map(Result::err))?;
        }
        let within = Some(Duration::from(Ready::within()));
        let listing = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?))).map(async |(name, runtime)| {
            match runtime.docker(within).project_containers(&self.operator.project).await {
                Ok(listed) => Either::Left((name, listed)),
                Err(error) => Either::Right(DeploymentError::from(error).at(Segment::Machine(name.clone()))),
            }
        });
        let (listed, unanswered): (Vec<_>, Vec<_>) = join_all(listing).await.into_iter().partition_map(|answer| answer);
        let running = listed
            .iter()
            .map(|(machine, containers)| {
                let current = ssh::current(&self.operator.project, containers).filter_map(|(name, held)| Some((name, held.id.as_deref()?)));
                (*machine, current.collect::<BTreeMap<_, _>>())
            })
            .collect::<BTreeMap<_, _>>();
        let held = self.workloads.iter().filter(|(address, _)| self.claim.writes(address) && !unfinished.contains(*address)).filter_map(|(address, units)| {
            let ids = units.iter().map(|(on, unit)| Some((*on, [(unit, *running.get(*on)?.get(unit.as_str())?)]))).collect::<Option<Vec<_>>>()?;
            Some(serde_json::to_value(grouped::<_, _, BTreeMap<_, _>>(ids)).map(|ids| (address, ids)))
        });
        let held = held.collect::<Result<Vec<_>, serde_json::Error>>()?;
        let is_released = !covered.is_empty()
            && match self.release.publication {
                Some(_) => unfinished.is_empty() && settled && unanswered.is_empty(),
                None => unfinished.is_empty() || self.deployment.reviewed.is_none() && !self.apps.is_empty() && unfinished.iter().all(|address| !matches!(address.root(), Segment::App(_))),
            };
        let engines = self.hosts.iter().map(|(&name, host)| (name, host.runtime.get().map(|runtime| (runtime.docker(within), &runtime.daemon.platform)))).collect();
        let (recorded, builds) = (self.claim.state(), &self.deployment.artifacts.builds);
        let needed = OptionFuture::from(is_released.then(|| Box::pin(needed(&recorded, builds, &engines, self.bound)))).await.transpose()?;
        let concluding = self.claim.update(|state| {
            for (address, containers) in held {
                let outcome = state.records.get_mut(address).and_then(Record::outputs_mut);
                drop(outcome.map(|outputs| outputs.values.insert(CONTAINERS.to_owned(), containers)));
            }
            if unfinished.is_empty() && self.is_complete() {
                state.forget(|address| self.includes_placed(address) || !self.claim.writes(address));
                let is_left = |address: &Address| self.claim.writes(address) && self.inventory.undeclared.iter().any(|(left, stays)| *stays == Stays::Read && left.contains(address));
                state.records.retain(|address, record| !is_left(address) || !record.left.is_empty() || address.kind() == Kind::Order);
                let departed = state.hosts.keys().filter(|name| is_left(&machine_address(name, None))).cloned().collect::<Vec<_>>();
                departed.iter().for_each(|name| state.forget_machine(name));
                state.declared = Some(Box::new(state.declaration(self.named)));
            }
            if unfinished.is_empty() {
                if self.deployment.scope.writes(&Segment::Backup) {
                    crate::continuity::lost_machine::completed(state)?;
                }
                state.prune(|address| covers(covered, address) && self.claim.writes(address));
            }
            if let Some(needed) = &needed {
                state.begin_release(&self.release, covered)?;
                state.commit_release(covered)?;
                state.forget_releases(needed, |address| self.claim.writes(address));
            }
            Ok::<_, DeploymentError>(())
        });
        DeploymentError::all(unanswered.into_iter().chain(concluding.await.err()))
    }

    async fn report(&self, Execution { completed, failed, withheld }: Execution<Address, DeploymentError>, ended: Option<DeploymentError>) -> Outcome {
        let state = self.claim.state();
        let finished = self.apps.iter().filter(|(_, held)| completed.contains_key(&held.address)).collect::<Vec<_>>();
        let launched = join_all(finished.iter().map(async |(_, held)| core::mem::take(&mut *held.launched.lock().await))).await;
        let mut launched = grouped::<_, _, Vec<_>>(launched.into_iter().flatten().map(|(on, launch)| (on, [launch])));
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let started = host.target.instances.iter().filter(|instance| completed.contains_key(&instance.address().child(Segment::Runtime)));
            let instances = started.filter_map(|instance| Some((instance.name(), state.services.instances.get(instance.name())?)));
            let services = instances.flat_map(|(instance, held)| {
                held.ports.iter().map(move |(&port, published)| PublishedService { instance: instance.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied { host: host.runtime.get()?.connection.host().to_owned(), services: services.collect(), processes: launched.remove(name).unwrap_or_default() };
            Some((name.clone(), applied))
        });
        let machines = machines.collect();
        let standing = |recorded: &Snapshot, held: &AppRelease<'_>| recorded.record(&held.address).and_then(Record::basis);
        let (declared, removed) = finished.into_iter().partition::<Vec<_>, _>(|(_, held)| held.app.is_some());
        let released = declared.into_iter().filter(|(_, held)| standing(&state, held) != standing(self.state, held)).map(|(name, _)| name.clone()).collect();
        let removed = removed.into_iter().map(|(name, _)| name.clone()).collect();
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
    graph: &Graph<Address, Value>,
    promotion: Option<Promotion>,
    covered: &BTreeSet<Address>,
    claim: &Claim,
) -> Result<DeploymentIdentity, DeploymentError> {
    let Assignment { planner: Planner { operator, named, review, .. }, placement, contents, .. } = &deployment.assignment;
    let (document, artifacts) = (operator.document, &deployment.artifacts);
    let (source, restores, publication) = promotion.map_or_default(|promotion| (promotion.source, promotion.restores, promotion.publication));
    let images = artifacts.images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect::<BTreeMap<_, _>>();
    let schemas = artifacts.schemas.digests().collect::<Vec<_>>();
    let reviewed = review.saved().map(crate::plan::Executable::review_basis).transpose()?;
    let beginning = claim.update(|state| {
        let services = placement.resources.instances.iter().map(|instance| {
            let location = instance.placed.engine().zip(instance.placed.machine()).and_then(|(engine, on)| Some((engine, on, crate::containers::pinned(&service_image(instance, state)?).reference)));
            (instance.name(), instance.placed.major, location, planning.inventory.managed.get(instance.name()).map(|change| &change.configuration))
        });
        let services = serde_json::to_value(services.collect::<Vec<_>>())?;
        let mut environment_settings = without_apps(named, |_| true);
        environment_settings.secrets.state = None;
        let declared = (&document.schema, &document.backend, &document.hosted, &document.network, &document.telemetry, environment_settings);
        let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app));
        let beside = beside.filter_map(|app| {
            let held = Contents::read(state.record(&Address::from(Segment::App(app.clone())).child(Segment::Release))?.standing.as_ref()?).ok()?;
            Some((app, (held.identity, held.credentials)))
        });
        let identities = beside.chain(contents.iter().map(|(app, held)| (app, (held.identity, held.credentials.clone())))).collect::<BTreeMap<_, _>>();
        if deployment.scope.writes(&environment()) && review.recovery().is_none() {
            state.keep_key(&deployment.key);
            let mut preparing = state.declaration(named);
            if !planning.is_whole() {
                let prior = state.declared.as_deref();
                preparing.containers = prior.map_or_default(|held| held.containers.clone());
                preparing.daemons = prior.map_or_default(|held| held.daemons.clone());
            }
            for machine in &mut preparing.machines {
                if let Some(old) = state.declared.as_ref().and_then(|prior| prior.machines.iter().find(|old| old.id == machine.id)) {
                    machine.upkeep.firewall |= old.upkeep.firewall;
                    if machine.upkeep.sysctls.is_empty() {
                        machine.upkeep.sysctls.clone_from(&old.upkeep.sysctls);
                    }
                }
            }
            state.declared = Some(Box::new(preparing));
        }
        let stated = (declared, services, &placement.ingress, &schemas, &images);
        let standalone = deployment.assignment.specifications.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_) | Segment::Daemon(_)])).collect::<BTreeMap<_, _>>();
        let fingerprint = state.fingerprint(&(stated, identities, standalone, artifacts.builds.repository.map(ToString::to_string)))?;
        let held = match deployment.reviewed {
            Some(revision) => state.release(revision),
            None => state.resumed(covered).filter(|held| held.reviewed.is_none() || graph.changes().next().is_none() && matches!(state.progress(held.revision), Progress::Applied(_))).filter(|held| {
                held.fingerprint == fingerprint
                    && source.is_none_or(|source| held.source == Some(source))
                    && restores.is_none_or(|restores| held.restores == Some(restores))
                    && publication.is_none_or(|publication| held.publication == Some(publication))
            }),
        };
        let identity = held.cloned().unwrap_or_else(|| DeploymentIdentity {
            revision: deployment.reviewed.unwrap_or_else(|| Revision::new(operator.host.started)),
            fingerprint,
            source,
            restores,
            reviewed,
            publication,
        });
        for (address, record) in state.records.iter_mut().filter(|(address, _)| covers(covered, address) && claim.writes(address)) {
            let [Segment::App(app), Segment::Release] = address.segments() else { continue };
            if !is_resumed(record, contents.get(app))? && !is_switched(record)? {
                record.reject(format!("release {} replaced it", identity.revision));
            }
        }
        if !covered.is_empty() && (restores.is_some() || graph.changes().next().is_some()) {
            state.begin_release(&identity, covered)?;
            restores.into_iter().for_each(|_| state.rollback_hold = Some(identity.revision.id));
        }
        state.guard(&Protections::stated(document, Some(named)), |address| deployment.scope.writes(address));
        let is_taken = |address: &Address| deployment.scope.writes(address) && !deployment.refusals.contains_key(address);
        if let Some(recovered) = &artifacts.recovered {
            for (name, instance) in &recovered.services.instances {
                if is_taken(&instance.address(name)) && !state.services.instances.contains_key(name) {
                    state.services.instances.insert(name.clone(), instance.clone());
                    if let Some((point, data)) = recovered.service_volume(name)
                        && is_taken(&point.replica.owner)
                    {
                        state.volumes.0.entry(point.clone()).or_insert_with(|| data.clone());
                    }
                }
            }
            state.archive_owners.extend(recovered.archive_owners.iter().filter(|(owner, _)| is_taken(owner)).map(|(owner, original)| (owner.clone(), original.clone())));
        }
        state.services = core::mem::take(&mut state.services).place(service_engines(placement).filter(|(instance, _)| is_taken(&instance.address()))).0;
        claim.begin(identity.revision.id, review.saved().and(identity.reviewed.as_ref()).map(|review| review.fingerprint));
        Ok(identity)
    });
    beginning.await
}
