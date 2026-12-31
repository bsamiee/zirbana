use core::{fmt::Display, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::nebts;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::machine::{Machine, assets::Asset};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Producer, RecordedAddress, Renames, Segment};
use zirbana::{app::App, route::Addressed};
use zirbana_compute::machines::PowerState;
use zirbana_costs::prices::Estimate;
use zirbana_docker::Label;
use zirbana_docker::containers::Container;
use zirbana_docker::projects::{Observation, Storage};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_placement::{placement::Placement, scheduling};
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::errors::Pending;
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Reason, Wait};
use zirbana_state::Scope;

use self::declarations::Obsolete;
use self::relations::Relations;
use crate::application::workloads::recorded;
use crate::changes::observation::ResourceObservation;
use crate::changes::{Reconciliation, writes};
use crate::containers::volumes::versions;
use crate::continuity::{lost_machine, writers};
use crate::errors::refused;
use crate::grants::imports::Absence;
use crate::host::ownership::{Component, labelled};
use crate::machines::hosts::{Provision, Reached};
use crate::network::Topology;
use crate::network::certificates::EndEntity;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::{entrances, routed};
use crate::operator::{Claimed, Operator};
use crate::plan::inventory::{self, Inventory, Offer, Unresolved};
use crate::plan::{Cut, Extent, Planner, Purpose};
use crate::state::availability::Availability;
use crate::state::copies::DataCopy;
use crate::state::release::Contents;
use crate::state::work::meshes::MeshConfiguration;
use crate::state::work::observed::{self, Observed, QueueMove};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Snapshot, claimed, environment_address, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod declarations;
mod relations;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPOSALS]

#[derive(Debug)]
pub(crate) struct Proposed {
    pub graph: Graph<Infrastructure>,
    pub scope: Scope,
    pub refusals: Refusals,
    pub awaiting_restore: BTreeMap<Address, BTreeMap<Producer, Wait>>,
}

#[derive(Debug, Clone)]
pub(crate) struct Obstacle {
    pub class: FailureClass,
    pub reason: String,
}

#[derive(Debug, Default, derive_more::Deref)]
pub(crate) struct Refusals(BTreeMap<Address, Obstacle>);

impl Refusals {
    pub(crate) fn of(&self, address: &Address) -> Option<&Obstacle> { self.0.get(address).or_else(|| self.0.get(&owner(address))) }
}

#[derive(Debug, thiserror::Error)]
#[error("a change of {machine} also writes {}", missing.iter().format(", "))]
struct Unclaimed {
    machine: Id<{ Kind::Machine }>,
    missing: BTreeSet<Address>,
    source: Pending,
}

impl Cut<'_> {
    fn require_claimed(&self, written: &BTreeSet<Address>) -> Result<(), DeploymentError> {
        let missing = written.iter().filter(|address| !self.scope.writes(*address)).cloned().collect::<BTreeSet<_>>();
        missing.is_empty().ok_or_else(|| {
            let source = Pending::Awaiting("it claims them next".to_owned());
            DeploymentError::foreign(FailureClass::Retry, Unclaimed { machine: self.machine.clone(), missing, source })
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Readiness<'plan> {
    AwaitingRestore(&'plan BTreeSet<Address>),
    AwaitingImports(&'plan BTreeMap<RecordedAddress, Absence>),
    AwaitingVersion(&'plan Id<{ Kind::Volume }>),
    Refused(&'plan str),
    Excluded,
    Ready,
}

// --- [PLANNING]

#[derive(derive_more::Deref)]
pub(crate) struct Assignment<'project> {
    #[deref]
    pub planner: Planner<'project>,
    pub placement: Placement,
    pub machines: BTreeMap<Name, Reached>,
    pub works: BTreeMap<Address, Work>,
    pub contents: BTreeMap<Name, Contents>,
    pub external: Vec<Desired<Infrastructure>>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Planning<'plan> {
    #[deref]
    assignment: &'plan Assignment<'plan>,
    pub topology: Topology<'plan>,
    pub inventory: &'plan Inventory,
    pub state: &'plan Snapshot,
    pub certificates: BTreeMap<Address, EndEntity>,
    pub connectivity: Connectivity<'plan>,
    pub renames: Renames,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub routes: BTreeMap<Address, Vec<&'plan Addressed>>,
    pub waiting: BTreeMap<Address, BTreeSet<Address>>,
    pub missing: BTreeMap<Address, BTreeMap<RecordedAddress, Absence>>,
    pub refusals: &'plan Refusals,
    prepared: BTreeSet<&'plan Name>,
    kept: OnceLock<BTreeSet<String>>,
    running: OnceLock<BTreeMap<Name, BTreeSet<Name>>>,
}

impl<'plan> Planning<'plan> {
    pub(crate) fn new(assignment: &'plan Assignment<'plan>, inventory: &'plan Inventory, state: &'plan Snapshot, refusals: &'plan Refusals) -> Self {
        let connectivity = assignment.connectivity(&assignment.placement, state, inventory.into());
        let prepared = assignment.environment.machines.iter().filter(|machine| match assignment.review.machine() {
            Some(cut) => machine.id == *cut.machine,
            None => state.availability(machine).retains_work(),
        });
        Self {
            assignment,
            topology: assignment.topology(state, assignment.environment.public_ingress(&assignment.placement.routes)),
            inventory,
            state,
            certificates: connectivity.end_entities(),
            connectivity,
            renames: assignment.renames(),
            entrances: entrances(&assignment.placement, state),
            routes: routed(&assignment.placement),
            waiting: writers::waiting(state, &assignment.placement.dependencies),
            missing: assignment.grants.missing(&assignment.placement).into_iter().chain(assignment.unbuildable(&assignment.placement)).collect(),
            refusals,
            prepared: prepared.map(|machine| machine.id.name()).collect(),
            kept: OnceLock::new(),
            running: OnceLock::new(),
        }
    }

    // --- [PROPOSAL]

    pub(crate) fn proposed(&self) -> Result<Proposed, DeploymentError> {
        let obsolete = Obsolete::of(self);
        let relations = Relations::new(self, &obsolete.entrances);
        let external = self.external.iter().filter(|change| self.covers(&change.address)).cloned();
        let declared = [self.infrastructure()?, self.machines(), self.clusters(), self.meshes(), self.certificates(), self.workloads(), self.traffic(&obsolete), self.releases(&obsolete)];
        let declared = declared.into_iter().flatten().chain(external).filter(|change| change.part_of.iter().chain([&change.address]).all(|address| self.prepares(address)));
        let (unread, observations) = (self.unread(), self.observations(&obsolete));
        let stays = |address: &Address| match StepKind::of(address) {
            Some(StepKind::Firewall(_) | StepKind::Proxy(_) | StepKind::Duty(..) | StepKind::RouteTable(..)) => false,
            Some(StepKind::Mesh(_)) if self.review.machine().is_some() => false,
            _ => !self.covers(address),
        };
        let refusals = unread.iter().filter(|(subject, _)| !self.is_unordered(subject)).map(|(subject, obstacle)| (subject.clone(), obstacle.reason.clone())).collect();
        let reconciliation = Reconciliation { state: self.state, observations: &observations, protections: self.view.into(), refusals, stays: &stays };
        let priced = |change: Change<Infrastructure>| Change { cost: change.cost.or_else(|| self.cost(&change.address, &change.work)), ..change };
        let graph = reconciliation.graph(declared, |change, declared| relations.ordered(change, declared), priced)?;

        let running = self.running_apps().iter().filter(|(app, _)| self.includes(&Segment::App((*app).clone()).into())).flat_map(|(_, on)| on);
        let placed = self.placement.processes.iter().filter(|run| self.includes(&(&run.process.app).into())).flat_map(|run| run.on.machines()).map(Id::name);
        let serving = running.chain(placed.filter(|on| self.prepared.contains(on))).chain(relations.started.values()).collect::<BTreeSet<_>>();
        let is_retiring = graph.changes().any(retires);
        let is_needed = |address: &Address| is_retiring || !matches!(StepKind::of(address), Some(StepKind::MachineArtifacts(_)));
        let (graph, _) = graph.select(|change| is_needed(&change.address) && self.selects(&change.address, &serving));
        let left = self.left_out(&graph, &unread);
        let (graph, _) = graph.select(|change| !left.contains_key(&owner(&change.address)));
        let withheld = self.withheld(&graph);
        let (graph, _) = graph.select(|change| !withheld.contains_key(&change.address));
        self.require_continuous(&graph)?;

        let refusals = unread.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).chain(left).collect();
        let restoring = withheld.into_iter().filter(|(_, owners)| !owners.is_empty());
        let awaiting_restore = restoring.map(|(address, owners)| (address, owners.into_iter().map(|owner| (owner.clone().into(), Wait::Restore)).collect())).collect();
        let pauses = self.review.restates() && !lost_machine::Awaited::of(self.state).is_empty();
        let written = writes(&graph).filter_map(|change| change.address.root().try_as_machine_ref()).chain(serving).collect::<BTreeSet<_>>();
        let idle = self.environment.machines.iter().filter(|machine| machine.pool.is_some() && !written.contains(machine.id.name())).map(|machine| &machine.id);
        let scope = if self.is_whole() || pauses { environment_scope().except(idle) } else { self.scope(&graph, &relations)? };
        Ok(Proposed { graph, scope, refusals: Refusals(refusals), awaiting_restore })
    }

    // --- [OBSERVATIONS]

    fn unread(&self) -> BTreeMap<Address, Obstacle> {
        let unread = self.inventory.unresolved().filter_map(|unresolved| Some((unresolved.address()?.clone(), unresolved)));
        let subjects = unread.flat_map(|(address, Unresolved { class, reason, .. })| {
            let holding = match StepKind::of(&address) {
                Some(StepKind::Duty(machine, _)) => vec![StepKind::Daemons(machine).into()],
                Some(StepKind::Process(app, _)) if self.placement.run(&address).is_some_and(|run| !run.trigger.is_task() || run.trigger.is_deferred()) => vec![StepKind::Release(app).into()],
                Some(StepKind::Publication(Segment::App(app))) if self.routes.contains_key(&Segment::App(app.clone()).into()) => vec![StepKind::Release(app).into()],
                Some(StepKind::Route(host)) if class == FailureClass::Refused =>
                    self.routes.iter().filter(|(_, routes)| routes.iter().any(|routed| routed.hostname == *host)).map(|(owner, _)| owner.clone()).collect(),
                _ => Vec::new(),
            };
            if holding.is_empty() {
                vec![(address, Obstacle { class, reason })]
            } else {
                holding.into_iter().map(|whole| (whole, Obstacle { class, reason: format!("{address}: {reason}") })).collect()
            }
        });
        subjects.into_grouping_map().reduce(|held, _, next| Obstacle { class: held.class.max(next.class), reason: format!("{}\n{}", held.reason, next.reason) }).into_iter().collect()
    }

    fn observations(&self, obsolete: &Obsolete<'_>) -> BTreeMap<Address, ResourceObservation> {
        let shown = self.connectivity.hosts.hosts().flat_map(|host| &host.interfaces).filter_map(|interface| interface.attachment.address).collect::<BTreeSet<_>>();
        let joined = self.state.memberships().flat_map(|(.., joined)| joined.membership.addresses.iter().copied()).collect::<BTreeSet<_>>();
        let former = &joined - &shown;
        let moving = self.state.callers_through(|_, address| former.contains(address)).into_iter().map(|caller| (caller, "path"));
        let interrupted = self.state.resources().filter_map(|address| {
            let is_restored = self.review.workloads().zip(writers::of(address)).is_some_and(|(owners, owner)| owners.contains(&owner));
            let is_detaching = matches!(StepKind::of(address), Some(StepKind::AttachmentRelease(_)));
            let field = (is_restored && recorded(self.state, address)).then_some("data").or_else(|| is_detaching.then_some("attachment"))?;
            Some((address, field))
        });
        let differing = moving.chain(interrupted).map(|(address, field)| (address.clone(), ObservedState::Differs(nebts! { field.to_owned() }).into()));
        let removing = obsolete.containers.iter().map(|(name, containers)| {
            let data = if containers.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
            let owned = |paths: &BTreeSet<&str>| paths.iter().map(|&path| path.to_owned()).collect();
            let containers = containers.iter().map(|(&container, Storage { kept, removed })| (container.to_owned(), observed::Storage { kept: owned(kept), removed: owned(removed) }));
            (StepKind::MachineRelease(name).into(), (Interruption::Service, data), Observed::Undeclared(containers.collect()))
        });
        let closing = self.closing(obsolete).map(|entrance| {
            let hostnames = obsolete.hostnames.iter().map(|&host| host.clone()).collect();
            (entrance, (Interruption::None, DataEffect::None), Observed::Entrance { hostnames })
        });
        let leaving = removing.chain(closing).map(|(address, effects, observed)| (address, ResourceObservation { effects: Some(effects), observed: Some(observed), ..ObservedState::Current.into() }));
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let copied = shares.filter(|share| self.inventory.copies.contains_key(&share.owner)).filter_map(|share| {
            let ShareKind::Database { structure, .. } = &share.kind else { return None };
            let schema = observed::Schema::Follows(StepKind::DataCopy.into());
            Some((share.owner.clone(), ResourceObservation { effects: Some(schema.effects(structure.as_ref())), observed: Some(schema.into()), ..ObservedState::Absent.into() }))
        });
        let now = Timestamp::now();
        let certified = self.certificates.iter().map(|(address, entity)| (address.clone(), self.state.observe_certificate(address, entity, now).into()));
        let read = self.inventory.observations.iter().map(|(address, observation)| (address.clone(), observation.clone()));
        read.chain(differing).chain(leaving).chain(copied).chain(certified).chain(self.resizing()).collect()
    }

    fn cost(&self, address: &Address, work: &Work) -> Option<Vec<Charge>> {
        let (Inventory { machines, offers, managed, .. }, kind) = (self.inventory, StepKind::of(address));
        let price = |address: &Address| offers.get(address).and_then(Offer::estimate);
        let estimate = match kind {
            Some(StepKind::Machine(name)) => Some(machines.get(name).and_then(|machine| Some(&machine.observed.as_ref()?.offer.estimate))),
            Some(StepKind::Asset(Segment::Disk(_))) => Some(price(address)),
            Some(StepKind::SharedFilesystem(_) | StepKind::MountTarget(..)) => price(address).map(Some),
            Some(StepKind::ServerRuntime(_)) => self.placement.instance(address).filter(|instance| managed.contains_key(instance.name())).map(|instance| price(&instance.address())),
            Some(StepKind::Share(_)) if address.kind() == Kind::Bucket => {
                let mut hosted = self.placement.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some()).flat_map(|instance| &instance.shares);
                hosted.any(|share| share.owner == *address).then_some(None)
            }
            _ => None,
        };
        match estimate {
            Some(estimate) => charges(estimate?),
            None => (!work.has_object() || kind.is_some_and(StepKind::is_free)).then(Vec::new),
        }
    }

    // --- [SELECTION]

    fn selects(&self, address: &Address, serving: &BTreeSet<&Name>) -> bool {
        match (self.review.extent, StepKind::of(address)) {
            (Extent::Machine(cut), kind) => self.stands_on(cut, address, kind),
            (Extent::Workloads(owners), Some(StepKind::Duty(machine, _))) => owners.contains(&Address::from(StepKind::Daemons(machine))),
            (Extent::Workloads(owners), Some(StepKind::Route(host))) => owners.iter().filter_map(|owner| self.routes.get(owner)).flatten().any(|route| route.hostname == *host),
            (Extent::Workloads(owners), _) => owners.iter().any(|owner| owner.contains(address)),
            (Extent::Apps(_), _) if self.is_whole() => true,
            (Extent::Apps(_), Some(StepKind::Account)) => true,
            (Extent::Apps(_), Some(StepKind::Runtime(machine) | StepKind::MachineArtifacts(machine))) => serving.contains(machine),
            (Extent::Apps(_), Some(StepKind::Duty(machine, _))) => self.supervises(&self.placement, machine),
            (Extent::Apps(_), Some(StepKind::Cluster(cluster))) => self.placement.processes.iter().any(|run| self.includes(&run.address()) && run.on.clusters().any(|on| on.name() == cluster)),
            (Extent::Apps(_), _) => address.root().try_as_machine_ref().is_none() && (self.covers(address) || self.placement.refused.contains_key(address)),
        }
    }

    fn stands_on(&self, Cut { machine, workloads, .. }: Cut<'_>, address: &Address, kind: Option<StepKind<'_>>) -> bool {
        let is_chosen = scheduling::proxy(machine).contains(address) || workloads.iter().any(|workload| workload.contains(address));
        match kind {
            Some(StepKind::MachineArtifacts(_) | StepKind::MachineRelease(_) | StepKind::ProxyRelease(_)) => false,
            Some(StepKind::Mesh(_) | StepKind::Artifacts(_)) => true,
            Some(StepKind::Member(..) | StepKind::MemberCertificate(..)) => is_chosen,
            _ => is_chosen || self.machines_of(address).contains(machine),
        }
    }

    fn machines_of(&self, address: &Address) -> BTreeSet<Id<{ Kind::Machine }>> {
        match StepKind::of(address) {
            Some(StepKind::Asset(_) | StepKind::Attachment(_) | StepKind::AttachmentRelease(_) | StepKind::Filesystem(_)) =>
                self.environment.assets().filter(|asset| asset.address().contains(address)).filter_map(Asset::attachment).cloned().collect(),
            Some(StepKind::SharedFilesystem(filesystem) | StepKind::SharedFilesystemRelease(filesystem) | StepKind::MountTarget(filesystem, _)) =>
                self.connectivity.served_disks().filter(|(served, _)| served.id.name() == filesystem).map(|(_, disk)| disk.on.clone()).collect(),
            Some(StepKind::Volume(_)) => self.placement.on(address).machines().cloned().collect(),
            _ => address.segments().iter().find_map(Segment::try_as_machine_ref).and_then(|name| Id::try_from(name.clone()).ok()).into_iter().collect(),
        }
    }

    pub(crate) fn prepares(&self, address: &Address) -> bool {
        let machines = self.machines_of(address);
        machines.is_empty() || machines.iter().any(|on| self.prepared.contains(on.name()) || self.find::<Machine>(on).is_none())
    }

    fn is_unordered(&self, address: &Address) -> bool {
        let is_absent = |on: &Id<{ Kind::Machine }>| self.find::<Machine>(on).is_some_and(|machine| self.state.availability(machine) == Availability::Absent);
        !self.prepares(address) && self.machines_of(address).iter().all(is_absent)
    }

    fn left_out(&self, graph: &Graph<Infrastructure>, unread: &BTreeMap<Address, Obstacle>) -> BTreeMap<Address, Obstacle> {
        if !self.review.is_repair() {
            return BTreeMap::new();
        }
        let owners = graph.iter().map(|change| (owner(&change.address), change.needs().into_iter().map(owner).collect::<BTreeSet<_>>())).collect_vec();
        let is_off = |(name, machine): &(&Name, &inventory::Machine)| {
            let is_running = machine.server.as_ref().is_none_or(|server| server.observed.power == PowerState::Running);
            machine.provision == Some(Provision::Start) && !is_running && self.state.retains_work(name)
        };
        let off = self.inventory.machines.iter().filter(is_off).map(|(name, _)| (StepKind::Machine(name).into(), "is off, and a repair starts no server"));
        let away = self.placement.refused.keys().map(|address| (owner(address), "has no place")).chain(off);
        let away = away.map(|(owner, reason)| (owner, Obstacle { class: FailureClass::Unavailable, reason: reason.to_owned() }));
        let unread = away.chain(unread.iter().map(|(address, obstacle)| (owner(address), obstacle.clone()))).collect::<BTreeMap<_, _>>();
        let extend = |left: &BTreeMap<Address, Obstacle>| {
            let dependent = owners.iter().filter(|(owner, _)| !left.contains_key(owner));
            let dependent = dependent.filter_map(|(owner, needs)| needs.iter().find_map(|need| Some((owner.clone(), Obstacle { class: left.get(need)?.class, reason: format!("needs {need}") }))));
            let extended = left.clone().into_iter().chain(dependent).collect::<BTreeMap<_, _>>();
            (extended.len() > left.len()).then_some(extended)
        };
        iter::successors(Some(unread), extend).last().unwrap_or_default()
    }

    fn withheld(&self, graph: &Graph<Infrastructure>) -> BTreeMap<Address, BTreeSet<&Address>> {
        graph.iter().fold(BTreeMap::new(), |mut withheld, change| {
            let own = match self.readiness(&change.address) {
                _ if change.action == Action::Remove => None,
                Readiness::AwaitingRestore(owners) => Some(owners.iter().collect()),
                Readiness::AwaitingImports(_) | Readiness::AwaitingVersion(_) => Some(BTreeSet::new()),
                Readiness::Refused(_) | Readiness::Excluded | Readiness::Ready => None,
            };
            let owners = change.needs().into_iter().filter_map(|need| withheld.get(need)).cloned().chain(own).reduce(|owners, others| &owners | &others);
            withheld.extend(owners.map(|owners| (change.address.clone(), owners)));
            withheld
        })
    }

    fn require_continuous(&self, graph: &Graph<Infrastructure>) -> Result<(), DeploymentError> {
        let is_expected = matches!(self.review.purpose, Purpose::Rotate(Some(_)));
        let mut replaced = graph.changes().filter(|change| !is_expected && change.interruption == Interruption::Service);
        let exclusive = replaced.find(|change| matches!(&change.work, Work::Container(container) if container.declared.keep_running) && self.routes_container(&change.address));
        exclusive.map_or(Ok(()), |change| Err(refused(&change.address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources")))
    }

    // --- [CLAIMS]

    fn written(&self, change: &Change<Infrastructure>, relations: &Relations<'_>) -> Vec<Address> {
        let beside = match (StepKind::of(&change.address), &change.work) {
            (Some(StepKind::Attachment(asset @ Segment::Disk(_)) | StepKind::AttachmentRelease(asset @ Segment::Disk(_))), _) => {
                let places = relations.attachments.get(asset).into_iter().flat_map(|attachment| iter::chain(attachment.place.on(), attachment.place.left()));
                places.map(|host| StepKind::Machine(host).into()).collect()
            }
            (Some(StepKind::Membership(_, mesh)), _) => vec![StepKind::Mesh(mesh).into()],
            (_, Work::Export(export)) => vec![Address::from(&export.on)],
            (_, Work::Mesh(MeshConfiguration::Wireguard(network))) if change.action.is_change() =>
                network.members.keys().filter(|member| self.state.managed(member.name()).guards_host()).map(Address::from).collect(),
            _ => Vec::new(),
        };
        let extends = match &change.reason {
            Reason::Missing | Reason::Unrecorded | Reason::Unfinished | Reason::Adopted(_) => true,
            Reason::Declared(_) => change.work.extends(self.state.work(&change.address)),
            Reason::Drifted(_) | Reason::Undeclared | Reason::Required(_) | Reason::Stopped | Reason::Requested | Reason::Standing => false,
        };
        let extended = change.part_of.iter().filter(|whole| extends && change.action.is_change() && whole.kind() == Kind::Instance).cloned();
        let moving = change.observed.as_ref().and_then(Observed::queue).into_iter().flat_map(QueueMove::participants);
        let exchanging = moving.map(|database| self.state.services.address(&database.instance));
        beside.into_iter().chain(extended).chain(exchanging).chain([claimed(&change.address)]).collect()
    }

    fn scope(&self, graph: &Graph<Infrastructure>, relations: &Relations<'_>) -> Result<Scope, DeploymentError> {
        let is_enrolled = |machine: &Name| self.state.hosts.get(machine).is_some_and(|known| self.presented(machine).is_none_or(|presented| presented == *known));
        let enrolling = graph.iter().filter_map(|change| match StepKind::of(&change.address) {
            Some(StepKind::Runtime(machine)) if !is_enrolled(machine) => Some(StepKind::Machine(machine).into()),
            _ => None,
        });
        let widened = self.inventory.mesh.as_ref().filter(|mesh| mesh.widens(&self.connectivity)).map(|mesh| StepKind::Mesh(&mesh.id).into());
        let written = writes(graph).flat_map(|change| self.written(change, relations)).chain(enrolling).chain(widened).collect::<BTreeSet<_>>();
        let cut = self.review.machine();
        cut.map_or(Ok(()), |cut| cut.require_claimed(&written))?;

        let is_switched = matches!(&self.state.copy, Some(DataCopy::Published(published)) if self.review.original.is_some_and(|original| original.schedules != published.schedules.is_some()));
        let now = Timestamp::now();
        let mut certified = writes(graph).filter_map(|change| self.certificates.get(&change.address));
        let is_restated = self.state.key().is_none()
            || self.state.declared.as_deref() != Some(&self.state.declaration(self.environment))
            || is_switched
            || self.copying().is_some()
            || certified.any(|entity| !self.state.permits(entity, now));
        let restated = (cut.is_none() && is_restated).then(environment_address);
        let apps = self.deployed().map(|app| &app.id).chain(&self.apps).map(Address::from);
        let servers = self.placement.resources.instances.iter().filter(|instance| instance.category != ServiceKind::ReverseProxy).map(Instance::address).filter(|address| self.includes(address));
        let borrowing = self.grants.borrowing_programs().filter(|program| self.includes(program)).cloned();
        let selected = apps.chain(servers).chain(borrowing).filter(|address| cut.is_none_or(|cut| cut.scope.writes(address)));
        let shared = [environment_address(), Segment::Artifacts.into(), StepKind::DataCopy.into()];
        Ok(Scope::write(written).writing(selected.chain(restated)).reading(graph.iter().map(|change| change.address.clone()).chain(shared)))
    }

    // --- [READINESS]

    pub(crate) fn includes(&self, address: &Address) -> bool { self.planner.includes(&self.placement, address) }

    pub(crate) fn readiness(&self, address: &Address) -> Readiness<'_> {
        let missing = if address.kind() == Kind::Artifacts { self.missing.get(address) } else { self.missing.get(&owner(address)) };
        match (self.awaited_data(address), missing, self.refusals.of(address)) {
            (Some(owners), ..) => Readiness::AwaitingRestore(owners),
            (None, Some(imports), _) => Readiness::AwaitingImports(imports),
            (None, None, Some(obstacle)) => Readiness::Refused(&obstacle.reason),
            (None, None, None) if let Some(volume) = self.awaited_version(address) => Readiness::AwaitingVersion(volume),
            (None, None, None) if self.includes(address) => Readiness::Ready,
            (None, None, None) => Readiness::Excluded,
        }
    }

    fn awaited_version(&self, address: &Address) -> Option<&'plan Id<{ Kind::Volume }>> {
        let placement = &self.assignment.placement;
        versions::awaited(&placement.resources.volumes, Some(self.state), placement.container(address)?.mounts.values())
    }

    pub(crate) fn replicates(&self, address: &Address) -> bool {
        self.placement.instance(address).is_some_and(|instance| self.review.restates() && self.includes(&instance.address()) && self.state.is_replicated(instance))
    }

    fn starts_later(&self, workload: &Address) -> bool {
        let owner = owner(workload);
        let runs = || [owner.child(Segment::Release), owner.clone()].iter().any(|address| self.state.record(address).is_some_and(|record| !record.is_vacant()));
        self.awaited_data(workload).is_some() || self.missing.contains_key(&owner) && !runs()
    }

    fn awaited_data(&self, address: &Address) -> Option<&BTreeSet<Address>> { self.waiting.get(&writers::of(&owner(address))?) }

    fn covers(&self, address: &Address) -> bool { address.ancestors().any(|above| self.includes(&above)) }

    pub(crate) fn includes_placed(&self, address: &Address) -> bool { address.ancestors().any(|above| self.placement.selection.role(&above).is_some()) }

    pub(crate) fn is_complete(&self) -> bool { self.is_whole() && self.waiting.is_empty() && self.placement.refused.is_empty() && !self.inventory.is_partial() }

    // --- [MACHINES]

    fn hosts(&self) -> impl Iterator<Item = &'plan Name> { self.prepared.iter().copied() }

    pub(crate) fn way<'host>(&'host self, host: &'host Name) -> impl Iterator<Item = &'host Name> {
        iter::successors(Some(host), move |host| self.find::<Machine>(*host)?.connection.jump.as_ref().map(Id::name))
    }

    fn presented(&self, machine: &Name) -> Option<String> { self.machines.get(machine)?.connection.host_key().to_openssh().ok() }

    fn observed(&self, machine: &Name) -> Option<&'plan Observation> { self.assignment.machines.get(machine)?.containers() }

    pub(crate) fn is_known(&self, name: &Name) -> bool {
        self.machines.contains_key(name) && self.inventory.machines.get(name).is_some_and(|machine| machine.provision.is_none() && machine.host.is_some())
    }

    pub(crate) fn leaving(&self) -> BTreeSet<Name> {
        let recorded = self.state.entered().map(|(machine, _)| machine).collect::<BTreeSet<_>>();
        let is_entrance = |labels: Option<&HashMap<String, String>>| self.project.owns(labels) && matches!(Component::read(labels), Some(Component::Ingress | Component::Tunnel(_)));
        let labels = |observed: &'plan Observation| observed.listed.iter().map(|listed| listed.labels.as_ref()).chain(observed.volumes.iter().map(|volume| Some(&volume.labels)));
        let serves = |name: &Name| self.observed(name).into_iter().flat_map(labels).any(is_entrance);
        let is_entered = |name: &Name| !self.placement.routes.is_empty() && self.entrances.contains(name);
        self.hosts().filter(|name| !is_entered(name) && (recorded.contains(*name) || serves(name))).cloned().collect()
    }

    // --- [WORKLOADS]

    pub(crate) fn routes_container(&self, owner: &Address) -> bool { self.placement.is_routed(owner) || self.state.publication(owner).is_some() }

    pub(crate) fn placed(&self, address: &Address) -> Vec<(&'plan Name, String)> {
        let Assignment { planner, placement, .. } = self.assignment;
        let containers = planner.expected(placement).filter(|container| container.owner == *address);
        containers.map(|container| (container.machine.name(), container.name)).collect()
    }

    pub(crate) fn unclaimed(&self, machine: &Name) -> BTreeMap<&str, Storage<'_>> {
        let is_ours = |container: &&Container| {
            let labels = container.labels();
            self.project.owns(labels) && [Label::Session, Label::Manager].into_iter().all(|label| labelled(labels, label).is_none())
        };
        let needed = self.needed_units(machine);
        let ours = self.observed(machine).into_iter().flat_map(|observed| observed.containers.iter().filter(is_ours).map(move |container| (container.name.as_str(), observed.storage(container))));
        ours.filter(|(name, _)| !needed.contains(*name)).collect()
    }

    fn leaves(&self, address: &Address) -> bool {
        let is_moved = self.works.contains_key(address) || self.placement.dependencies.declares(address);
        !is_moved && !self.keeps(address) && (self.includes(address) || address.segments().len() > 1 && self.is_whole())
    }

    pub(crate) fn keeps(&self, address: &Address) -> bool { !self.placement.dependencies.declares(address) && self.state.protection(address).is_some() }

    pub(crate) fn kept_units(&self) -> &BTreeSet<String> { self.kept.get_or_init(|| self.units_beside(&self.inventory.exchange.awaited())) }

    pub(crate) fn units_beside(&self, awaited: &BTreeSet<Name>) -> BTreeSet<String> { self.state.kept_units(&self.project, awaited, |address| self.placement.dependencies.declares(address)) }

    pub(crate) fn running_apps(&self) -> &BTreeMap<Name, BTreeSet<Name>> {
        self.running.get_or_init(|| {
            let listed = self.machines.iter().filter_map(|(on, reached)| Some((on, &reached.containers()?.listed))).flat_map(|(on, listed)| listed.iter().map(move |listed| (on, listed)));
            let running = listed.filter(|(_, listed)| self.project.runs_currently(listed));
            grouped(running.filter_map(|(on, listed)| Some((self.current(Component::read(listed.labels.as_ref())?.app()?.clone()), [on.clone()]))))
        })
    }

    pub(crate) fn current(&self, app: Name) -> Name {
        let current = self.renames.current(&Segment::App(app.clone()).into());
        current.root().try_as_app_ref().cloned().unwrap_or(app)
    }

    pub(crate) fn undeclared(&self) -> BTreeSet<Name> {
        if !self.is_complete() {
            return BTreeSet::new();
        }
        let deployed = self.deployed().map(|app| app.id.name()).collect::<BTreeSet<_>>();
        let recorded = self.state.apps().filter(|(_, record)| !record.is_vacant()).map(|(app, _)| app.name().clone());
        self.running_apps().keys().cloned().chain(recorded).filter(|name| !(deployed.contains(name) || self.is_kept(&Segment::App(name.clone()).into()))).collect()
    }

    fn is_kept(&self, owner: &Address) -> bool {
        let release = (owner.kind() == Kind::App).then(|| owner.child(Segment::Release));
        self.left_alone.contains(owner) || self.state.protection(release.as_ref().unwrap_or(owner)).is_some()
    }

    pub(crate) fn deployed(&self) -> impl Iterator<Item = &'plan App> { self.assignment.planner.deployed(&self.assignment.placement) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn charges(estimate: &Estimate) -> Option<Vec<Charge>> {
    let parts = estimate.is_complete().then_some(&estimate.prices)?.iter().map(|price| {
        let (amount, per) = price.unit_price()?;
        Some(Charge { amount, currency: price.currency().to_string(), per: Some(per), by_use: price.is_metered() })
    });
    parts.collect()
}

fn owner(address: &Address) -> Address {
    let is_shared = matches!(StepKind::of(address), Some(StepKind::Share(_) | StepKind::Queue(_)));
    match address.root() {
        root @ (Segment::App(_) | Segment::Container(_) | Segment::Instance(_)) if !is_shared => root.clone().into(),
        _ => address.clone(),
    }
}

const fn retires(change: &Change<Infrastructure>) -> bool {
    match change.action {
        Action::Remove => true,
        Action::Update | Action::Replace => matches!(change.work, Work::Release(_) | Work::Container(_) | Work::Server(_)),
        Action::Create | Action::Adopt | Action::Read | Action::Run | Action::Keep | Action::Check => false,
    }
}

impl Operator<'_> {
    pub(crate) async fn claimed_as_planned<T>(&self, scope: Scope, command: impl Display, mut work: impl AsyncFnMut(&Claimed<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let mut missing = BTreeSet::new();
        loop {
            let worked = self.claimed(scope.clone().writing(&missing), &command, async |claimed| work(claimed).await).await;
            let unclaimed = worked.as_ref().err().and_then(|failure| failure.find::<Unclaimed>()).filter(|unclaimed| !unclaimed.missing.is_subset(&missing));
            match unclaimed.map(|unclaimed| unclaimed.missing.clone()) {
                Some(further) => missing.extend(further),
                None => break worked,
            }
        }
    }
}

impl Planner<'_> {
    pub(crate) fn includes(&self, placement: &Placement, address: &Address) -> bool {
        let requested = |owners: &BTreeSet<Address>| match writers::of(address) {
            Some(owner) => owners.contains(&owner),
            None => owners.iter().any(|owner| writers::of(owner).is_some()),
        };
        let is_selected = || self.is_whole() || placement.selection.includes(address) && self.review.workloads().is_none_or(requested);
        !self.left_alone.contains(&owner(address)) && is_selected()
    }

    pub(crate) fn serves(&self, placement: &Placement, machine: &Name) -> bool {
        let hosted = placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(machine)).flat_map(|instance| &instance.shares).map(|share| &share.owner);
        let relayed = placement.relays.iter().filter(|(_, on)| on.contains(machine)).map(|(database, _)| database);
        self.is_whole()
            || self.review.workloads().is_some_and(|owners| owners.contains(&Address::from(StepKind::Daemons(machine))))
            || self.review.machine().is_some_and(|cut| cut.machine.name() == machine)
            || hosted.chain(relayed).any(|owner| self.includes(placement, owner))
    }

    pub(crate) fn supervises(&self, placement: &Placement, machine: &Name) -> bool {
        let daemons = placement.resources.daemons.iter().map(|daemon| Address::from(&daemon.id));
        let containers = placement.resources.containers.iter().filter(|container| container.keep.live.is_some()).map(|container| Address::from(&container.id));
        let processes = placement.processes.iter().filter(|run| run.keep.live.is_some()).map(Run::address);
        let routed = placement.routes.iter().filter_map(|route| route.route.target.declared()).cloned();
        let is_selected = |program: &Address| self.includes(placement, &claimed(program));
        let runs_here = |program: &Address| placement.on(program).machines().any(|on| on.name() == machine);
        self.serves(placement, machine)
            || placement.entrances.contains(machine) && routed.clone().any(|target| is_selected(&target))
            || daemons.chain(containers).chain(processes).chain(routed).any(|program| is_selected(&program) && runs_here(&program))
    }
}
