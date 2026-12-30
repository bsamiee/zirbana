use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{OptionFuture, join_all};
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, Segment};
use zirbana::{errors::grouped, names::Name, project::Document};
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::{self, Execution, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::hosts::Host;
use self::releases::{AppRelease, refused_starts};
use crate::DeploymentError;
use crate::application::copies::open_jobs;
use crate::application::runtime::Launch;
use crate::changes::execution::{Executed, Executor};
use crate::changes::{Protections, change, operation_timeout};
use crate::containers::volumes::versions;
use crate::continuity::{previews, recoverability, recovery, replacement, restoration};
use crate::definition::disclosure::Kept;
use crate::grants::Grants;
use crate::host::progress::{self, Phase};
use crate::host::{Attempt, Run, boxed};
use crate::images::keep_servers;
use crate::machines::connections::Connections;
use crate::machines::{self, configuration, fencing};
use crate::network::certificates::{Enrollment, deactivate};
use crate::operator::Operator;
use crate::plan::graph::{Assignment, Planning, Readiness};
use crate::plan::inventory::{Inventory, Stays};
use crate::plan::notes::Note;
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::resources::{service_engines, service_image};
use crate::plan::values::MachineAddresses;
use crate::plan::{Deployment, Executable, Intended, Opening, Planned, Planner, Proposal, Review};
use crate::releases::machines::resizes;
use crate::releases::rollback::needed;
use crate::releases::rollouts::{self, OpenRollout};
use crate::releases::steps::Steps;
use crate::releases::{Applied, MachineApplied, Outcome, Promotion, PublishedService, Unfinished};
use crate::services::external::ExternalRequest;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::services::postgres::queues::moves;
use crate::state::release::{Contents, RefusedStart, Release, without_apps};
use crate::state::work::workloads::Containers;
use crate::state::work::{self, Infrastructure, Resource, Work};
use crate::state::{Basis, Claim, DeploymentIdentity, Progress, Snapshot, covered, covers, environment_address, sealed};

// --- [MODULES] -------------------------------------------------------------------------

mod builders;
mod files;
mod grants;
mod hosts;
mod members;
mod meshes;
mod platform;
mod releases;
mod routers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(derive_more::Deref)]
struct Deploying<'run> {
    run: &'run Run,
    #[deref]
    planning: Planning<'run>,
    deployment: &'run Deployment<'run>,
    host: &'run crate::host::Host,
    release: DeploymentIdentity,
    claim: &'run Claim,
    connections: Connections<'run>,
    workloads: BTreeMap<Address, Vec<(&'run Name, String)>>,
    hosts: &'run BTreeMap<&'run Name, Host<'run>>,
    apps: BTreeMap<Name, AppRelease<'run>>,
    leaving: Mutex<BTreeSet<Address>>,
    grants: Grants,
    notes: Mutex<BTreeMap<Uuid, Vec<Note>>>,
    fronts: tokio::sync::Mutex<()>,
    exchange: tokio::sync::Mutex<Arc<MessageExchange>>,
}

impl Deploying<'_> {
    async fn read_exchange(&self) -> MessageExchange {
        MessageExchange::read(&self.operator, self.run, &self.placement.resources.instances, (&self.claim.state(), self.claim.into()), |_| true).await.placed(&self.placement)
    }

    async fn exchange(&self, instances: impl IntoIterator<Item = &Name>) -> Arc<MessageExchange> {
        let mut exchange = self.exchange.lock().await;
        let reading = instances.into_iter().any(|instance| exchange.is_unread(instance)).then(|| self.read_exchange());
        OptionFuture::from(reading).await.into_iter().for_each(|read| *exchange = Arc::new(read));
        Arc::clone(&exchange)
    }

    async fn place_queue(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let is_moved = moves::converge(&self.operator, self.run, self.claim, step).await?;
        let mut exchange = self.exchange.lock().await;
        let read = OptionFuture::from(is_moved.then(|| self.read_exchange())).await;
        read.into_iter().for_each(|read| *exchange = Arc::new(read));
        Ok(Outputs::default())
    }

    fn owns(&self, machine: &Name, unit: &str) -> bool {
        let owns_all = self.is_whole() && self.waiting.is_empty() && self.deployment.refusals.is_empty();
        owns_all || self.workloads.values().flatten().any(|(on, name)| *on == machine && name == unit)
    }

    // --- [CHANGES]

    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let address = &step.change.address;
        self.deployment.refusals.of(address).map_or(Ok(()), |(class, reason)| Err(DeploymentError::reported(class, reason)))?;
        if step.change.recorded && step.change.work.queue(&step.change.address).is_some() {
            return boxed(|| self.place_queue(step)).await;
        }
        let performed = match address.segments() {
            [Segment::Route(host)] => return boxed(|| self.announce(host, step)).await,
            [Segment::App(_), Segment::Process(_)] if step.change.part_of.is_none() => {
                let process = ProcessReference::try_from(address)?;
                return boxed(|| self.run_task(&process, step)).await;
            }
            [Segment::App(name), Segment::Release] => return boxed(|| self.release_app(name, step)).await,
            [Segment::Container(name)]
                if self.routes_container(address) || self.placement.resources.containers.iter().any(|container| container.id.name() == name && self.values().container(container).is_deferred()) =>
            {
                return step.bounded(boxed(|| self.bound_container(address, step))).await?;
            }
            [container @ Segment::Container(_), Segment::Ingress] => {
                let owner = Address::from(container.clone());
                return boxed(|| self.publish_container(&owner, step)).await;
            }
            [Segment::Machine(name), Segment::Ingress, Segment::Release] => return boxed(|| self.leave_gateway(name, step)).await,
            [Segment::Machine(name), Segment::Release] => return boxed(|| self.finish_containers(name, step)).await,
            [Segment::Machine(name), Segment::Runtime] => return step.bounded(boxed(|| self.prepare(name, step))).await?,
            [Segment::Disk(name), Segment::Filesystem] => return boxed(|| self.mount_disk(name, step)).await,
            [Segment::SharedFilesystem(_), Segment::Machine(_), ..] | [Segment::SharedFilesystem(_), Segment::Release] => return boxed(|| self.change_files(self.named, step)).await,
            [Segment::SharedFilesystem(_)] if [Some(&step.change.work), self.claim.state().work(address)].into_iter().flatten().any(|work| matches!(work, Work::Export(_))) =>
                return boxed(|| self.change_files(self.named, step)).await,
            [Segment::Machine(name), Segment::Services] => step.bounded(boxed(|| self.serve(name, step))).await?,
            [Segment::Backup] => step.bounded(boxed(|| self.copy_data(step))).await?,
            [Segment::App(_), Segment::Database(_)] if step.change.work.is_reconciled_endpoint() => step.bounded(boxed(|| self.settle_endpoint(address))).await?,
            [Segment::App(_), Segment::Database(_)] if matches!(step.change.work, Work::Endpoint(_)) => Ok(()),
            [Segment::Volume(_), Segment::Machine(on)] => step.bounded(boxed(|| self.mount_volume(on, step))).await?,
            [Segment::Volume(name)] => step.bounded(boxed(|| self.volume(name, step.request.id))).await?,
            [Segment::Daemon(name)] if self.placement.resources.daemons.iter().any(|daemon| daemon.id.name() == name && self.values().is_bound(daemon)) => {
                return step.bounded(boxed(|| self.bound_daemon(address, step))).await?;
            }
            [Segment::Machine(name), Segment::Daemons] => step.bounded(boxed(|| self.supervise(name, step))).await?,
            [Segment::Machine(name), Segment::Artifacts] => step.bounded(boxed(|| self.discard(name))).await?,
            [Segment::Machine(name), Segment::Ingress] => step.bounded(boxed(|| self.open_gateway(name))).await?,
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => step.bounded(boxed(|| self.connect_tunnel(address, step))).await?,
            [Segment::Instance(_)] => boxed(|| self.database(address, step)).await,
            [Segment::Instance(_), Segment::Runtime] if self.replicates(address) => step.bounded(boxed(|| self.replicate(address, step))).await?,
            [Segment::Instance(_), Segment::Release] => match (boxed(|| self.release_shares(address, step)).await, self.placement.instance(address)) {
                (Ok(()), Some(instance)) => step.bounded(boxed(|| moves::discard_former(&self.operator, self.run, self.claim, instance.name()))).await?,
                (released, _) => released,
            },
            [Segment::App(name), Segment::Artifacts] => step.unless_drained(boxed(|| self.acquire(name))).await?,
            [Segment::Ingress, Segment::Certificate] if step.change.action == Action::Remove => return deactivate(&self.claim.state(), step).await,
            [Segment::Ingress, Segment::Certificate] => {
                let enrollment = self.enrollment();
                return boxed(|| enrollment.register(step)).await;
            }
            [Segment::Route(subject), Segment::Certificate] if step.change.action == Action::Remove => step.bounded(boxed(|| self.withdraw_certificate(subject))).await?,
            [.., Segment::Certificate] if step.change.action == Action::Remove => Ok(()),
            [.., Segment::Certificate] => return boxed(|| self.certify(step)).await,
            [Segment::Machine(name), Segment::Mesh(mesh)] => return boxed(|| self.change_membership((name, *mesh), step)).await,
            [Segment::Mesh(mesh)] => return boxed(|| self.connect_mesh(*mesh, step)).await,
            [Segment::Mesh(mesh), Segment::Release] => step.bounded(boxed(|| self.leave_ranges(*mesh, step))).await?,
            [Segment::Network(_), Segment::Ingress, Segment::Release] => return boxed(|| self.topology.converge(None, step, self.state)).await,
            [Segment::Network(_), ..] => return boxed(|| self.order_supplied(step)).await,
            _ if step.change.part_of.is_none() && step.change.recorded => return boxed(|| self.order_supplied(step)).await,
            _ if step.change.recorded
                && let Some(on) = step.change.part_of.as_ref().and_then(|whole| self.apart_from_writer(whole)) =>
                Err(crate::errors::refused(address, format!("changes on the machine of its writer, and this run is for {on} alone. Run `apply` for it"))),
            _ => Ok(()),
        };
        performed.map(|()| Outputs::default())
    }

    async fn settle_endpoint(&self, address: &Address) -> Result<(), DeploymentError> {
        let Some(plan) = self.deployment.artifacts.endpoints.get(address).filter(|plan| !plan.is_empty()) else { return Ok(()) };
        let values = self.values();
        let bound = ExternalRequest::declared(values.view()).find(|bound| bound.address == *address).ok_or_else(|| crate::errors::refused(address, "is no longer declared"))?;
        let addresses = MachineAddresses { environment: self.named, grants: &self.grants, inventory: self.inventory, machines: &self.machines };
        let docker = self.operator.docker(None, self.state).await?;
        bound.apply(self.run, values, &addresses, (&docker, &self.operator.project.namespace), plan).await
    }

    fn enrollment(&self) -> Enrollment<'_> { Enrollment::new(&self.operator, self.named, &self.placement.routes, self.claim) }

    async fn certify(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let entity = self.connectivity_with(&self.claim.state(), |_| None).end_entities().remove(&step.change.address);
        self.enrollment().issue(entity, step).await
    }

    async fn order_supplied(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let gateway = match step.change.address.segments() {
            [Segment::Machine(name), Segment::Forwarding] if self.topology.forwards(name) => Some(self.host(name)?),
            _ => None,
        };
        let login = OptionFuture::from(gateway.map(|host| self.login(host, step))).await.transpose()?;
        let connectivity = self.connectivity_with(self.state, |_| None);
        let ingress = self.named.public_ingress(&self.placement.routes);
        let steps = Steps { run: self.run, connections: &self.connections, claim: self.claim, state: self.state, ingress, connectivity: Some(&connectivity), .. };
        boxed(|| steps.perform(step, login.as_ref(), None)).await?.ok_or_else(|| crate::errors::refused(&step.change.address, "names nothing a supplier holds"))
    }

    // --- [RECOVERY]

    async fn recover(&self) -> Vec<DeploymentError> {
        let recovering = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?))).map(async |(name, runtime)| {
            let recovered = runtime.recovery.recover_replacements(&self.operator.project, |unit| self.owns(name, unit)).await;
            recovered.map_err(|errors| DeploymentError::from(errors).at(Segment::Machine(name.clone())))
        });
        join_all(recovering).await.into_iter().filter_map(Result::err).collect()
    }

    async fn recover_containers(&self, execution: &Execution<Infrastructure, DeploymentError>) -> Vec<DeploymentError> {
        let interrupted = execution.unfinished.iter().filter_map(|(address, unfinished)| match (address.segments(), unfinished) {
            (_, execution::Unfinished::Pending(_)) => None,
            ([container @ Segment::Container(_), Segment::Ingress], _) => Some(Address::from(container.clone())),
            ([Segment::Container(_)], _) if self.routes_container(address) => Some(address.clone()),
            _ => None,
        });
        let interrupted = interrupted.collect::<BTreeSet<_>>();
        let restoring = interrupted.iter().map(async |owner| Box::pin(self.restore_container(owner)).await.map_err(|error| error.at(owner.clone())));
        join_all(restoring).await.into_iter().filter_map(Result::err).collect()
    }

    // --- [RESULTS]

    async fn conclude(&self, (unfinished, mut refused): (&BTreeSet<Address>, BTreeMap<Address, RefusedStart>), covered: &BTreeSet<Address>, settled: bool) -> Result<(), DeploymentError> {
        let complete = settled && unfinished.is_empty() && self.is_complete();
        let ready = self.hosts.iter().filter_map(|(&name, host)| Some((name, host, host.runtime.get()?)));
        if complete {
            self.settle_paths().await?;
            let state = self.claim.current().await?;
            let connectivity = &self.connectivity_with(&state, |_| None);
            self.settle_connections(connectivity).await?;
            let settling = ready.clone().map(async |(_, host, _)| configuration::settle_firewall(self.claim, connectivity, host.machine, host.reported()?).await);
            let settled = join_all(settling).await.into_iter().chain([self.settle_copies(&state).await, self.end_poolers().await]);
            DeploymentError::all(settled.filter_map(Result::err))?;
            let left = ready.clone().filter(|_| self.state.releases.applied().is_none());
            let ending = left.map(async |(_, host, _)| fencing::end_unrecorded(&self.operator, self.claim, host.machine, operation_timeout(&(&host.machine.id).into())).await);
            DeploymentError::all(join_all(ending).await.into_iter().filter_map(Result::err))?;
        }
        let listing = ready.map(async |(name, _, runtime)| {
            let containers = runtime.recovery.project_containers(&self.operator.project).await;
            containers.map(|listed| (name, listed)).map_err(|error| DeploymentError::from(error).at(Segment::Machine(name.clone())))
        });
        let (listed, unanswered): (Vec<_>, Vec<_>) = join_all(listing).await.into_iter().partition_result();
        let running = listed
            .iter()
            .map(|(machine, containers)| {
                let current = machines::hosts::current(&self.operator.project, containers).filter_map(|(name, held)| Some((name, held.id.as_deref()?)));
                (*machine, current.collect::<BTreeMap<_, _>>())
            })
            .collect::<BTreeMap<_, _>>();
        let placed = self.workloads.iter().filter(|(address, _)| self.claim.writes(address) && !unfinished.contains(*address)).filter_map(|(address, units)| {
            let ids = units.iter().map(|(on, unit)| {
                let id = *running.get(*on)?.get(unit.as_str())?;
                Some((ComputeTarget::Machine(self.hosts.get(*on)?.machine.id.clone()), [(unit.clone(), id.to_owned())]))
            });
            Some((address, Containers(grouped(ids.collect::<Option<Vec<_>>>()?))))
        });
        let placed = placed.collect::<Vec<_>>();
        let is_interrupted = self.deployment.reviewed.is_some() && !self.deployment.refusals.is_empty() && self.state.releases.pending().is_some();
        let is_through = |left: &[&Address]| {
            let is_done = match self.release.publication {
                Some(_) => left.is_empty() && settled && unanswered.is_empty(),
                None => left.is_empty() || self.deployment.reviewed.is_none() && !self.apps.is_empty() && left.iter().all(|address| !matches!(address.root(), Segment::App(_))),
            };
            !covered.is_empty() && !is_interrupted && is_done
        };
        let rolling = self.rollouts(&self.claim.state()).into_keys().collect::<BTreeSet<_>>();
        let is_released = is_through(&unfinished.iter().collect::<Vec<_>>());
        let is_rolling = !is_released && !rolling.is_empty() && is_through(&unfinished.iter().filter(|address| !covers(&rolling, address)).collect::<Vec<_>>());
        let retaining = is_released.then(async || {
            let engines = self.hosts.iter().map(|(&name, host)| (name, host.runtime.get().map(|runtime| (runtime.recovery.clone(), &runtime.daemon.platform)))).collect();
            let state = self.claim.state();
            let jobs = Box::pin(open_jobs(self.run, &self.operator, (&state, self.claim.into()))).await;
            (Box::pin(needed((&state, &jobs), &self.deployment.artifacts.builds, &engines, self.bound)).await, state.without_jobs(&jobs))
        });
        let retained = OptionFuture::from(retaining).await;
        let is_decided = self.review.restates() && !matches!(self.review, Review::Repair(_));
        let waiting = if is_decided { self.waiting_releases() } else { BTreeMap::new() };
        let is_open = |address: &Address| self.readiness(address) != Readiness::Ready || unfinished.iter().any(|left| address.contains(left));
        let is_left = |address: &Address| !complete && (!self.review.restates() || is_open(address));
        let recorded = self.claim.state();
        let has_moved = |server: &Address| !is_left(server) && !replacement::users(&recorded, &self.placement, server).iter().any(is_left);
        let (left, unended) = restoration::leave(self.run, &self.operator, &recorded, has_moved).await;
        let concluding = self.claim.update(|state| {
            for (address, containers) in placed {
                if let Some(record) = state.records.get_mut(address)
                    && let Some(outputs) = record.current.as_ref().and_then(|request| holding(&request.work, containers))
                    && let Some(recorded) = record.outputs_mut()
                {
                    recorded.values = outputs;
                }
            }
            restoration::finish(state, &left);
            recovery::activated(state, is_left);
            if complete {
                state.forget(|address| self.includes_placed(address) || !self.claim.writes(address));
                let is_left = |address: &Address| self.claim.writes(address) && self.inventory.undeclared.iter().any(|(left, stays)| *stays == Stays::Read && left.contains(address));
                state.records.retain(|address, record| !is_left(address) || !record.abandoned.is_empty() || address.kind() == Kind::Order);
                let departed = state.hosts.keys().filter(|machine| is_left(&Address::from(*machine))).cloned().collect::<Vec<_>>();
                departed.iter().for_each(|machine| state.forget_machine(machine.name()));
                state.leave_store(self.named)?;
                state.declared = Some(Box::new(state.declaration(self.named)));
            }
            let running = state.waiting.keys().filter_map(|app| Some((app.clone(), Contents::work(state.work(&app.child(Segment::Release))?)?.identity))).collect::<BTreeMap<_, _>>();
            state.waiting.retain(|app, release| {
                let identity = Contents::work(&release.request.work).map(|contents| contents.identity);
                let attempted = app.root().try_as_app_ref().filter(|_| !self.missing.contains_key(app)).and_then(|name| Some(self.apps.get(name)?.declared?.1.identity));
                let former = release.refused.take().filter(|_| !is_decided || attempted.is_none());
                release.refused = refused.remove(app).filter(|_| attempted == identity).or(former);
                let is_open = self.missing.contains_key(app) || unfinished.iter().any(|address| app.contains(address)) || self.deployment.refusals.of(app).is_some();
                let is_superseded = attempted.is_some() && attempted != identity;
                let is_over = running.get(app) == identity.as_ref() || is_decided && (is_superseded || !is_open);
                !(is_over && covers(covered, app) && self.claim.writes(app))
            });
            state.waiting.extend(waiting.into_iter().filter(|(app, _)| self.claim.writes(app)));
            if unfinished.is_empty() {
                state.prune(|address| covers(covered, address) && self.claim.writes(address) && self.deployment.refusals.of(address).is_none());
            }
            if let Some((needed, without)) = &retained {
                state.releases.begin(&self.release, covered)?;
                state.commit_release(covered)?;
                state.forget_releases(needed, |address| self.claim.writes(address));
                state.settle_jobs(without, |app| self.claim.writes(app));
            }
            if is_rolling && self.review.opens_release(state) {
                state.releases.begin(&self.release, covered)?;
                state.releases.await_rollouts(covered);
            }
            Ok::<_, DeploymentError>(())
        });
        let concluded = async {
            concluding.await?;
            OptionFuture::from(complete.then(|| self.claim.advance_trust())).await.unwrap_or(Ok(()))
        };
        let concluded = concluded.await;
        let sweeping = (complete && concluded.is_ok()).then(async || versions::sweep(&self.operator, &self.claim.state()).await);
        OptionFuture::from(sweeping).await.unwrap_or_default();
        DeploymentError::all(unanswered.into_iter().chain(unended).chain(concluded.err()))
    }

    fn rollouts(&self, state: &Snapshot) -> BTreeMap<Address, OpenRollout> {
        let own = state.rollouts().filter(|(_, request, _)| request.release == Some(self.release.revision.id));
        own.map(|(app, request, stage)| (Address::from(&app), OpenRollout::new(request, stage))).collect()
    }

    fn report(self, Execution { completed, unfinished }: Execution<Infrastructure, DeploymentError>, ended: Option<DeploymentError>) -> Outcome {
        let (before, state) = (self.planning.state, self.claim.state());
        let is_waiting = |unfinished: &execution::Unfinished<Address, DeploymentError>| matches!(unfinished, execution::Unfinished::Pending(error) if error.is_awaited());
        let rolling = self.rollouts(&state).into_iter().filter(|(app, _)| unfinished.get(&app.child(Segment::Release)).is_some_and(is_waiting)).collect::<BTreeMap<_, _>>();
        let unobserved = |address: &Address| {
            let open = state.record(address)?.open().filter(|open| !open.orders.is_answered())?;
            Some(ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Unfinished(Pending::Unobserved) })
        };
        let unfinished = unfinished.into_iter().filter(|(address, _)| !covers(rolling.keys(), address)).map(|(address, unfinished)| {
            let ordered = matches!(&unfinished, execution::Unfinished::Withheld(needs) if needs.is_empty()).then(|| unobserved(&address)).flatten();
            (address, ordered.map_or(unfinished, |error| execution::Unfinished::Failed(error.into())))
        });
        let unfinished = unfinished.collect();
        let finished = self.apps.into_iter().filter(|(_, release)| completed.contains_key(&release.address));
        let changes = finished.map(|(name, AppRelease { declared, address, .. })| {
            let standing = |recorded: &Snapshot| recorded.record(&address).and_then(Record::basis);
            let copies = |recorded: &Snapshot| Id::try_from(name.clone()).map_or_default(|app| launches(recorded, &app).into_iter().map(|launch| launch.id).collect::<BTreeSet<_>>());
            let is_changed = || state.record(&address).and_then(|record| record.current.as_ref()).is_some_and(|request| request.action.is_change()) || copies(&state) != copies(before);
            match declared {
                Some(_) => (standing(&state) != standing(before) && is_changed()).then_some(Either::Left(name)),
                None => Some(Either::Right(name)),
            }
        });
        let (released, removed): (BTreeSet<_>, _) = changes.flatten().partition_map(core::convert::identity);
        let started = released.iter().filter_map(|name| Id::try_from(name.clone()).ok()).flat_map(|app| launches(&state, &app));
        let mut launched = grouped::<_, _, Vec<_>>(started.filter_map(|launch| Some((launch.target.as_ref()?.try_as_machine_ref()?.name().clone(), [launch]))));
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let started = host.target.instances.iter().filter(|instance| completed.contains_key(&instance.address().child(Segment::Runtime)));
            let servers = started.filter_map(|instance| Some((instance.hosting, state.services.member(instance.name(), Some(name)).ok()?)));
            let services = servers.flat_map(|(engine, server)| {
                let published = engine.ports().iter().filter_map(move |port| Some((*port, server.member.ports.get(port)?)));
                published.map(move |(port, published)| PublishedService { instance: server.name.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied { host: host.runtime.get()?.connection.host().to_owned(), services: services.collect(), processes: launched.remove(name).unwrap_or_default() };
            Some((name.clone(), applied))
        });
        let machines = machines.collect();
        let mut outcome = Outcome { release: Some(self.release), released, removed, machines, notes: self.notes.into_inner().into_values().flatten().collect(), ..Outcome::of(unfinished, ended) };
        outcome.unfinished.extend(rolling.into_iter().map(|(app, rollout)| (app.child(Segment::Release), Unfinished::Rolling(Box::new(rollout)))));
        outcome
    }
}

// --- [PROPOSALS]

impl<'project> Proposal<'project> {
    pub async fn apply(self, run: &Run) -> Result<Applied, DeploymentError> {
        let (plan, deployment, promotion) = boxed(|| self.admitted(run, None, Ok)).await?;
        boxed(|| apply(run, plan, deployment, promotion)).await
    }

    pub(crate) async fn apply_resolved(self, run: &Run, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
        let (plan, deployment, promotion) = boxed(|| self.admitted(run, promotion, Plan::resolved)).await?;
        boxed(|| apply(run, plan, deployment, promotion)).await
    }

    pub(crate) async fn repair(self, run: &Run, basis: Fingerprint) -> Result<Applied, DeploymentError> {
        let expected = Promotion { source: None, restores: None, expected: Some(basis), .. };
        let (plan, deployment, promotion) = boxed(|| self.admitted(run, Some(expected), Ok)).await?;
        boxed(|| apply(run, plan, deployment, promotion)).await
    }

    pub(crate) async fn apply_claimed(self, run: &Run, claim: &Claim) -> Result<Applied, DeploymentError> {
        let (plan, deployment) = self.ready()?;
        let plan = match deployment.assignment.review {
            Review::Machine(_) | Review::Recovery(_) => plan,
            _ => plan.resolved()?,
        };
        boxed(|| apply_claimed(run, plan, deployment, claim)).await
    }

    async fn admitted(
        self,
        run: &Run,
        promotion: Option<Promotion>,
        accept: fn(Plan) -> Result<Plan, DeploymentError>,
    ) -> Result<(Plan, Box<Deployment<'project>>, Option<Promotion>), DeploymentError> {
        let (proposal, promotion) = match self.state {
            Planned::Opening(opening) => {
                let promotion = boxed(|| admit_operators(run, &self.plan, &opening, promotion)).await?;
                let Planner { operator: Operator { document, host, .. }, named, apps, restored, intended, review, .. } = opening.planner;
                (boxed(|| review.proposal(run, document, named.id.name(), (apps, restored, intended), host)).await?, promotion)
            }
            Planned::Ready(_) | Planned::Blocked => (self, promotion),
        };
        let (plan, deployment) = proposal.ready()?;
        let plan = accept(plan)?;
        let pools = boxed(|| builders::joining(&plan, &deployment)).await?;
        if pools.is_empty() {
            return Ok((plan, deployment, promotion));
        }

        let Planner { operator, named, apps, restored, intended, review, .. } = deployment.assignment.planner;
        let planning = async {
            permit_deployment(&operator.state().await?, named.id.name(), promotion)?;
            builders::order(run, &operator, named, &pools).await?;
            let current = operator.state().await?.fingerprint()?;
            let promotion = promotion.map(|promotion| Promotion { expected: promotion.expected.and(Some(current)), ..promotion });
            let proposal = boxed(|| review.proposal(run, operator.document, named.id.name(), (apps, restored, intended), operator.host)).await?;
            let (plan, deployment) = proposal.ready()?;
            Ok::<_, DeploymentError>((accept(plan)?, deployment, promotion))
        };
        let planned = Box::pin(planning).await;
        boxed(|| builders::kept(run, &operator, named, pools, planned)).await
    }

    fn ready(self) -> Result<(Plan, Box<Deployment<'project>>), DeploymentError> {
        match self.state {
            Planned::Ready(deployment) => Ok((self.plan, deployment)),
            Planned::Opening(_) | Planned::Blocked => Err(PartialPlan(Box::new(self.plan)).into()),
        }
    }
}

impl Executable {
    pub async fn apply(&self, run: &Run, document: &Document, host: &crate::host::Host) -> Result<Applied, DeploymentError> {
        let intended = boxed(|| Intended::read(run, document, &self.environment, host)).await?;
        let observed = boxed(|| Proposal::planned(run, &intended, &self.apps, host, Review::Execute(self))).await?;
        boxed(|| observed.apply_resolved(run, None)).await
    }

    pub(crate) async fn resume(&self, run: &Run, document: &Document, host: &crate::host::Host, restored: &BTreeMap<Name, Release>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
        let observed = boxed(|| Proposal::restoring(run, document, &self.environment, host, restored, &self.apps, Review::Execute(self))).await?;
        boxed(|| observed.apply_resolved(run, promotion)).await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCESS]

fn permit_deployment(state: &Snapshot, target: &Name, promotion: Option<Promotion>) -> Result<(), DeploymentError> {
    let expected = promotion.and_then(|promotion| promotion.expected);
    let current = expected.map(|_| state.fingerprint()).transpose()?;
    (current == expected).ok_or_else(|| StateFailure::Changed { partition: target.to_string(), address: environment_address().to_string() })?;
    promotion.filter(Promotion::delivers).map_or(Ok(()), |_| crate::releases::rollback::permitted(state, target))
}

fn permit_attempt(state: &Snapshot, attempt: Option<&Attempt>) -> Result<(), DeploymentError> {
    let lost = || attempt.into_iter().flat_map(|attempt| &attempt.lost).copied();
    let returned = lost().flat_map(|release| state.returned(release)).collect::<BTreeMap<_, _>>().into_iter().map(|(app, reason)| {
        let reason = format!("went back to the former version while this run had no worker: {reason}. Run `apply` to release it again");
        crate::errors::refused(&Address::from(&app).child(Segment::Release), reason)
    });
    let replaced = lost().filter(|release| state.releases.is_replaced(*release));
    let replaced = replaced.map(|release| StateFailure::conflict(&format_args!("release {release}"), "gave way to a newer one while this run had no worker").into());
    DeploymentError::all(returned.chain(replaced))
}

pub(crate) async fn admit_operators(run: &Run, plan: &Plan, opening: &Opening<'_>, promotion: Option<Promotion>) -> Result<Option<Promotion>, DeploymentError> {
    let Opening { planner: Planner { operator, named, review, .. }, ingress, state: planned } = opening;
    let topology = operator.topology(named, *ingress);
    let networks = plan.inventory().into_iter().flat_map(Inventory::excluded_operators);
    let excluded = networks.map(|name| Address::from(Segment::Network(name.clone())).child(Segment::Ingress)).collect::<BTreeSet<_>>();
    let saved = review.saved();
    let basis = match saved {
        Some(saved) => saved.opening(&excluded, planned)?,
        None => Basis::of(planned, Scope::write(&excluded).reading([environment_address()]).reading(planned.moving.values()))?,
    };
    let admitting = operator.reviewed(run, basis.scope.clone(), format!("apply {}", named.id.name()), async |inspection| {
        let state = inspection.state();
        basis.require(&state, named.id.name())?;
        permit_deployment(&state, named.id.name(), promotion)?;
        let parts = topology.parts.iter().filter(|(address, _)| excluded.contains(*address));
        let graph = Graph::new(parts.map(|(address, part)| change(&state, address.clone(), Action::Update, Work::Network(part.work.clone()))), &state.records)?;
        let claim = inspection.accept().await?;
        if let Some(saved) = saved {
            claim.begin(saved.revision.id, Some(saved.review_basis()?.fingerprint));
        }
        let admitting = Executor { run, claim, .. }.execute(graph, async |step| Box::pin(topology.converge(None, step, &state)).await);
        admitting.await.completed()?;
        Ok(claim.state().fingerprint()?)
    });
    let current = admitting.await?;
    Ok(promotion.map(|promotion| Promotion { expected: promotion.expected.and(Some(current)), ..promotion }))
}

// --- [APPLICATION]

pub(crate) async fn apply(run: &Run, mut plan: Plan, deployment: Box<Deployment<'_>>, promotion: Option<Promotion>) -> Result<Applied, DeploymentError> {
    let Planner { operator, named, apps, .. } = &deployment.assignment.planner;
    let target = named.id.name();
    let command = format_args!("apply {target}{}", apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
    let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: target.clone() })?;
    let (pools, serving) = (deployment.artifacts.builds.awaited_pools(&graph).into_keys().collect(), resizes::serving(&graph));
    let applying = boxed(|| {
        operator.reviewed(run, deployment.basis.scope.clone(), command, async |review| {
            let state = review.state();
            deployment.basis.require(&state, target)?;
            permit_deployment(&state, target, promotion)?;
            permit_attempt(&state, run.attempt())?;
            let graph = resizes::keeping(graph, &state, &serving)?;
            let claim = review.accept().await?;
            boxed(|| deploy(run, &deployment, &plan, graph, promotion, claim)).await
        })
    });
    let outcome = match boxed(|| builders::building(run, &deployment, pools, applying)).await {
        (Ok(outcome), returned) => Outcome { failures: outcome.failures.into_iter().chain(returned.err()).collect(), ..outcome },
        (Err(failure), Ok(())) => return Err(failure),
        (Err(failure), Err(unreturned)) => return Err(failure.cleanup(unreturned)),
    };
    let outcome = boxed(|| rollouts::follow(run, operator, outcome)).await;
    boxed(|| rollouts::end_removed(run, operator, &outcome)).await;
    let outcome = boxed(|| resizes::follow(run, &deployment.assignment, &serving, outcome)).await;
    OptionFuture::from(outcome.is_complete().then(|| recoverability::follow(run, operator.document, named, operator.host))).await;
    let kept = run.bounded(async || keep_servers(operator, &deployment.assignment.placement.resources.instances).await).await;
    let outcome = Outcome { failures: outcome.failures.into_iter().chain(kept.err()).collect(), ..outcome };
    Ok(Applied { plan, outcome })
}

pub(crate) async fn apply_claimed(run: &Run, mut plan: Plan, deployment: Box<Deployment<'_>>, claim: &Claim) -> Result<Applied, DeploymentError> {
    let name = deployment.assignment.planner.named.id.name();
    let graph = plan.graph.take().map(|Kept(graph)| graph).ok_or_else(|| DeploymentError::Unplanned { name: name.clone() })?;
    claim.require_current().await?;
    let state = claim.state();
    deployment.basis.require(&state, name)?;
    let refused = deployment.assignment.review.machine().map(|cut| cut.machine).filter(|machine| resizes::is_refused(&state, machine)).map(Address::from);
    let graph = resizes::keeping(graph, &state, &refused.into_iter().collect())?;
    let outcome = boxed(|| deploy(run, &deployment, &plan, graph, None, claim)).await?;
    Ok(Applied { plan, outcome })
}

async fn deploy(run: &Run, deployment: &Deployment<'_>, plan: &Plan, graph: Graph<Infrastructure>, promotion: Option<Promotion>, claim: &Claim) -> Result<Outcome, DeploymentError> {
    let assignment = &deployment.assignment;
    let Assignment { planner: Planner { operator, named, apps, .. }, placement, contents, .. } = assignment;
    let inventory = plan.inventory().ok_or_else(|| DeploymentError::Unplanned { name: named.id.name().clone() })?;
    if named.preview && assignment.review.restates() {
        previews::await_copy(operator.document, assignment.review.original(), &inventory.copies, claim).await?;
    }
    let state = claim.state();
    let fingerprint = fingerprint(deployment, inventory, &state)?;
    let changing = graph
        .iter()
        .any(|change| change.action.is_change() || change.action == Action::Check && change.recorded && (change.basis.is_none() || state.record(&change.address).and_then(Record::open).is_some()));
    let is_open = |(app, record): (Id<{ Kind::App }>, &Record<Infrastructure>)| {
        record.open().is_some() && deployment.refusals.of(&Address::from(&app)).is_none() && !assignment.planner.left_alone.contains(&Address::from(&app))
    };
    let resumes_repair = matches!(assignment.planner.review, Review::Repair(_)) && state.apps().any(is_open);
    let standing = match deployment.reviewed.map(|revision| state.releases.progress(revision)) {
        Some(Progress::Applied(committed)) if graph.changes().next().is_none() && !resumes_repair => Some(&committed.release),
        Some(Progress::Unstarted) if promotion.is_none() && !changing && !state.is_stopped() && state.releases.unsettled(&deployment.basis.scope).is_none() =>
            state.releases.resumed(&covered(apps)).filter(|held| held.fingerprint == fingerprint),
        _ => None,
    };
    let delivery = !named.preview && promotion.as_ref().is_some_and(Promotion::delivers);
    if let Some(held) = standing.filter(|_| !assignment.grants.is_used()) {
        if claim.writes(&environment_address()) && state.releases.whole() == Some(held) {
            Box::pin(crate::releases::runs::retain_deployment(run, operator, claim, held.revision.id, delivery)).await?;
        }
        return Ok(Outcome { release: Some(held.clone()), ..Outcome::default() });
    }
    let planning = Planning::new(assignment, inventory, &state, &deployment.refusals);
    for (address, needs) in &plan.awaiting_restore {
        run.progressed(progress::Progress::Change { address: address.clone(), phase: Phase::Withheld { needs: needs.clone() } });
    }
    let pausing = assignment.review.machine().is_none().then(|| Box::pin(replacement::pause(run, operator, claim, &planning.waiting)));
    OptionFuture::from(pausing).await.transpose()?;
    let hosts = named.machines.iter().map(|machine| (machine.id.name(), Host::new(machine, deployment, &planning))).collect::<BTreeMap<_, _>>();
    let covered = match assignment.planner.review {
        Review::Rotation(workloads, _) => workloads.clone(),
        Review::Machine(..) | Review::Recovery(_) => apps.iter().map(Address::from).collect(),
        _ if !plan.awaiting_restore.is_empty() => planning
            .deployed()
            .map(|app| Address::from(&app.id))
            .filter(|owner| !matches!(planning.readiness(owner), Readiness::AwaitingRestore(_)))
            .chain(planning.undeclared().into_iter().map(|name| Segment::App(name).into()))
            .collect(),
        _ => covered(apps),
    };
    let lending = assignment.grants.declaration(operator, &planning.connectivity, claim.scope().clone());
    let grants = Box::pin(assignment.grants.begin(claim, &lending)).await?;
    let mut stranded = lending.stranded(&claim.state().grants).into_iter().filter(|(object, _)| assignment.review.restates() && deployment.refusals.of(object).is_none());
    stranded.next().map_or(Ok(()), |(object, users)| {
        Err(DeploymentError::Stale { environment: operator.name(), reason: format!("{object} came into use by {}, and this plan leaves out its public route", users.iter().format(" and ")) })
    })?;
    graph
        .changes()
        .filter(|change| planning.readiness(&change.address) == Readiness::Ready)
        .filter_map(|change| Some((Address::from(change.address.root().clone()), change.work.imports()?)))
        .try_for_each(|(program, imports)| grants.require_receipts(&program, imports, &operator.name()))?;
    let release = begin(run, deployment, (fingerprint, changing), promotion, &covered, claim).await?;
    if covered.contains(&environment_address()) {
        Box::pin(crate::releases::runs::retain_deployment(run, operator, claim, release.revision.id, delivery)).await?;
    }
    let begun = claim.state();
    let deployed = planning.deployed().chain(planning.fetched(placement)).filter_map(|app| Some((app.id.name().clone(), Some((app, contents.get(app.id.name())?)))));
    let releases = deployed.chain(planning.undeclared().into_iter().map(|name| (name, None)));
    let releases = releases.map(|(name, declared)| (name.clone(), AppRelease::new(name, declared, placement, |on| planning.prepares(&on.into()), &begun, (&graph, claim.begun()))));
    let releases = releases.collect::<BTreeMap<_, _>>();
    let workloads = graph
        .iter()
        .filter_map(|change| {
            let units = if change.address.kind() == Kind::Process { Vec::new() } else { planning.placed(&change.address) };
            (!units.is_empty()).then(|| (change.address.clone(), units))
        })
        .collect();
    let deploying = Deploying {
        run,
        planning,
        deployment,
        host: operator.host,
        release,
        claim,
        connections: operator.connections(named),
        workloads,
        hosts: &hosts,
        apps: releases,
        leaving: Mutex::default(),
        grants,
        notes: Mutex::default(),
        fronts: tokio::sync::Mutex::default(),
        exchange: tokio::sync::Mutex::new(Arc::clone(&inventory.exchange)),
    };
    let engines = || hosts.values().filter_map(|host| Some(host.runtime.get()?.docker.clone())).collect::<Vec<_>>();
    let admitted = assignment.review.machine().map(|cut| cut.machine);
    let executor = Executor { run, claim, machines: &named.machines, admitted, limits: BTreeMap::from([(None, NonZero::<usize>::MAX)]), engines: &engines, .. };
    let Executed { execution: applied, ended } = boxed(|| executor.execute(graph, async |step| boxed(|| deploying.perform(step)).await)).await;
    let unrecovered = OptionFuture::from(ended.as_ref().map(|_| deploying.recover())).await.unwrap_or_default();
    let routed = deploying.recover_containers(&applied).await;
    let unfinished = applied.unfinished.keys().cloned().collect::<BTreeSet<_>>();
    let restored = OptionFuture::from(ended.is_none().then(|| Box::pin(deploying.restore_files(&unfinished)))).await.unwrap_or_default();
    let settled = unrecovered.is_empty() && routed.is_empty() && plan.awaiting_restore.is_empty();
    let concluded = deploying.conclude((&unfinished, refused_starts(&applied)), &covered, settled).await;
    let granting = deploying.settle_grants((ended.is_some(), settled && unfinished.is_empty() && deploying.is_complete())).await;
    let importing = deploying.withheld();
    let mut outcome = deploying.report(applied, ended.filter(|_| !unfinished.is_empty()));
    outcome.failures.extend(unrecovered.into_iter().chain(routed).chain(restored).chain(concluded.err()).chain(granting));
    outcome.unfinished.extend(plan.awaiting_restore.clone().into_iter().chain(importing).map(|(address, needs)| (address, Unfinished::Withheld(needs))));
    Ok(outcome)
}

pub(super) fn launches(state: &Snapshot, app: &Id<{ Kind::App }>) -> Vec<Launch> {
    let images = state.versions(app).1.stable;
    let own = state.replicas.iter().filter_map(|(process, replicas)| Some((ProcessReference::try_from(process).ok().filter(|process| process.app == *app)?, replicas)));
    let copies = own.flat_map(|(process, replicas)| replicas.serving().map(move |(name, member)| (process.clone(), name, member)));
    let launched = copies.filter_map(|(reference, name, member)| {
        let (port, published) = member.ports.iter().next().map(|(port, published)| (*port, *published)).unzip();
        Some(Launch {
            reference,
            target: Some(member.on.clone()),
            replica: member.copies.number(),
            copies: NonZero::new(member.copies.count())?,
            id: member.container(name).to_owned(),
            release: Some(member.release),
            port,
            image: images?.images.get(&member.on)?.clone(),
            endpoint: published.map(|published: NonZero<u16>| (Ipv4Addr::LOCALHOST, published.get()).into()),
        })
    });
    launched.collect()
}

fn holding(work: &Work, containers: Containers) -> Option<work::Outputs> {
    match work {
        Work::Container(_) => Some(work::Outputs::Container(containers)),
        Work::Server(_) => Some(work::Outputs::Server(containers)),
        _ => None,
    }
}

// --- [IDENTITY]

fn fingerprint(deployment: &Deployment<'_>, inventory: &Inventory, state: &Snapshot) -> Result<Fingerprint, serde_json::Error> {
    let Assignment { planner: Planner { operator, named, .. }, placement, contents, works, .. } = &deployment.assignment;
    let (document, artifacts) = (operator.document, &deployment.artifacts);
    let images = artifacts.images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect::<BTreeMap<_, _>>();
    let schemas = artifacts.schemas.digests().collect::<Vec<_>>();
    let services = placement.resources.instances.iter().map(|instance| {
        let image = service_image(instance, state).map(|image| crate::containers::pinned(&image).reference.whole());
        (instance.name(), &instance.hosting, image, inventory.managed.get(instance.name()).map(|change| &change.configuration))
    });
    let mut settings = without_apps(named, |_| true);
    settings.secrets.state = None;
    settings.secrets.exchange = None;
    let declared = (&document.schema, &document.backend, &document.hosted, &document.mesh, &document.telemetry, settings);
    let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app)).unique();
    let beside = beside.filter_map(|app| Some((app, Contents::work(state.work(&Address::from(Segment::App(app.clone())).child(Segment::Release))?)?)));
    let identities = beside.chain(contents).map(|(app, contents)| (app, (contents.identity, &contents.credentials, &contents.imports))).collect::<BTreeMap<_, _>>();
    let stated = (declared, services.collect::<Vec<_>>(), &placement.entrances, schemas, images);
    let standalone = works.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Container(_) | Segment::Daemon(_)])).collect::<BTreeMap<_, _>>();
    sealed(&deployment.key, &(stated, identities, standalone, artifacts.builds.repository.map(ToString::to_string)))
}

async fn begin(
    run: &Run,
    deployment: &Deployment<'_>,
    (fingerprint, changing): (Fingerprint, bool),
    promotion: Option<Promotion>,
    covered: &BTreeSet<Address>,
    claim: &Claim,
) -> Result<DeploymentIdentity, DeploymentError> {
    let Assignment { planner: Planner { operator, named, review, .. }, placement, contents, .. } = &deployment.assignment;
    let (source, restores, publication) = promotion.map_or_default(|promotion| (promotion.source, promotion.restores, promotion.publication));
    let reviewed = review.saved().map(Executable::review_basis).transpose()?;
    let started = Revision::new(operator.host.started);
    let started = run.attempt().map_or(started, |attempt| Revision { id: attempt.release, ..started });
    let beginning = claim.update(|state| {
        if deployment.basis.scope.writes(&environment_address()) && review.restates() {
            state.keep_key(&deployment.key);
            state.leave_store(named)?;
            let mut preparing = state.declaration(named);
            for machine in &mut preparing.machines {
                machine.upkeep.firewall |= configuration::managed(state, machine.id.name()).firewall;
                if machine.upkeep.sysctls.is_empty()
                    && let Some(prior) = state.declared.as_ref().and_then(|held| held.machines.iter().find(|held| held.id == machine.id))
                {
                    machine.upkeep.sysctls.clone_from(&prior.upkeep.sysctls);
                }
            }
            if !deployment.assignment.is_whole() {
                (preparing.containers, preparing.daemons) = state.declared.take().map_or_default(|held| (held.containers, held.daemons));
            }
            state.declared = Some(Box::new(preparing));
        }
        let is_written = |owner: &Address| deployment.basis.scope.writes(owner);
        match deployment.assignment.intended {
            Some(intended) => state.keep(&intended.staying, is_written),
            None => state.yielding.retain(|owner, _| !(is_written(owner) && owner.root().try_as_app_ref().is_some_and(|app| deployment.assignment.returned(app).is_some()))),
        }
        let held = match deployment.reviewed {
            Some(revision) => state.releases.get(revision),
            None => state.releases.resumed(covered).filter(|held| held.reviewed.is_none() || !changing && matches!(state.releases.progress(held.revision), Progress::Applied(_))).filter(|held| {
                held.fingerprint == fingerprint
                    && source.is_none_or(|source| held.source == Some(source))
                    && restores.is_none_or(|restores| held.restores == Some(restores))
                    && publication.is_none_or(|publication| held.publication == Some(publication))
            }),
        };
        let starting = held.is_none() || restores.is_some() || changing;
        let identity = held.cloned().unwrap_or_else(|| DeploymentIdentity { revision: deployment.reviewed.unwrap_or(started), fingerprint, source, restores, reviewed, publication });
        if !covered.is_empty() && starting && review.opens_release(state) {
            state.releases.begin(&identity, covered)?;
            state.rollback_hold = restores.map(|_| identity.revision.id).or(state.rollback_hold);
        }
        state.guard(&Protections::stated(operator.document, Some(named)), |address| deployment.basis.scope.writes(address));
        let is_taken = |address: &Address| deployment.basis.scope.writes(address) && deployment.refusals.of(address).is_none();
        if let Some(recovered) = &deployment.artifacts.recovered {
            let instances = recovered.services.instances.iter().filter(|(name, instance)| is_taken(&instance.address(name)));
            for (name, instance) in instances {
                let Entry::Vacant(entry) = state.services.instances.entry(name.clone()) else { continue };
                entry.insert(instance.clone());
                state.volumes.adopt(recovered.service_volumes(name).filter(|volume| is_taken(&volume.owner())));
            }
            state.archive_owners.extend(recovered.archive_owners.iter().filter(|(owner, _)| is_taken(owner)).map(|(owner, original)| (owner.clone(), original.clone())));
        }
        state.services = core::mem::take(&mut state.services).place(service_engines(placement).filter(|(instance, _)| is_taken(&instance.address()))).0;
        placement.resources.instances.iter().filter(|instance| is_taken(&instance.address())).for_each(|instance| state.services.leave(instance));
        let is_renewed = |(app, contents): (&Name, &Contents)| {
            let app = Address::from(Segment::App(app.clone()));
            !state.waiting.contains_key(&app) && state.work(&app.child(Segment::Release)).and_then(Contents::work).is_some_and(|running| running != contents)
        };
        if !(matches!(review, Review::Repair(_)) && contents.iter().any(is_renewed)) {
            claim.begin(identity.revision.id, review.saved().and(identity.reviewed.as_ref()).map(|review| review.fingerprint));
        }
        Ok(identity)
    });
    beginning.await
}
