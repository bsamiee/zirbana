use core::future::ready;
use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{Arc, nonpoison::Mutex};

use bollard::models::ContainerSummary;
use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::{errors::grouped, names::Name};
use zirbana_firewall::{Change, Policy};
use zirbana_placement::inventory::Evidence;
use zirbana_placement::placement::Placement;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending, StepError};
use zirbana_provisioning::execution::{self, Execution, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};

use self::hosts::{Host, Runtime};
use self::releases::{AppRelease, Course, Release};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::application::{ContainerHost, Platform};
use crate::changes::execution::{Executed, Executor};
use crate::continuity::{recovery, writers};
use crate::errors::refused;
use crate::grants::{Grants, stranded};
use crate::host::progress::{self, Phase};
use crate::host::{Attempt, boxed};
use crate::machines::{self, connections::unreached, hosts::Facts};
use crate::network::connectivity::hosts::{Reported, Reports};
use crate::network::ingress::Entrances;
use crate::notes::Note;
use crate::operator::{Claimed, Operator};
use crate::plan::graph::{Assignment, Planning, Readiness};
use crate::plan::inventory::Stays;
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::values::MachineAddresses;
use crate::plan::{Deployment, Executable, Extent, Opening, Origin, Planned, Proposal, Purpose, Review};
use crate::releases::machines::{is_resize_refused, resized_in_service, without_resizes};
use crate::releases::rollouts::OpenRollout;
use crate::releases::{Applied, MachineApplied, Outcome, PublishedService, Unfinished};
use crate::services::external::ExternalRequest;
use crate::services::postgres::queues::MessageExchange;
use crate::state::release::{Contents, ReleaseVersion, Running};
use crate::state::replicas::Service;
use crate::state::retention::OpenJobs;
use crate::state::work::filesystems::DiskExport;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::workloads::Containers;
use crate::state::work::{self, Infrastructure, Work, observed::Observed};
use crate::state::{Basis, Claim, Identities, Snapshot, covers, environment_address};
use crate::suppliers::Suppliers;

// --- [MODULES] -------------------------------------------------------------------------

mod builders;
mod hosts;
mod releases;
mod servers;

// --- [TYPES] ---------------------------------------------------------------------------

struct Accepted<'project> {
    plan: Plan,
    deployment: Box<Deployment<'project>>,
}

impl Accepted<'_> {
    async fn apply(self) -> Result<Applied, DeploymentError> {
        let Deployment { assignment, graph, basis, .. } = &*self.deployment;
        let (planner, operator, serving) = (&assignment.planner, &assignment.planner.operator, resized_in_service(graph));
        let command = format_args!("apply {}{}", planner.name(), planner.apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
        let applying = boxed(|| {
            operator.reviewed(basis.scope.clone(), command, async |review| {
                let state = review.state();
                let graph = self.admit(&state, &serving)?;
                permit_attempt(&state, operator.run.attempt.as_ref())?;
                let claimed = review.accept().await?;
                boxed(|| self.deploy(graph, claimed.claim)).await
            })
        });
        let outcome = boxed(|| self.deployment.building(applying)).await?;
        let mut outcome = boxed(|| operator.follow_rollouts(outcome)).await;
        let resized = boxed(|| planner.resize_machines(&serving, &mut outcome.unfinished)).await;
        outcome.failures.extend(resized.err().filter(|failure| !failure.is_cancelled()));
        OptionFuture::from(outcome.is_complete().then(|| operator.follow_recoverability())).await;
        let kept = operator.run.bounded(async || operator.keep_server_images(&assignment.placement.resources.instances).await).await;
        outcome.failures.extend(kept.err());
        Ok(Applied { plan: self.plan, outcome })
    }

    fn admit(&self, state: &Snapshot, resizing: &BTreeSet<Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let Deployment { assignment, graph, basis, .. } = &*self.deployment;
        basis.require(state, assignment.name())?;
        assignment.require_reviewed(state)?;
        without_resizes(graph, state, resizing)
    }

    async fn deploy(&self, graph: Graph<Infrastructure>, claim: &Claim) -> Result<Outcome, DeploymentError> {
        let Self { plan, deployment } = self;
        let Assignment { planner, placement, contents, .. } = &deployment.assignment;
        let (claimed, inventory, review) = (Claimed::new(&planner.operator, claim), &*plan.inventory, planner.review);
        let (is_preview, whole) = (planner.environment.preview, environment_address());
        if is_preview && review.restates() {
            claimed.await_copy(review.original, &inventory.copies).await?;
        }
        let state = claim.state();
        let planning = Planning::new(&deployment.assignment, inventory, &state, &deployment.refusals);
        let release = deployment.release(&planning, plan, &graph)?;
        let retaining = async || claimed.retain_deployment(release.revision.id, !is_preview && planner.intended.provenance.delivery().is_some()).await;
        if release.course == Course::Stands {
            let is_whole = claim.writes(&whole) && state.releases.whole() == Some(&*release);
            OptionFuture::from(is_whole.then(|| Box::pin(retaining()))).await.transpose()?;
            return Ok(Outcome { release: Some(release.identity), ..Outcome::default() });
        }

        for (address, needs) in &plan.awaiting_restore {
            claimed.run.progressed(progress::Progress::Change { address: address.clone(), phase: Phase::Withheld { needs: needs.clone() } });
        }
        OptionFuture::from(review.machine().is_none().then(|| Box::pin(claimed.pause_waiting(&planning.waiting)))).await.transpose()?;
        let lending = planning.grants.declaration(&planning.connectivity, claim.scope().clone());
        let grants = Box::pin(planning.grants.begin(claim, &lending)).await?;
        let stranded = stranded(&claim.state().grants, &lending).into_iter().find(|(object, _)| review.restates() && planning.refusals.of(object).is_none());
        stranded.map_or(Ok(()), |(object, users)| {
            let reason = format!("{object} came into use by {}, and this plan leaves out its public route", users.iter().format(" and "));
            Err(DeploymentError::stale(planning.name(), reason))
        })?;
        for change in graph.changes().filter(|change| planning.readiness(&change.address) == Readiness::Ready) {
            grants.require_receipts(&change.address.owner(), change.work.requirements().imports, planning.name())?;
        }
        deployment.begin(claim, &release).await?;
        OptionFuture::from(release.covered.contains(&whole).then(|| Box::pin(retaining()))).await.transpose()?;

        let hosts = planner.environment.machines.iter().map(|machine| (machine.id.name(), Host::new(machine, &planning))).collect::<BTreeMap<_, _>>();
        let deployed = planning.deployed().chain(planning.fetched(placement)).filter_map(|app| Some((app.id.name().clone(), Some((app, contents.get(app.id.name())?)))));
        let apps = deployed.chain(planning.undeclared().into_iter().map(|name| (name, None)));
        let apps = apps.map(|(name, declared)| (name.clone(), AppRelease::new(Segment::App(name).into(), declared, placement, &planning, &graph, claim.begun())));
        let apps = apps.collect();
        let expected = planner.expected(placement).filter(|container| container.owner.kind() != Kind::Process && graph.find(&container.owner).is_some());
        let workloads = grouped(expected.map(|container| (container.owner, [(container.machine.name(), container.name)])));
        let deploying = Deploying {
            planning,
            plan,
            claimed,
            release,
            workloads,
            hosts: &hosts,
            apps,
            leaving: Mutex::default(),
            grants,
            notes: Mutex::default(),
            fronts: tokio::sync::Mutex::default(),
            exchange: tokio::sync::Mutex::new(Arc::clone(&inventory.exchange)),
        };
        Ok(boxed(|| deploying.run(graph)).await)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Conclusion {
    Open,
    Rolling,
    Released,
    Complete,
}

#[derive(derive_more::Deref)]
struct Deploying<'run> {
    #[deref]
    planning: Planning<'run>,
    plan: &'run Plan,
    claimed: Claimed<'run>,
    release: Release,
    workloads: BTreeMap<Address, Vec<(&'run Name, String)>>,
    hosts: &'run BTreeMap<&'run Name, Host<'run>>,
    apps: BTreeMap<Name, AppRelease<'run>>,
    leaving: Mutex<BTreeSet<Address>>,
    grants: Grants,
    notes: Mutex<BTreeMap<Uuid, Vec<Note>>>,
    fronts: tokio::sync::Mutex<()>,
    exchange: tokio::sync::Mutex<Arc<MessageExchange>>,
}

impl<'run> Deploying<'run> {
    fn owns(&self, machine: &Name, unit: &str) -> bool {
        let owns_all = self.is_whole() && self.waiting.is_empty() && self.refusals.is_empty();
        owns_all || self.workloads.values().flatten().any(|(on, name)| *on == machine && name == unit)
    }

    fn rollouts(&self, state: &Snapshot) -> BTreeMap<Address, OpenRollout> {
        let own = state.rollouts().filter(|(_, request, _)| request.release == Some(self.release.revision.id));
        own.map(|(app, request, stage)| (Address::from(&app), OpenRollout::new(request, stage))).collect()
    }

    // --- [EXECUTION]

    async fn run(self, graph: Graph<Infrastructure>) -> Outcome {
        let engines = || self.hosts.values().filter_map(|host| Some(host.runtime.get()?.docker.docker.clone())).collect::<Vec<_>>();
        let (machines, limits) = (&self.claimed.environment.machines, BTreeMap::from([(None, NonZero::<usize>::MAX)]));
        let executor = Executor { claimed: self.claimed.context(), machines, admitted: self.review.machine().map(|cut| cut.machine), limits, engines: &engines, .. };
        let Executed { execution, ended } = boxed(|| executor.execute(graph, async |step| boxed(|| self.perform(step)).await)).await;
        let recovering = ended.as_ref().map(|_| self.at_hosts(async |name, runtime| Ok(runtime.recovery.recover(|unit| self.owns(name, unit)).await?)));
        let (_, mut failures) = OptionFuture::from(recovering).await.unwrap_or_default();
        let interrupted = execution.unfinished.iter().filter(|(_, unfinished)| !is_waiting(unfinished)).map(|(address, _)| address.owner());
        let interrupted = interrupted.filter(|owner| owner.kind() == Kind::Container && self.routes_container(owner)).collect::<BTreeSet<_>>();
        let restoring = interrupted.iter().map(async |owner| Box::pin(self.restore_container(owner)).await.map_err(|error| error.at(owner.clone())));
        failures.extend(join_all(restoring).await.into_iter().filter_map(Result::err));
        let (listed, unanswered) = self.at_hosts(async |_, runtime| Ok(runtime.recovery.summaries().await?)).await;
        failures.extend(unanswered);
        let conclusion = self.conclusion(&execution.unfinished, failures.is_empty() && self.plan.awaiting_restore.is_empty());
        let restoring = ended.is_none().then(|| Box::pin(self.restore_files(&execution)));
        failures.extend(OptionFuture::from(restoring).await.and_then(Result::err));
        failures.extend(Box::pin(self.conclude(&execution, conclusion, &listed)).await.err());
        failures.extend(self.settle_grants(ended.is_none(), conclusion).await.err());
        let external = self.claimed.shared.meshes.lock().await.values().filter_map(|(_, external)| external.clone()).collect::<Vec<_>>();
        let mut outcome = self.report(execution, ended);
        outcome.notes.extend(external);
        outcome.failures.extend(failures);
        outcome
    }

    async fn perform(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, address) = (step.change, &step.change.address);
        self.refusals.of(address).map_or(Ok(()), |refusal| Err(refusal.clone()))?;
        let (owner, is_removed) = (address.owner(), change.action == Action::Remove);
        let (entrances, enrollment) = (Entrances::new(&self.claimed), self.claimed.enrollment());
        let exports = |work: Option<&Work>| work.is_some_and(|work| work.of::<DiskExport>().is_some());
        let work: LocalBoxFuture<'_, Result<(), DeploymentError>> = match StepKind::of(address) {
            Some(StepKind::Artifacts(app)) => return step.unless_drained(boxed(|| self.acquire(app))).await?.map(|()| Outputs::default()),
            Some(StepKind::Release(app)) => return boxed(|| self.release_app(app, step)).await,
            Some(StepKind::Process(..)) if change.part_of.is_none() => return boxed(|| self.run_task(step)).await,
            Some(StepKind::Container(_)) if !is_removed => return step.bounded(boxed(|| self.bound_container(address, step))).await?,
            Some(StepKind::Daemon(_)) if !is_removed => return step.bounded(boxed(|| self.bound_daemon(address, step))).await?,

            Some(StepKind::Publication(Segment::Container(_))) => boxed(|| self.publish_container(&owner, step)),
            Some(StepKind::Proxy(machine)) => boxed(|| self.open_gateway(machine)),
            Some(StepKind::ProxyRelease(machine)) => return boxed(|| self.leave_gateway(machine, step)).await,
            Some(StepKind::Connector(zone)) => boxed(|| entrances.connect(zone, step)),
            Some(StepKind::Route(host)) => return boxed(|| entrances.announce(host, step)).await,

            Some(StepKind::Account) if is_removed => return self.claimed.state().deactivate_account(step).await,
            Some(StepKind::Account) => return boxed(|| enrollment.register(step)).await,
            Some(StepKind::Certificate(subject)) if is_removed => boxed(|| entrances.withdraw_certificate(subject)),
            Some(StepKind::MachineCertificate(_) | StepKind::ServerCertificate(_) | StepKind::MemberCertificate(..)) if is_removed => return Ok(Outputs::default()),
            Some(StepKind::Certificate(_) | StepKind::MachineCertificate(_) | StepKind::ServerCertificate(_) | StepKind::MemberCertificate(..)) => {
                let entity = self.connectivity(&self.claimed.state()).end_entities().remove(address);
                return boxed(|| enrollment.issue(entity, step)).await;
            }

            Some(StepKind::Runtime(machine)) => return step.bounded(boxed(|| self.prepare(machine, step))).await?,
            Some(StepKind::Services(machine)) => boxed(|| self.serve(machine, step)),
            Some(StepKind::Daemons(machine)) => boxed(|| self.supervise(machine, step)),
            Some(StepKind::MachineArtifacts(machine)) => boxed(|| self.discard(machine)),
            Some(StepKind::MachineRelease(machine)) => boxed(|| self.finish_containers(machine)),

            Some(StepKind::Membership(machine, mesh)) => return boxed(|| self.change_membership(machine, *mesh, step)).await,
            Some(StepKind::Mesh(mesh)) => return boxed(|| self.connect_mesh(*mesh, step)).await,
            Some(StepKind::MeshRelease(mesh)) => boxed(|| self.leave_ranges(*mesh, step)),
            Some(StepKind::FirewallRelease(_)) => return boxed(|| self.topology.converge(None, step)).await,

            Some(StepKind::DataCopy) => boxed(|| self.copy_data(step)),
            Some(StepKind::Filesystem(disk)) => return boxed(|| self.mount_disk(disk, step)).await,
            Some(StepKind::Volume(volume)) => boxed(|| self.volume(volume, step.request.id)),
            Some(StepKind::VolumeMount(_, machine)) if is_removed => boxed(async move || self.claimed.unmount_volume(&self.host(machine)?.ready()?.docker, address).await),
            Some(StepKind::VolumeMount(_, machine)) => boxed(async move || self.claimed.mount_volume(&self.host(machine)?.ready()?.docker, address).await),
            Some(StepKind::Mount(..) | StepKind::MountRelease(..) | StepKind::SharedFilesystemRelease(_)) => return boxed(|| self.change_files(self.claimed.environment, step)).await,
            Some(StepKind::SharedFilesystem(_)) if exports(Some(&change.work)) || exports(self.claimed.state().work(address)) =>
                return boxed(|| self.change_files(self.claimed.environment, step)).await,
            Some(StepKind::Server(_)) => boxed(|| self.database(address, step)),
            Some(StepKind::ServerRuntime(_)) if self.replicates(address) => boxed(|| self.replicate(address, step)),
            Some(StepKind::ServerRelease(_)) => boxed(|| self.release_server(address)),
            Some(StepKind::Share(_)) if change.work.is_reconciled_endpoint() => boxed(|| self.settle_endpoint(step)),
            Some(StepKind::Share(_)) if matches!(change.work, Work::Endpoint(_)) => return Ok(Outputs::default()),
            Some(StepKind::Queue(_)) if change.recorded && change.work.queue(address).is_some() => return boxed(|| self.place_queue(step)).await,

            Some(StepKind::Network(_) | StepKind::Subnet(..) | StepKind::Gateway(..) | StepKind::RouteTable(..) | StepKind::Peering(..) | StepKind::Firewall(_)) =>
                return boxed(|| self.order_supplied(step)).await,
            None
            | Some(
                StepKind::Asset(_)
                | StepKind::Attachment(_)
                | StepKind::AttachmentRelease(_)
                | StepKind::Cluster(_)
                | StepKind::ClusterRelease(_)
                | StepKind::Container(_)
                | StepKind::Daemon(_)
                | StepKind::Duty(..)
                | StepKind::Forwarding(_)
                | StepKind::Machine(_)
                | StepKind::Member(..)
                | StepKind::MountTarget(..)
                | StepKind::Process(..)
                | StepKind::Publication(_)
                | StepKind::Queue(_)
                | StepKind::ServerBackup(_)
                | StepKind::ServerRuntime(_)
                | StepKind::Share(_)
                | StepKind::SharedFilesystem(_)
                | StepKind::Tunnel(_)
                | StepKind::Zone(_),
            ) => match &change.part_of {
                _ if !change.recorded => return Ok(Outputs::default()),
                None => return boxed(|| self.order_supplied(step)).await,
                Some(whole) => {
                    let apart = self.apart_from_writer(whole).map(|on| refused(address, format!("changes on the machine of its writer, and this run is for {on} alone. Run `apply` for it")));
                    return apart.map_or_else(|| Ok(Outputs::default()), Err);
                }
            },
        };
        step.bounded(work).await?.map(|()| Outputs::default())
    }

    async fn place_queue(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        if self.claimed.context().move_queue(step).await? {
            *self.exchange.lock().await = Arc::new(self.read_exchange().await);
        }
        Ok(Outputs::default())
    }

    async fn settle_endpoint(&self, step: &Step<'_, Infrastructure>) -> Result<(), DeploymentError> {
        let (address, planned) = (&step.change.address, step.change.observed.as_ref().and_then(Observed::schema));
        let bound = ExternalRequest::declared(&self.claimed.view).find(|bound| bound.address == *address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let addresses = MachineAddresses { environment: self.claimed.environment, grants: &self.grants, inventory: self.inventory };
        bound.resolve(&self.claimed, &addresses)?.apply(&self.claimed.local_docker().await?, self.artifacts.schemas.clone(), self.state, planned).await
    }

    async fn order_supplied(&self, step: &mut Step<'_, Infrastructure>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let state = self.claimed.state();
        let gateway = match StepKind::of(&step.change.address) {
            Some(StepKind::Forwarding(name)) if self.topology.forwards(name) => Some(Box::pin(self.claimed.first_login(self.host(name)?.machine, Identities::of(&state, step))).await?),
            _ => None,
        };
        let connectivity = self.connectivity(self.state);
        let suppliers = Suppliers { claimed: self.claimed, state: self.state, connectivity: Some(&connectivity), .. };
        boxed(|| suppliers.perform(step, gateway.as_ref())).await
    }

    async fn exchange(&self, instances: impl IntoIterator<Item = &Name>) -> Arc<MessageExchange> {
        let mut exchange = self.exchange.lock().await;
        if instances.into_iter().any(|instance| exchange.is_unread(instance)) {
            *exchange = Arc::new(self.read_exchange().await);
        }
        Arc::clone(&exchange)
    }

    async fn read_exchange(&self) -> MessageExchange { MessageExchange::read(&self.claimed, &self.placement.resources.instances, self.claimed.claim.into(), |_| true).await.placed(&self.placement) }

    async fn at_hosts<T>(&self, work: impl AsyncFn(&Name, &Runtime) -> Result<T, DeploymentError>) -> (BTreeMap<&'run Name, T>, Vec<DeploymentError>) {
        let ready = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?)));
        let working = ready.map(async |(name, runtime)| work(name, runtime).await.map(|done| (name, done)).map_err(|error| error.at(Segment::Machine(name.clone()))));
        join_all(working).await.into_iter().partition_result()
    }

    // --- [COMPLETION]

    fn conclusion(&self, unfinished: &BTreeMap<Address, execution::Unfinished<Infrastructure>>, is_settled: bool) -> Conclusion {
        let (reviewed, is_delivered) = (self.review.revision(), self.release.delivery().is_some());
        let is_interrupted = reviewed.is_some() && !self.refusals.is_empty() && self.state.releases.pending().is_some();
        let is_needed = |address: &&Address| is_delivered || reviewed.is_some() || self.apps.is_empty() || address.root().try_as_app_ref().is_some();
        let rollouts = self.rollouts(&self.claimed.state());
        let (rolling, open): (Vec<_>, Vec<_>) = unfinished.keys().filter(is_needed).partition(|address| covers(rollouts.keys(), address));
        match (open.as_slice(), rolling.as_slice()) {
            _ if self.release.covered.is_empty() || is_interrupted || is_delivered && !is_settled => Conclusion::Open,
            ([], []) if is_settled && unfinished.is_empty() && self.is_complete() => Conclusion::Complete,
            ([], []) => Conclusion::Released,
            ([], _) => Conclusion::Rolling,
            _ => Conclusion::Open,
        }
    }

    async fn conclude(&self, execution: &Execution<Infrastructure>, conclusion: Conclusion, listed: &BTreeMap<&Name, Vec<ContainerSummary>>) -> Result<(), DeploymentError> {
        let (claim, environment, unfinished, Release { identity, covered, .. }) = (self.claimed.claim, self.claimed.environment, &execution.unfinished, &self.release);
        let is_complete = conclusion == Conclusion::Complete;
        if is_complete {
            Box::pin(self.close()).await?;
        }

        let recorded = self.claimed.state();
        let is_open = |address: &Address| self.readiness(address) != Readiness::Ready || unfinished.keys().any(|left| address.contains(left));
        let is_left = |address: &Address| !is_complete && (!self.review.restates() || is_open(address));
        let has_moved = |server: &Address| !is_left(server) && !writers::users(&recorded, &self.placement, server).iter().any(is_left);
        let (left, unended) = self.claimed.leave_former_servers(&recorded, has_moved).await;
        let retaining = async || {
            let jobs = Box::pin(self.claimed.open_jobs(&recorded, claim.into())).await;
            (Box::pin(self.needed_releases(&recorded, &jobs)).await, recorded.without_jobs(&jobs))
        };
        let retained = OptionFuture::from((conclusion >= Conclusion::Released).then(|| Box::pin(retaining()))).await;
        let waiting = self.waiting_releases();
        let placed = self.workloads.iter().filter(|(address, _)| claim.writes(address) && !unfinished.contains_key(*address)).filter_map(|(address, units)| {
            let ids = units.iter().map(|(on, unit)| {
                let (_, container) = machines::hosts::current(&self.claimed.project, listed.get(on)?).filter(|(name, _)| name == unit).last()?;
                Some((ComputeTarget::Machine(self.hosts.get(on)?.machine.id.clone()), [(unit.clone(), container.id.clone()?)]))
            });
            let containers = Containers(grouped(ids.collect::<Option<Vec<_>>>()?));
            let values = match recorded.work(address)? {
                Work::Container(_) => work::Outputs::Container(containers),
                Work::Server(_) => work::Outputs::Server(containers),
                _ => return None,
            };
            Some((address, values))
        });

        let concluding = claim.try_update(|state| {
            for (address, values) in placed {
                if let Some(outputs) = state.records.get_mut(address).and_then(Record::outputs_mut) {
                    outputs.values = values;
                }
            }
            recovery::hosted::finish(state, &left);
            recovery::activated(state, is_left);
            if is_complete {
                let has_left = |address: &Address| claim.writes(address) && self.inventory.undeclared.iter().any(|(left, stays)| *stays == Stays::Read && left.contains(address));
                state.forget(|address| address.ancestors().any(|above| self.placement.selection.role(&above).is_some()) || !claim.writes(address));
                state.records.retain(|address, record| !has_left(address) || !record.abandoned.is_empty() || address.kind() == Kind::Order);
                let departed = state.hosts.keys().filter(|machine| has_left(&Address::from(*machine))).cloned().collect::<Vec<_>>();
                departed.iter().for_each(|machine| state.forget_machine(machine.name()));
                state.declare(environment, true)?;
            }
            self.settle_waiting(state, execution, waiting);
            if unfinished.is_empty() {
                state.prune(|address| covers(covered, address) && claim.writes(address) && self.refusals.of(address).is_none());
            }
            match &retained {
                Some((needed, without)) => {
                    state.releases.begin(identity, covered)?;
                    state.commit_release(covered)?;
                    state.forget_releases(needed, |address| claim.writes(address));
                    state.settle_jobs(without, |app| claim.writes(app));
                }
                None if conclusion == Conclusion::Rolling && self.review.opens_release(state) => {
                    state.releases.begin(identity, covered)?;
                    state.releases.await_rollouts(covered);
                }
                None => (),
            }
            Ok::<_, DeploymentError>(())
        });
        let concluded = async {
            concluding.await?;
            if is_complete {
                claim.advance_trust().await?;
                self.claimed.expire_versions(&self.claimed.state(), true).await;
            }
            Ok(())
        };
        DeploymentError::collected([concluded.await, DeploymentError::all(unended)])
    }

    async fn needed_releases(&self, state: &Snapshot, jobs: &OpenJobs) -> BTreeSet<Uuid> {
        let released = state.released().filter_map(|(_, request)| {
            let (contents, Running { images, .. }) = (request.work_of::<Contents>()?, Running::read(request)?);
            let held = images.iter().filter_map(|(target, digest)| Some(Either::Left((target.try_as_machine_ref()?.name(), digest))));
            Some((held.chain(contents.registry_images(images.values()).map(Either::Right)).collect_vec(), request.id))
        });
        let released = released.collect_vec();
        let asking = stream::iter(released.iter().flat_map(|(images, _)| images).unique()).map(async |place| {
            let is_held = match place {
                Either::Left((machine, digest)) => match self.hosts.get(*machine).map(|host| host.runtime.get()) {
                    Some(Some(runtime)) => !matches!(runtime.recovery.image(digest.as_ref(), Some(&runtime.daemon.platform)).await, Ok(None)),
                    Some(None) => true,
                    None => state.hosts.contains_key(*machine),
                },
                Either::Right(reference) => !matches!(self.artifacts.builds.registry.find(reference).await, Ok(None)),
            };
            is_held.then_some(place)
        });
        let held = asking.buffer_unordered(self.claimed.run.parallel.get()).filter_map(ready).collect::<HashSet<_>>().await;
        let imaged = released.iter().filter(|(images, _)| images.iter().any(|place| held.contains(place))).map(|(_, id)| *id);
        imaged.chain(state.retained(jobs).iter().filter(|release| release.runs()).map(|release| release.request.id)).collect()
    }

    async fn close(&self) -> Result<(), DeploymentError> {
        self.claimed.claim.update(Snapshot::settle_paths).await?;
        self.claimed.claim.current().await?;
        let ready = self.hosts.values().filter(|host| host.runtime.initialized());
        let ruled = self.rule_hosts(Change::Set, ready.clone()).await;
        let unsettled = |state: &Snapshot, process: &Address| {
            let (address, connectivity) = (process.operation(), self.connectivity(state));
            let is_ready = |machine: &Name| self.hosts.get(machine).is_some_and(|host| host.runtime.initialized());
            let holds = |machine: &Name, policy: &Policy| state.holds(&address, machine, Change::Set, policy) && !self.changed_rules(machine, policy).contains(&address);
            connectivity.copy_policies(process).into_iter().filter(|(machine, policy)| is_ready(machine.name()) && !holds(machine.name(), policy)).collect()
        };
        let settled = self.claimed.settle_copies(unsettled).await;
        DeploymentError::collected::<(), ()>([ruled, DeploymentError::all(settled), self.end_poolers().await])?;
        let left = ready.filter(|_| self.state.releases.applied().is_none());
        let ending = left.map(async |host| self.claimed.end_unrecorded(host.machine, operation_timeout(&(&host.machine.id).into())).await);
        DeploymentError::settled(ending).await
    }

    fn report(self, Execution { completed, unfinished }: Execution<Infrastructure>, ended: Option<DeploymentError>) -> Outcome {
        let (before, state) = (self.planning.state, self.claimed.state());
        let importing = self.missing.iter().filter(|(owner, _)| self.includes(owner)).map(|(owner, missing)| {
            let needs = missing.iter().map(|(contract, absence)| (contract.clone().into(), absence.wait(contract)));
            (owner.clone(), Unfinished::Withheld(needs.collect()))
        });
        let restoring = self.plan.awaiting_restore.iter().map(|(address, needs)| (address.clone(), Unfinished::Withheld(needs.clone())));

        let rolling = self.rollouts(&state).into_iter().filter(|(app, _)| unfinished.get(&app.child(Segment::Release)).is_some_and(is_waiting)).collect::<BTreeMap<_, _>>();
        let unfinished = unfinished.into_iter().filter(|(address, _)| !covers(rolling.keys(), address)).map(|(address, unfinished)| {
            let is_stopped = matches!(&unfinished, execution::Unfinished::Withheld(needs) if needs.is_empty());
            let unobserved = state.open(&address).filter(|open| is_stopped && open.has_open_order());
            let unobserved = unobserved.map(|open| ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Unfinished(Pending::Unobserved) });
            (address, unobserved.map_or_else(|| unfinished.into(), |error| Unfinished::Failed(error.into())))
        });
        let mut left = unfinished.collect::<BTreeMap<_, _>>();
        left.extend(rolling.into_iter().map(|(app, rollout)| (app.child(Segment::Release), Unfinished::Rolling(Box::new(rollout)))));
        left.extend(importing.chain(restoring));

        let (declared, undeclared): (Vec<_>, Vec<_>) = self.apps.into_iter().filter(|(_, release)| completed.contains_key(&release.address)).partition(|(_, release)| release.declared.is_some());
        let is_changed = |AppRelease { address, owner, .. }: &AppRelease<'_>| {
            let (known, current) = (before.record(address).and_then(Record::basis), state.record(address));
            let copies = |recorded: &Snapshot| {
                let own = recorded.replicas.iter().filter(|(process, _)| owner.contains(process)).flat_map(|(_, replicas)| replicas.serving());
                own.map(|(name, member)| member.container(name).to_owned()).collect::<BTreeSet<_>>()
            };
            let is_requested = || current.and_then(|record| record.current.as_ref()).is_some_and(|request| request.action.is_change());
            current.and_then(Record::basis) != known && (is_requested() || copies(&state) != copies(before))
        };
        let released = declared.into_iter().filter(|(_, release)| is_changed(release)).map(|(name, _)| name).collect::<BTreeSet<_>>();

        let mut serving = state.copy_statuses(|app, service| service == Service::Serving && released.contains(app.name()));
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let started = host.instances.iter().filter(|instance| completed.contains_key(&instance.address().child(Segment::Runtime)));
            let servers = started.filter_map(|instance| Some((instance.hosting, state.services.member(instance.name(), Some(name)).ok()?)));
            let services = servers.flat_map(|(engine, server)| {
                let published = state.services.published(server.name, server.machine).into_iter().filter(move |(port, _)| engine.tls_port() != Some(*port));
                published.map(move |(port, published)| PublishedService { instance: server.name.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied {
                host: host.reported().ok()?.connection.config().host.to_string(),
                services: services.collect(),
                processes: serving.remove(&ComputeTarget::from(host.machine.id.clone())).unwrap_or_default(),
            };
            Some((name.clone(), applied))
        });
        Outcome {
            release: Some(self.release.identity),
            released,
            removed: undeclared.into_iter().map(|(name, _)| name).collect(),
            machines: machines.collect(),
            notes: self.notes.into_inner().into_values().flatten().collect(),
            unfinished: left,
            failures: ended.into_iter().collect(),
        }
    }
}

impl Platform for Deploying<'_> {
    fn operator(&self) -> &Operator<'_> { &self.claimed }
    fn holds(&self, server: &Address) -> bool { self.claimed.claim.writes(server) }
    fn placement(&self) -> &Placement { &self.placement }
    fn evidence(&self, state: &Snapshot) -> Evidence { self.claimed.evidence(self.inventory, state) }
    fn reports(&self) -> Reports<'_> {
        let read = self.hosts.iter().filter_map(|(&name, host)| {
            let server = self.inventory.machines.get(name).and_then(|machine| machine.server.as_ref());
            Some((name, Reported { facts: Some(host.facts()?), server }))
        });
        Reports::from(self.inventory).refreshed(read)
    }

    fn addresses(&self) -> BTreeMap<Id<{ Kind::Machine }>, String> {
        let known = self.hosts.values().filter_map(|host| {
            let reached = host.reported().ok().or_else(|| host.planned.and(host.facts()));
            Some((host.machine.id.clone(), Facts::host(host.machine, reached)?))
        });
        known.collect()
    }

    fn container_host(&self, machine: &Id<{ Kind::Machine }>) -> Result<ContainerHost<'_>, DeploymentError> {
        let ready = self.host(machine.name()).and_then(|host| Ok((host, host.ready()?)));
        let (host, Runtime { docker, daemon, observed, devices, .. }) = ready.map_err(|error| unreached(&machine.clone().into(), error))?;
        Ok(ContainerHost { machine: &host.machine.id, docker, daemon, observed, devices, facts: host.facts() })
    }

    fn is_placed(&self, app: &Id<{ Kind::App }>, release: &ReleaseVersion<'_>) -> bool {
        self.apps.get(app.name()).and_then(|app| app.declared).is_some_and(|(_, contents)| contents == release.contents)
    }

    async fn sources(&self, _: &Snapshot) -> Result<(&Secrets, &Grants), DeploymentError> { Ok((&self.claimed.secrets, &self.grants)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROPOSALS]

impl<'project> Proposal<'project> {
    pub async fn apply(self) -> Result<Applied, DeploymentError> {
        let accepted = boxed(|| self.admitted()).await?;
        boxed(|| accepted.apply()).await
    }

    pub(crate) async fn apply_claimed(self, Claimed { claim, .. }: &Claimed<'_>) -> Result<Applied, DeploymentError> {
        let accepted = self.accepted()?;
        claim.require_current().await?;
        let (state, cut) = (claim.state(), accepted.deployment.assignment.review.machine());
        let refused = cut.map(|cut| cut.machine).filter(|machine| is_resize_refused(&state, machine)).map(Address::from);
        let graph = accepted.admit(&state, &refused.into_iter().collect())?;
        let outcome = boxed(|| accepted.deploy(graph, claim)).await?;
        Ok(Applied { plan: accepted.plan, outcome })
    }

    async fn admitted(self) -> Result<Accepted<'project>, DeploymentError> {
        let proposal = match self.state {
            Planned::Opening(opening) => {
                let review = boxed(|| opening.admit_operators(&self.plan)).await?;
                boxed(|| opening.planner.operator.plan(opening.planner.intended, review)).await?
            }
            Planned::Ready(_) | Planned::Blocked => self,
        };
        let accepted = proposal.accepted()?;
        let pools = boxed(|| accepted.deployment.joining_builders(&accepted.plan)).await?;
        if pools.is_empty() {
            return Ok(accepted);
        }

        let planner = accepted.deployment.assignment.planner;
        let planning = async {
            planner.require_reviewed(&planner.operator.state().await?)?;
            for pool in &pools {
                planner.operator.take_builder(pool).await?.1.finish(Ok(())).await?;
            }
            let review = planner.review.after(&planner.operator.state().await?)?;
            boxed(|| planner.operator.plan(planner.intended, review)).await?.accepted()
        };
        match Box::pin(planning).await {
            Ok(accepted) => Ok(accepted),
            Err(failure) => DeploymentError::cleaned(Err(failure), planner.operator.return_builders(Vec::new(), pools).await),
        }
    }

    fn accepted(self) -> Result<Accepted<'project>, DeploymentError> {
        let Self { plan, state, .. } = self;
        let may_wait = |deployment: &Deployment<'_>| match deployment.assignment.review.extent {
            Extent::Apps(Purpose::Release | Purpose::Save) => plan.provenance.origin == Origin::Definition,
            Extent::Apps(Purpose::Repair(_)) | Extent::Machine(_) | Extent::Recovery(_) => true,
            Extent::Apps(Purpose::Deliver | Purpose::Execute(_) | Purpose::Drift) | Extent::Rotation(..) => false,
        };
        match state {
            Planned::Ready(deployment) if may_wait(&deployment) || !plan.is_partial() => Ok(Accepted { plan, deployment }),
            Planned::Ready(_) | Planned::Opening(_) | Planned::Blocked => Err(PartialPlan(Arc::new(plan)).into()),
        }
    }
}

impl Executable {
    pub async fn apply(&self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let intended = boxed(|| operator.intended(self.request.clone())).await?;
        let proposal = boxed(|| operator.plan(&intended, Review { extent: Extent::Apps(Purpose::Execute(self)), .. })).await?;
        boxed(|| proposal.apply()).await
    }
}

impl<'project> Opening<'project> {
    async fn admit_operators(&self, plan: &Plan) -> Result<Review<'project>, DeploymentError> {
        let Self { planner, state: planned } = self;
        let (operator, saved) = (&planner.operator, planner.review.saved());
        let excluded = plan.inventory.excluded_operators(operator.environment).map(|name| StepKind::Firewall(name).into()).collect::<BTreeSet<Address>>();
        let basis = match saved {
            Some(saved) => saved.opening(&excluded, planned)?,
            None => Basis::of(planned, Scope::write(&excluded).reading([environment_address()]).reading(planned.moving.values()))?,
        };
        let admitting = operator.reviewed(basis.scope.clone(), format!("apply {}", operator.name()), async |review| {
            let state = review.state();
            basis.require(&state, operator.name())?;
            planner.require_reviewed(&state)?;
            let topology = operator.topology(&state);
            let parts = topology.parts.iter().filter(|(address, _)| excluded.contains(*address));
            let graph = Graph::new(parts.map(|(address, part)| state.change(address.clone(), Action::Update, Work::Network(part.clone()))), &state.records)?;
            let claimed = review.accept().await?;
            if let Some(saved) = saved {
                claimed.claim.begin(saved.revision.id, Some(saved.review_basis()?.fingerprint));
            }
            let admitting = Executor { claimed: claimed.context(), .. }.execute(graph, async |step| Box::pin(topology.converge(None, step)).await);
            admitting.await.completed()?;
            Ok(planner.review.after(&claimed.state())?)
        });
        admitting.await
    }
}

// --- [DECISIONS]

impl Review<'_> {
    fn opens_release(self, state: &Snapshot) -> bool { !self.is_repair() || state.releases.pending().is_some() }
    const fn decides_versions(self) -> bool { self.restates() && !self.is_repair() }
}

fn is_waiting(unfinished: &execution::Unfinished<Infrastructure>) -> bool { unfinished.try_as_failed_ref().is_some_and(|failure| failure.awaited().is_some()) }

fn permit_attempt(state: &Snapshot, attempt: Option<&Attempt>) -> Result<(), DeploymentError> {
    let lost = || attempt.into_iter().flat_map(|attempt| &attempt.lost).copied();
    let returned = lost().flat_map(|release| state.returned(release)).collect::<BTreeMap<_, _>>().into_iter().map(|(app, reason)| {
        let reason = format!("went back to the former version while this run had no worker: {reason}. Run `apply` to release it again");
        refused(&Address::from(&app).child(Segment::Release), reason)
    });
    let replaced = lost().filter(|release| state.releases.is_replaced(*release));
    let replaced = replaced.map(|release| StateFailure::conflict(&format_args!("release {release}"), "gave way to a newer one while this run had no worker").into());
    DeploymentError::all(returned.chain(replaced))
}
