use core::net::Ipv4Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use futures::future::{LocalBoxFuture, OptionFuture, join_all};
use itertools::Itertools;
use oci_spec::image::Digest;
use serde::Serialize;
use uuid::Uuid;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, ProcessReference, RecordedAddress, Segment};
use zirbana::registry::ImageRepository;
use zirbana::{errors::grouped, names::Name, project::Document};
use zirbana_placement::services::Hosting;
use zirbana_provisioning::errors::{ChangeError, Fault, Pending};
use zirbana_provisioning::execution::{self, Execution, Step};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_provisioning::outputs::Outputs;
use zirbana_provisioning::record::Record;
use zirbana_state::exchange::Receipt;
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Scope, StateFailure};

use self::hosts::Host;
use self::releases::AppRelease;
use crate::DeploymentError;
use crate::application::Platform;
use crate::changes::Protections;
use crate::changes::execution::{Executed, Executor};
use crate::continuity::{recovery, writers};
use crate::errors::refused;
use crate::grants::Grants;
use crate::host::progress::{self, Phase};
use crate::host::{Attempt, boxed};
use crate::machines;
use crate::network::ingress::Entrances;
use crate::operator::{Claimed, Operator};
use crate::plan::graph::{Assignment, Planning, Readiness};
use crate::plan::inventory::{Inventory, Stays};
use crate::plan::notes::Note;
use crate::plan::report::{PartialPlan, Plan};
use crate::plan::values::MachineAddresses;
use crate::plan::{Deployment, Executable, Extent, Opening, Planned, Proposal, Purpose, Review};
use crate::releases::machines::resizes;
use crate::releases::rollouts::OpenRollout;
use crate::releases::{Applied, MachineApplied, Outcome, PublishedService, Terms, Unfinished};
use crate::services::external::ExternalRequest;
use crate::services::postgres::queues::exchange::MessageExchange;
use crate::state::release::{Contents, Schema, without_apps};
use crate::state::work::filesystems::DiskExport;
use crate::state::work::servers::HostedServer;
use crate::state::work::steps::{StepKind, operation_timeout};
use crate::state::work::workloads::{Containers, Generation};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Basis, Claim, DeploymentIdentity, Progress, Snapshot, covered, covers, environment_address, sealed};
use crate::suppliers::Suppliers;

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
mod transitions;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPOSALS]

struct Accepted<'project> {
    plan: Plan,
    deployment: Box<Deployment<'project>>,
    terms: Terms,
}

#[derive(Serialize)]
struct Released<'run> {
    definition: Document,
    servers: Vec<(&'run Name, &'run Hosting, Option<String>, Option<&'run HostedServer>)>,
    entrances: &'run BTreeSet<Id<{ Kind::Machine }>>,
    schemas: Vec<Schema>,
    images: BTreeMap<String, &'run Digest>,
    apps: BTreeMap<&'run Name, (Fingerprint, &'run BTreeSet<Generation>, &'run BTreeMap<RecordedAddress, Receipt>)>,
    standalone: BTreeMap<&'run Address, &'run Work>,
    repository: Option<&'run ImageRepository>,
}

// --- [DEPLOYMENTS]

#[derive(Clone, Copy, PartialEq, Eq)]
enum Course {
    Stands,
    Resumes,
    Starts,
}

#[derive(derive_more::Deref)]
struct Release {
    #[deref]
    identity: DeploymentIdentity,
    covered: BTreeSet<Address>,
    course: Course,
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
    deployment: &'run Deployment<'run>,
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

impl Deploying<'_> {
    async fn read_exchange(&self) -> MessageExchange { MessageExchange::read(&self.claimed, &self.placement.resources.instances, self.claimed.claim.into(), |_| true).await.placed(&self.placement) }

    async fn exchange(&self, instances: impl IntoIterator<Item = &Name>) -> Arc<MessageExchange> {
        let mut exchange = self.exchange.lock().await;
        let reading = instances.into_iter().any(|instance| exchange.is_unread(instance)).then(|| self.read_exchange());
        OptionFuture::from(reading).await.into_iter().for_each(|read| *exchange = Arc::new(read));
        Arc::clone(&exchange)
    }

    async fn place_queue(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let is_moved = self.claimed.context().move_queue(step).await?;
        let mut exchange = self.exchange.lock().await;
        let read = OptionFuture::from(is_moved.then(|| self.read_exchange())).await;
        read.into_iter().for_each(|read| *exchange = Arc::new(read));
        Ok(Outputs::default())
    }

    fn owns(&self, machine: &Name, unit: &str) -> bool {
        let owns_all = self.is_whole() && self.waiting.is_empty() && self.refusals.is_empty();
        owns_all || self.workloads.values().flatten().any(|(on, name)| *on == machine && name == unit)
    }

    // --- [CHANGES]

    async fn perform(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let (change, address) = (step.change, &step.change.address);
        self.refusals.of(address).map_or(Ok(()), |obstacle| Err(DeploymentError::reported(obstacle.class, obstacle.reason.as_str())))?;
        let is_removed = change.action == Action::Remove;
        let exports = |work: Option<&Work>| work.is_some_and(|work| work.of::<DiskExport>().is_some());
        let work: LocalBoxFuture<'_, Result<(), DeploymentError>> = match StepKind::of(address) {
            // --- [PROGRAMS]
            Some(StepKind::Artifacts(app)) => return step.unless_drained(boxed(|| self.acquire(app))).await?.map(|()| Outputs::default()),
            Some(StepKind::Release(app)) => return boxed(|| self.release_app(app, step)).await,
            Some(StepKind::Process(..)) if change.part_of.is_none() => {
                let process = ProcessReference::try_from(address)?;
                return boxed(|| self.run_task(&process, step)).await;
            }
            Some(StepKind::Container(_)) if self.routes_container(address) || self.placement.container(address).is_some_and(|container| self.claimed.values().container(container).is_deferred()) =>
                return step.bounded(boxed(|| self.bound_container(address, step))).await?,
            Some(StepKind::Daemon(name)) if self.placement.resources.daemons.iter().any(|daemon| daemon.id.name() == name && self.claimed.values().is_bound(daemon)) =>
                return step.bounded(boxed(|| self.bound_daemon(address, step))).await?,

            // --- [ROUTES]
            Some(StepKind::Publication(owner @ Segment::Container(_))) => {
                let owner = Address::from(owner.clone());
                return boxed(|| self.publish_container(&owner, step)).await;
            }
            Some(StepKind::Proxy(machine)) => boxed(|| self.open_gateway(machine)),
            Some(StepKind::ProxyRelease(machine)) => return boxed(|| self.leave_gateway(machine, step)).await,
            Some(StepKind::Connector(zone)) => boxed(|| self.connect_tunnel(zone, step)),
            Some(StepKind::Route(host)) => {
                let entrances = Entrances::new(&self.claimed);
                return boxed(|| entrances.announce(host, step)).await;
            }

            // --- [CERTIFICATES]
            Some(StepKind::Account) if is_removed => return self.claimed.state().deactivate_account(step).await,
            Some(StepKind::Account) => {
                let enrollment = self.claimed.enrollment(&self.placement.routes);
                return boxed(|| enrollment.register(step)).await;
            }
            Some(StepKind::Certificate(subject)) if is_removed => boxed(|| self.withdraw_certificate(subject)),
            Some(StepKind::MachineCertificate(_) | StepKind::ServerCertificate(_) | StepKind::MemberCertificate(..)) if is_removed => return Ok(Outputs::default()),
            Some(StepKind::Certificate(_) | StepKind::MachineCertificate(_) | StepKind::ServerCertificate(_) | StepKind::MemberCertificate(..)) => {
                let entity = self.connectivity(&self.claimed.state()).end_entities().remove(address);
                let enrollment = self.claimed.enrollment(&self.placement.routes);
                return boxed(|| enrollment.issue(entity, step)).await;
            }

            // --- [MACHINES]
            Some(StepKind::Runtime(machine)) => return step.bounded(boxed(|| self.prepare(machine, step))).await?,
            Some(StepKind::Services(machine)) => boxed(|| self.serve(machine, step)),
            Some(StepKind::Daemons(machine)) => boxed(|| self.supervise(machine, step)),
            Some(StepKind::MachineArtifacts(machine)) => boxed(|| self.discard(machine)),
            Some(StepKind::MachineRelease(machine)) => boxed(|| self.finish_containers(machine)),

            // --- [NETWORKS]
            Some(StepKind::Membership(machine, mesh)) => return boxed(|| self.change_membership(machine, *mesh, step)).await,
            Some(StepKind::Mesh(mesh)) => return boxed(|| self.connect_mesh(*mesh, step)).await,
            Some(StepKind::MeshRelease(mesh)) => boxed(|| self.leave_ranges(*mesh, step)),
            Some(StepKind::FirewallRelease(_)) => return boxed(|| self.topology.converge(None, step)).await,

            // --- [DATA]
            Some(StepKind::DataCopy) => boxed(|| self.copy_data(step)),
            Some(StepKind::Filesystem(disk)) => return boxed(|| self.mount_disk(disk, step)).await,
            Some(StepKind::Volume(volume)) => boxed(|| self.volume(volume, step.request.id)),
            Some(StepKind::VolumeMount(_, machine)) => boxed(|| self.mount_volume(machine, step)),
            Some(StepKind::Mount(..) | StepKind::MountRelease(..) | StepKind::SharedFilesystemRelease(_)) => return boxed(|| self.change_files(self.claimed.environment, step)).await,
            Some(StepKind::SharedFilesystem(_)) if exports(Some(&change.work)) || exports(self.claimed.state().work(address)) =>
                return boxed(|| self.change_files(self.claimed.environment, step)).await,
            Some(StepKind::Server(_)) => return boxed(|| self.database(address, step)).await.map(|()| Outputs::default()),
            Some(StepKind::ServerRuntime(_)) if self.replicates(address) => boxed(|| self.replicate(address, step)),
            Some(StepKind::ServerRelease(_)) => return boxed(|| self.release_server(address, step)).await.map(|()| Outputs::default()),
            Some(StepKind::Share(_)) if change.work.is_reconciled_endpoint() => boxed(|| self.settle_endpoint(address)),
            Some(StepKind::Share(_)) if matches!(change.work, Work::Endpoint(_)) => return Ok(Outputs::default()),
            Some(StepKind::Queue(_)) if change.recorded && change.work.queue(address).is_some() => return boxed(|| self.place_queue(step)).await,

            // --- [SUPPLIERS]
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

    async fn settle_endpoint(&self, address: &Address) -> Result<(), DeploymentError> {
        let Some(plan) = self.deployment.artifacts.endpoints.get(address).filter(|plan| !plan.is_empty()) else { return Ok(()) };
        let bound = ExternalRequest::declared(self.claimed.view).find(|bound| bound.address == *address).ok_or_else(|| refused(address, "is no longer declared"))?;
        let addresses = MachineAddresses { environment: self.claimed.environment, grants: &self.grants, inventory: self.inventory, machines: &self.machines };
        bound.resolve(&self.claimed, &addresses)?.apply(&self.claimed.local_docker().await?, plan).await
    }

    async fn order_supplied(&self, step: &mut Step<'_, Infrastructure, DeploymentError>) -> Result<Outputs<Infrastructure>, DeploymentError> {
        let gateway = match StepKind::of(&step.change.address) {
            Some(StepKind::Forwarding(name)) if self.topology.forwards(name) => Some(self.login(self.host(name)?, step).await?),
            _ => None,
        };
        let connectivity = self.connectivity(self.state);
        let ingress = self.claimed.environment.public_ingress(&self.placement.routes);
        let suppliers = Suppliers { claimed: self.claimed, state: self.state, ingress, connectivity: Some(&connectivity), .. };
        boxed(|| suppliers.perform(step, gateway.as_ref())).await
    }

    // --- [RECOVERY]

    async fn recover(&self) -> Vec<DeploymentError> {
        let recovering = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?))).map(async |(name, runtime)| {
            let recovered = runtime.recovery.recover(|unit| self.owns(name, unit)).await;
            recovered.map_err(|errors| DeploymentError::from(errors).at(Segment::Machine(name.clone())))
        });
        join_all(recovering).await.into_iter().filter_map(Result::err).collect()
    }

    async fn recover_containers(&self, execution: &Execution<Infrastructure, DeploymentError>) -> Vec<DeploymentError> {
        let interrupted = execution.unfinished.iter().filter_map(|(address, unfinished)| match (StepKind::of(address), unfinished) {
            (_, execution::Unfinished::Pending(_)) => None,
            (Some(StepKind::Publication(container @ Segment::Container(_))), _) => Some(Address::from(container.clone())),
            (Some(StepKind::Container(_)), _) if self.routes_container(address) => Some(address.clone()),
            _ => None,
        });
        let interrupted = interrupted.collect::<BTreeSet<_>>();
        let restoring = interrupted.iter().map(async |owner| Box::pin(self.restore_container(owner)).await.map_err(|error| error.at(owner.clone())));
        join_all(restoring).await.into_iter().filter_map(Result::err).collect()
    }

    // --- [RESULTS]

    fn conclusion(&self, unfinished: &BTreeMap<Address, execution::Unfinished<Address, DeploymentError>>, is_settled: bool, is_answered: bool) -> Conclusion {
        let is_interrupted = self.deployment.reviewed.is_some() && !self.refusals.is_empty() && self.state.releases.pending().is_some();
        let leaves_apps = self.deployment.reviewed.is_none() && !self.apps.is_empty();
        let is_through = |left: Vec<&Address>| match self.release.publication {
            Some(_) => left.is_empty() && is_settled && is_answered,
            None => left.into_iter().all(|address| leaves_apps && address.root().try_as_app_ref().is_none()),
        };
        let rolling = self.rollouts(&self.claimed.state()).into_keys().collect::<BTreeSet<_>>();
        match is_through(unfinished.keys().collect()) {
            _ if self.release.covered.is_empty() || is_interrupted => Conclusion::Open,
            true if is_settled && unfinished.is_empty() && self.is_complete() => Conclusion::Complete,
            true => Conclusion::Released,
            false if !rolling.is_empty() && is_through(unfinished.keys().filter(|address| !covers(&rolling, address)).collect()) => Conclusion::Rolling,
            false => Conclusion::Open,
        }
    }

    async fn close(&self) -> Result<(), DeploymentError> {
        self.settle_paths().await?;
        let state = self.claimed.claim.current().await?;
        let connectivity = &self.connectivity(&state);
        self.settle_connections(connectivity).await?;
        let ready = self.hosts.values().filter(|host| host.runtime.initialized());
        let settling = ready.clone().map(async |host| self.claimed.rule_host(connectivity, host.machine, host.reported()?, zirbana_firewall::Change::Set).await.map(drop));
        let settled = join_all(settling).await.into_iter().chain([self.settle_copies(&state).await, self.end_poolers().await]);
        DeploymentError::all(settled.filter_map(Result::err))?;
        let left = ready.filter(|_| self.state.releases.applied().is_none());
        let ending = left.map(async |host| self.claimed.end_unrecorded(host.machine, operation_timeout(&(&host.machine.id).into())).await);
        DeploymentError::all(join_all(ending).await.into_iter().filter_map(Result::err))
    }

    async fn containers(&self) -> (BTreeMap<&Name, BTreeMap<String, String>>, Vec<DeploymentError>) {
        let listing = self.hosts.iter().filter_map(|(&name, host)| Some((name, host.runtime.get()?))).map(async |(name, runtime)| {
            let listed = runtime.recovery.summaries().await.map_err(|error| DeploymentError::from(error).at(Segment::Machine(name.clone())))?;
            let current = machines::hosts::current(&self.claimed.project, &listed).filter_map(|(name, held)| Some((name.to_owned(), held.id.clone()?)));
            Ok::<_, DeploymentError>((name, current.collect::<BTreeMap<_, _>>()))
        });
        join_all(listing).await.into_iter().partition_result()
    }

    async fn retained(&self, state: &Snapshot) -> (BTreeSet<Uuid>, BTreeSet<Uuid>) {
        let engines = self.hosts.iter().map(|(&name, host)| (name, host.runtime.get().map(|runtime| (runtime.recovery.clone(), &runtime.daemon.platform)))).collect();
        let jobs = Box::pin(self.claimed.open_jobs(state, self.claimed.claim.into())).await;
        (Box::pin(state.needed_releases(&jobs, &self.deployment.artifacts.builds, &engines, self.claimed.run.parallel)).await, state.without_jobs(&jobs))
    }

    async fn conclude(&self, execution: &Execution<Infrastructure, DeploymentError>, is_settled: bool) -> (Conclusion, Vec<DeploymentError>) {
        let (claim, environment, unfinished, Release { identity, covered, .. }) = (self.claimed.claim, self.claimed.environment, &execution.unfinished, &self.release);
        let (running, unanswered) = self.containers().await;
        let conclusion = self.conclusion(unfinished, is_settled, unanswered.is_empty());
        let is_complete = conclusion == Conclusion::Complete;
        if let Some(Err(failure)) = OptionFuture::from(is_complete.then(|| Box::pin(self.close()))).await {
            return (conclusion, unanswered.into_iter().chain([failure]).collect());
        }

        let recorded = self.claimed.state();
        let is_open = |address: &Address| self.readiness(address) != Readiness::Ready || unfinished.keys().any(|left| address.contains(left));
        let is_left = |address: &Address| !is_complete && (!self.review.restates() || is_open(address));
        let has_moved = |server: &Address| !is_left(server) && !writers::users(&recorded, &self.placement, server).iter().any(is_left);
        let (left, unended) = self.claimed.leave_former_servers(&recorded, has_moved).await;
        let retained = OptionFuture::from((conclusion >= Conclusion::Released).then(|| Box::pin(self.retained(&recorded)))).await;
        let waiting = self.waiting_releases();
        let placed = self.workloads.iter().filter(|(address, _)| claim.writes(address) && !unfinished.contains_key(*address)).filter_map(|(address, units)| {
            let ids = units.iter().map(|(on, unit)| {
                let id = running.get(on)?.get(unit)?;
                Some((ComputeTarget::Machine(self.hosts.get(on)?.machine.id.clone()), [(unit.clone(), id.clone())]))
            });
            Some((address, Containers(grouped(ids.collect::<Option<Vec<_>>>()?))))
        });

        let concluding = claim.update(|state| {
            state.record_containers(placed);
            recovery::hosted::finish(state, &left);
            recovery::activated(state, is_left);
            if is_complete {
                let has_left = |address: &Address| claim.writes(address) && self.inventory.undeclared.iter().any(|(left, stays)| *stays == Stays::Read && left.contains(address));
                state.complete_declaration(environment, |address| self.includes_placed(address) || !claim.writes(address), has_left)?;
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
                self.claimed.expire_versions(&self.claimed.state(), |_| true).await;
            }
            Ok(())
        };
        let concluded = concluded.await;
        (conclusion, unanswered.into_iter().chain(unended).chain(concluded.err()).collect())
    }

    fn rollouts(&self, state: &Snapshot) -> BTreeMap<Address, OpenRollout> {
        let own = state.rollouts().filter(|(_, request, _)| request.release == Some(self.release.revision.id));
        own.map(|(app, request, stage)| (Address::from(&app), OpenRollout::new(request, stage))).collect()
    }

    fn report(self, Execution { completed, unfinished }: Execution<Infrastructure, DeploymentError>, ended: Option<DeploymentError>) -> Outcome {
        let (before, state) = (self.planning.state, self.claimed.state());
        let importing = self.missing.iter().filter(|(owner, _)| self.includes(owner)).map(|(owner, missing)| {
            let needs = missing.iter().map(|(contract, absence)| (contract.clone().into(), absence.wait(contract)));
            (owner.clone(), Unfinished::Withheld(needs.collect()))
        });
        let restoring = self.plan.awaiting_restore.iter().map(|(address, needs)| (address.clone(), Unfinished::Withheld(needs.clone())));
        let withheld = importing.chain(restoring).collect::<Vec<_>>();

        // --- [STEPS]

        let is_waiting = |release: &Address| matches!(unfinished.get(release), Some(execution::Unfinished::Pending(error)) if error.is_awaited());
        let rolling = self.rollouts(&state).into_iter().filter(|(app, _)| is_waiting(&app.child(Segment::Release))).collect::<BTreeMap<_, _>>();
        let unobserved = |address: &Address| {
            let open = state.record(address)?.open().filter(|open| open.has_open_order())?;
            Some(ChangeError { address: address.clone(), request: Some(open.id), fault: Fault::Unfinished(Pending::Unobserved) })
        };
        let left = unfinished.into_iter().filter(|(address, _)| !covers(rolling.keys(), address)).map(|(address, unfinished)| {
            let ordered = matches!(&unfinished, execution::Unfinished::Withheld(needs) if needs.is_empty()).then(|| unobserved(&address)).flatten();
            (address, ordered.map_or(unfinished, |error| execution::Unfinished::Failed(error.into())))
        });
        let left = left.collect();

        // --- [APPS]

        let (declared, undeclared): (Vec<_>, Vec<_>) = self.apps.into_iter().filter(|(_, release)| completed.contains_key(&release.address)).partition(|(_, release)| release.declared.is_some());
        let changed = declared.into_iter().filter_map(|(name, AppRelease { address, .. })| {
            let app = Id::try_from(name.clone()).ok()?;
            let standing = |recorded: &Snapshot| recorded.record(&address).and_then(Record::basis);
            let copies = |recorded: &Snapshot| recorded.launches(&app).into_iter().map(|launch| launch.id).collect::<BTreeSet<_>>();
            let is_changed = || state.record(&address).and_then(|record| record.current.as_ref()).is_some_and(|request| request.action.is_change()) || copies(&state) != copies(before);
            (standing(&state) != standing(before) && is_changed()).then(|| (name, state.launches(&app)))
        });
        let released = changed.collect::<BTreeMap<_, _>>();

        // --- [MACHINES]

        let launches = released.values().flatten().filter_map(|launch| Some((launch.target.as_ref()?.try_as_machine_ref()?.name(), [launch.clone()])));
        let mut launched = grouped::<_, _, Vec<_>>(launches);
        let machines = self.hosts.iter().filter_map(|(&name, host)| {
            let started = host.instances.iter().filter(|instance| completed.contains_key(&instance.address().child(Segment::Runtime)));
            let servers = started.filter_map(|instance| Some((instance.hosting, state.services.member(instance.name(), Some(name)).ok()?)));
            let services = servers.flat_map(|(engine, server)| {
                let published = engine.ports().iter().filter_map(move |port| Some((*port, server.member.ports.get(port)?)));
                published.map(move |(port, published)| PublishedService { instance: server.name.clone(), port, endpoint: (Ipv4Addr::LOCALHOST, published.get()).into() })
            });
            let applied = MachineApplied { host: host.runtime.get()?.connection.config().host.to_string(), services: services.collect(), processes: launched.remove(name).unwrap_or_default() };
            Some((name.clone(), applied))
        });
        let mut outcome = Outcome {
            release: Some(self.release.identity),
            released: released.keys().cloned().collect(),
            removed: undeclared.into_iter().map(|(name, _)| name).collect(),
            machines: machines.collect(),
            notes: self.notes.into_inner().into_values().flatten().collect(),
            ..Outcome::of(left, ended)
        };
        outcome.unfinished.extend(rolling.into_iter().map(|(app, rollout)| (app.child(Segment::Release), Unfinished::Rolling(Box::new(rollout)))).chain(withheld));
        outcome
    }

    // --- [RUN]

    async fn run(self, graph: Graph<Infrastructure>) -> Outcome {
        let engines = || self.hosts.values().filter_map(|host| Some(host.runtime.get()?.docker.docker.clone())).collect::<Vec<_>>();
        let (machines, limits) = (&self.claimed.environment.machines, BTreeMap::from([(None, NonZero::<usize>::MAX)]));
        let executor = Executor { claimed: self.claimed.context(), machines, admitted: self.review.machine().map(|cut| cut.machine), limits, engines: &engines, .. };
        let Executed { execution, ended } = boxed(|| executor.execute(graph, async |step| boxed(|| self.perform(step)).await)).await;
        let mut failures = OptionFuture::from(ended.as_ref().map(|_| self.recover())).await.unwrap_or_default();
        failures.extend(self.recover_containers(&execution).await);
        let is_settled = failures.is_empty() && self.plan.awaiting_restore.is_empty();
        let restoring = ended.is_none().then(|| Box::pin(self.restore_files(&execution)));
        failures.extend(OptionFuture::from(restoring).await.and_then(Result::err));
        let (conclusion, unconcluded) = self.conclude(&execution, is_settled).await;
        let ungranted = self.settle_grants(ended.is_none(), conclusion).await;
        let mut outcome = self.report(execution, ended);
        outcome.failures.extend(failures.into_iter().chain(unconcluded).chain(ungranted));
        outcome
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PROPOSALS]

impl<'project> Proposal<'project> {
    pub(crate) fn under(self, terms: Terms) -> Self { Self { terms, ..self } }

    pub async fn apply(self) -> Result<Applied, DeploymentError> {
        let accepted = boxed(|| self.admitted()).await?;
        boxed(|| accepted.apply()).await
    }

    pub(crate) async fn apply_claimed(self, Claimed { claim, .. }: &Claimed<'_>) -> Result<Applied, DeploymentError> {
        let accepted = self.accepted()?;
        claim.require_current().await?;
        let (state, cut) = (claim.state(), accepted.deployment.assignment.review.machine());
        let refused = cut.map(|cut| cut.machine).filter(|machine| resizes::is_refused(&state, machine)).map(Address::from);
        let graph = accepted.admit(&state, &refused.into_iter().collect())?;
        let outcome = boxed(|| accepted.deploy(graph, claim)).await?;
        Ok(Applied { plan: accepted.plan, outcome })
    }

    async fn admitted(self) -> Result<Accepted<'project>, DeploymentError> {
        let proposal = match self.state {
            Planned::Opening(opening) => {
                let terms = boxed(|| opening.admit_operators(&self.plan, self.terms)).await?;
                boxed(|| opening.planner.operator.plan(opening.planner.intended, opening.planner.review)).await?.under(terms)
            }
            Planned::Ready(_) | Planned::Blocked => self,
        };
        let accepted = proposal.accepted()?;
        let pools = boxed(|| accepted.deployment.joining_builders(&accepted.plan)).await?;
        if pools.is_empty() {
            return Ok(accepted);
        }

        let (planner, terms) = (accepted.deployment.assignment.planner, accepted.terms);
        let planning = async {
            terms.require(&planner.operator.state().await?, planner.name())?;
            planner.operator.order_builders(&pools).await?;
            let terms = terms.after(&planner.operator.state().await?)?;
            boxed(|| planner.operator.plan(planner.intended, planner.review)).await?.under(terms).accepted()
        };
        match Box::pin(planning).await {
            Ok(accepted) => Ok(accepted),
            Err(failure) => DeploymentError::cleaned(Err(failure), planner.operator.return_builders(Vec::new(), pools).await),
        }
    }

    fn accepted(self) -> Result<Accepted<'project>, DeploymentError> {
        let Self { plan, state, terms, .. } = self;
        let may_wait = |deployment: &Deployment<'_>| match deployment.assignment.review.purpose {
            Purpose::Release | Purpose::Save => !deployment.assignment.intended.restores() && deployment.assignment.intended.promoted.is_empty(),
            Purpose::Restore(_) => true,
            Purpose::Deliver(_) | Purpose::Execute(_) | Purpose::Drift | Purpose::Rotate(_) => false,
        };
        match state {
            Planned::Ready(deployment) if may_wait(&deployment) || !plan.is_partial() => Ok(Accepted { plan, deployment, terms }),
            Planned::Ready(_) | Planned::Opening(_) | Planned::Blocked => Err(PartialPlan(Box::new(plan)).into()),
        }
    }
}

impl Executable {
    pub async fn apply(&self, operator: &Operator<'_>) -> Result<Applied, DeploymentError> {
        let intended = boxed(|| operator.intended()).await?;
        let proposal = boxed(|| operator.plan(&intended, Review { purpose: Purpose::Execute(self), ..(&self.apps).into() })).await?;
        boxed(|| proposal.apply()).await
    }
}

// --- [ACCESS]

impl Terms {
    fn require(&self, state: &Snapshot, environment: &Name) -> Result<(), DeploymentError> {
        let current = self.expected.map(|_| state.fingerprint()).transpose()?;
        (current == self.expected).ok_or_else(|| StateFailure::Changed { partition: environment.to_string(), address: environment_address().to_string() })?;
        if self.delivers() { Ok(state.require_delivery(environment)?) } else { Ok(()) }
    }

    fn after(self, state: &Snapshot) -> Result<Self, DeploymentError> { Ok(Self { expected: self.expected.map(|_| state.fingerprint()).transpose()?, ..self }) }
}

impl Opening<'_> {
    async fn admit_operators(&self, plan: &Plan, terms: Terms) -> Result<Terms, DeploymentError> {
        let Self { planner, state: planned } = self;
        let (operator, saved, ingress) = (&planner.operator, planner.review.saved(), planner.environment.public_ingress(&plan.routes));
        let excluded = plan.inventory.excluded_operators().map(|name| StepKind::Firewall(name).into()).collect::<BTreeSet<Address>>();
        let basis = match saved {
            Some(saved) => saved.opening(&excluded, planned)?,
            None => Basis::of(planned, Scope::write(&excluded).reading([environment_address()]).reading(planned.moving.values()))?,
        };
        let admitting = operator.reviewed(basis.scope.clone(), format!("apply {}", operator.name()), async |review| {
            let state = review.state();
            basis.require(&state, operator.name())?;
            terms.require(&state, operator.name())?;
            let topology = operator.topology(&state, ingress);
            let parts = topology.parts.iter().filter(|(address, _)| excluded.contains(*address));
            let graph = Graph::new(parts.map(|(address, part)| state.change(address.clone(), Action::Update, Work::Network(part.clone()))), &state.records)?;
            let claimed = review.accept().await?;
            if let Some(saved) = saved {
                claimed.claim.begin(saved.revision.id, Some(saved.review_basis()?.fingerprint));
            }
            let admitting = Executor { claimed: claimed.context(), .. }.execute(graph, async |step| Box::pin(topology.converge(None, step)).await);
            admitting.await.completed()?;
            terms.after(&claimed.state())
        });
        admitting.await
    }
}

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

// --- [APPLICATION]

impl Accepted<'_> {
    fn admit(&self, state: &Snapshot, resizing: &BTreeSet<Address>) -> Result<Graph<Infrastructure>, DeploymentError> {
        let Self { deployment, terms, .. } = self;
        let name = deployment.assignment.name();
        deployment.basis.require(state, name)?;
        terms.require(state, name)?;
        resizes::keeping(&deployment.graph, state, resizing)
    }

    async fn apply(self) -> Result<Applied, DeploymentError> {
        let Deployment { assignment, graph, basis, .. } = &*self.deployment;
        let (planner, operator, serving) = (&assignment.planner, &assignment.planner.operator, resizes::serving(graph));
        let command = format_args!("apply {}{}", planner.name(), planner.apps.iter().format_with("", |app, out| out(&format_args!(" {app}")))).to_string();
        let applying = boxed(|| {
            operator.reviewed(basis.scope.clone(), command, async |review| {
                let state = review.state();
                let graph = self.admit(&state, &serving)?;
                permit_attempt(&state, operator.run.attempt())?;
                let claimed = review.accept().await?;
                boxed(|| self.deploy(graph, claimed.claim)).await
            })
        });
        let outcome = boxed(|| self.deployment.building(applying)).await?;
        let outcome = boxed(|| operator.follow_rollouts(outcome)).await;
        let mut outcome = boxed(|| planner.resize_machines(&serving, outcome)).await;
        OptionFuture::from(outcome.is_complete().then(|| operator.follow_recoverability())).await;
        let kept = operator.run.bounded(async || operator.keep_server_images(&assignment.placement.resources.instances).await).await;
        outcome.failures.extend(kept.err());
        Ok(Applied { plan: self.plan, outcome })
    }

    async fn deploy(&self, graph: Graph<Infrastructure>, claim: &Claim) -> Result<Outcome, DeploymentError> {
        let Self { plan, deployment, terms } = self;
        let Assignment { planner, placement, contents, .. } = &deployment.assignment;
        let (claimed, inventory, review) = (Claimed::new(&planner.operator, claim), &*plan.inventory, planner.review);
        let (is_preview, whole) = (planner.environment.preview, environment_address());
        if is_preview && review.restates() {
            claimed.await_copy(review.original, &inventory.copies).await?;
        }
        let state = claim.state();
        let planning = Planning::new(&deployment.assignment, inventory, &state, &deployment.refusals);
        let release = deployment.release(&planning, plan, &graph, *terms)?;
        let retaining = async || claimed.retain_deployment(release.revision.id, !is_preview && terms.delivers()).await;
        if release.course == Course::Stands {
            let is_whole = claim.writes(&whole) && state.releases.whole() == Some(&*release);
            OptionFuture::from(is_whole.then(|| Box::pin(retaining()))).await.transpose()?;
            return Ok(Outcome { release: Some(release.identity), ..Outcome::default() });
        }

        for (address, needs) in &plan.awaiting_restore {
            claimed.run.progressed(progress::Progress::Change { address: address.clone(), phase: Phase::Withheld { needs: needs.clone() } });
        }
        OptionFuture::from(review.machine().is_none().then(|| Box::pin(claimed.pause_waiting(&planning.waiting)))).await.transpose()?;
        let grants = Box::pin(planning.begin_grants(claim, &graph)).await?;
        deployment.begin(claim, &release, terms.restores).await?;
        OptionFuture::from(release.covered.contains(&whole).then(|| Box::pin(retaining()))).await.transpose()?;

        let begun = claim.state();
        let hosts = planner.environment.machines.iter().map(|machine| (machine.id.name(), Host::new(machine, deployment, &planning))).collect::<BTreeMap<_, _>>();
        let deployed = planning.deployed().chain(planning.fetched(placement)).filter_map(|app| Some((app.id.name().clone(), Some((app, contents.get(app.id.name())?)))));
        let apps = deployed.chain(planning.undeclared().into_iter().map(|name| (name, None)));
        let apps = apps.map(|(name, declared)| (name.clone(), AppRelease::new(name, declared, &planning, &begun, (&graph, claim.begun()))));
        let apps = apps.collect();
        let workloads = graph
            .iter()
            .filter(|change| change.address.kind() != Kind::Process)
            .map(|change| (change.address.clone(), planning.placed(&change.address)))
            .filter(|(_, units)| !units.is_empty())
            .collect();
        let deploying = Deploying {
            planning,
            plan,
            deployment,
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

impl Deployment<'_> {
    // --- [IDENTITY]

    fn fingerprint(&self, inventory: &Inventory, state: &Snapshot) -> Result<Fingerprint, serde_json::Error> {
        let Assignment { planner, placement, contents, works, .. } = &self.assignment;
        let Document { schema, backend, hosted, mesh, telemetry, .. } = planner.document.clone();
        let mut settings = without_apps(planner.environment, |_| true);
        settings.secrets.state = None;
        settings.secrets.exchange = None;
        let servers = placement.resources.instances.iter().map(|instance| {
            let image = state.service_image(instance).map(|image| crate::containers::pinned(&image).reference.whole());
            (instance.name(), &instance.hosting, image, inventory.managed.get(instance.name()).map(|change| &change.configuration))
        });
        let beside = placement.processes.iter().map(|run| run.process.app.name()).filter(|app| !contents.contains_key(*app)).unique();
        let beside = beside.filter_map(|app| Some((app, state.work_of::<Contents>(&StepKind::Release(app).into())?)));
        let identities = beside.chain(contents).map(|(app, contents)| (app, (contents.identity, &contents.credentials, &contents.imports)));
        let released = Released {
            definition: Document { schema, backend, hosted, mesh, telemetry, environments: vec![settings], .. },
            servers: servers.collect(),
            entrances: &placement.entrances,
            schemas: self.artifacts.schemas.digests().collect(),
            images: self.artifacts.images.iter().map(|(reference, image)| (reference.to_string(), &image.digest)).collect(),
            apps: identities.collect(),
            standalone: works.iter().filter(|(address, _)| matches!(StepKind::of(address), Some(StepKind::Container(_) | StepKind::Daemon(_)))).collect(),
            repository: planner.repository(),
        };
        sealed(&self.key, &released)
    }

    fn release(&self, planning: &Planning<'_>, plan: &Plan, graph: &Graph<Infrastructure>, terms: Terms) -> Result<Release, DeploymentError> {
        let (planner, state, releases) = (&self.assignment.planner, planning.state, &planning.state.releases);
        let (review, fingerprint) = (planner.review, self.fingerprint(planning.inventory, state)?);
        let covered = match (review.extent, review.purpose) {
            (Extent::Workloads(workloads), Purpose::Rotate(_)) => workloads.clone(),
            (Extent::Machine(_) | Extent::Workloads(_), _) => planner.apps.iter().map(Address::from).collect(),
            (Extent::Apps(_), _) if plan.awaiting_restore.is_empty() => covered(&planner.apps),
            (Extent::Apps(_), _) => planning.deployed().map(|app| Address::from(&app.id)).filter(|owner| !matches!(planning.readiness(owner), Readiness::AwaitingRestore(_))).collect(),
        };

        // --- [WORK_LEFT]

        let is_open = |address: &Address| state.record(address).and_then(Record::open).is_some();
        let has_work = graph.iter().any(|change| change.action.is_change() || change.action == Action::Check && change.recorded && (change.basis.is_none() || is_open(&change.address)));
        let is_repairing = |(app, record): (Id<{ Kind::App }>, &Record<Infrastructure>)| {
            let app = Address::from(&app);
            record.open().is_some() && self.refusals.of(&app).is_none() && !planner.left_alone.contains(&app)
        };
        let resumes_repair = review.is_repair() && state.apps().any(is_repairing);

        // --- [RECORDED]

        let is_same = |release: &&DeploymentIdentity| release.fingerprint == fingerprint;
        let is_plain = matches!(terms, Terms { source: None, restores: None, publication: None, expected: None });
        let standing = match self.reviewed.map(|revision| releases.progress(revision)) {
            Some(Progress::Applied(completion)) if graph.changes().next().is_none() && !resumes_repair => Some(&completion.release),
            Some(Progress::Unstarted) if is_plain && !has_work && !state.is_stopped() && releases.unsettled(&self.basis.scope).is_none() => releases.resumed(&covered).filter(is_same),
            Some(Progress::Applied(_) | Progress::Pending | Progress::Unstarted) | None => None,
        };
        let Terms { source, restores, publication, .. } = terms;
        let is_resumed = |release: &&DeploymentIdentity| {
            (release.reviewed.is_none() || !has_work && matches!(releases.progress(release.revision), Progress::Applied(_)))
                && is_same(release)
                && source.is_none_or(|source| release.source == Some(source))
                && restores.is_none_or(|restores| release.restores == Some(restores))
                && publication.is_none_or(|publication| release.publication == Some(publication))
        };
        let current = match self.reviewed {
            Some(revision) => releases.get(revision),
            None => releases.resumed(&covered).filter(is_resumed),
        };
        let (course, identity) = match (standing.filter(|_| !planner.grants.is_used()), current) {
            (Some(standing), _) => (Course::Stands, standing.clone()),
            (None, Some(current)) => (if restores.is_some() || has_work { Course::Starts } else { Course::Resumes }, current.clone()),
            (None, None) => {
                let started = Revision::new(planner.host.started);
                let started = planner.run.attempt().map_or(started, |attempt| Revision { id: attempt.release, ..started });
                let reviewed = review.saved().map(Executable::review_basis).transpose()?;
                (Course::Starts, DeploymentIdentity { revision: self.reviewed.unwrap_or(started), fingerprint, source, restores, reviewed, publication })
            }
        };
        Ok(Release { identity, covered, course })
    }

    async fn begin(&self, claim: &Claim, Release { identity, covered, course }: &Release, restores: Option<Uuid>) -> Result<(), DeploymentError> {
        let Assignment { planner, placement, contents, .. } = &self.assignment;
        let review = planner.review;
        let is_written = |owner: &Address| self.basis.scope.writes(owner);
        let is_taken = |address: &Address| is_written(address) && self.refusals.of(address).is_none();
        let goes_back = |owner: &Address| owner.root().try_as_app_ref().is_some_and(|app| planner.returned(app).is_some());
        let beginning = claim.update(|state| {
            if is_written(&environment_address()) && review.restates() {
                state.keep_key(&self.key);
                state.begin_declaration(planner.environment, planner.is_whole())?;
            }
            match &planner.intended.staying {
                Some(staying) => state.keep(staying, is_written),
                None => state.yielding.retain(|owner, _| !(is_written(owner) && goes_back(owner))),
            }
            if *course == Course::Starts && !covered.is_empty() && review.opens_release(state) {
                state.releases.begin(identity, covered)?;
                state.rollback_hold = restores.map(|_| identity.revision.id).or(state.rollback_hold);
            }
            state.guard(&Protections::from(planner.view), is_written);
            self.artifacts.recovered.iter().for_each(|recovered| state.adopt_records(recovered, is_taken));
            state.place_servers(placement, is_taken);
            let is_renewed = |(app, contents): (&Name, &Contents)| {
                let app = Address::from(Segment::App(app.clone()));
                !state.waiting.contains_key(&app) && state.work_of::<Contents>(&app.child(Segment::Release)).is_some_and(|running| running != contents)
            };
            if !(review.is_repair() && contents.iter().any(is_renewed)) {
                claim.begin(identity.revision.id, review.saved().and(identity.reviewed.as_ref()).map(|review| review.fingerprint));
            }
            Ok(())
        });
        beginning.await
    }
}
