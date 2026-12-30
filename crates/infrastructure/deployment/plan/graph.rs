use core::{convert::identity, iter};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use itertools::{Either, Itertools};
use jiff::Timestamp;
use nonempty_collections::nebts;
use zirbana::machine::assets::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Renames, Segment};
use zirbana::route::Addressed;
use zirbana::{app::App, errors::grouped, hosting::ServiceKind};
use zirbana_compute::machines::PowerState;
use zirbana_costs::prices::Estimate;
use zirbana_docker::Label;
use zirbana_docker::containers::Container;
use zirbana_docker::projects::{Observation, Storage};
use zirbana_placement::resources::Resources;
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_placement::{placement::Placement, scheduling, selection::Role};
use zirbana_provisioning::errors::Pending;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason};
use zirbana_state::Scope;

use self::declarations::Obsolete;
use self::relations::Relations;
use crate::application::application;
use crate::application::observation::expected;
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredChange, Reconciliation, machine_address, protected, writes};
use crate::containers::volumes::versions;
use crate::continuity::{lost_machine, replacement};
use crate::errors::refused;
use crate::grants::imports::MissingImport;
use crate::host::ownership::{Component, labelled};
use crate::machines::configuration;
use crate::machines::hosts::{Provision, Reached};
use crate::network::Topology;
use crate::network::certificates::EndEntity;
use crate::network::connectivity::Connectivity;
use crate::network::ingress::{entrances, routed, served};
use crate::plan::inventory::{self, Inventory, Unresolved};
use crate::plan::{Cut, Planner, Review};
use crate::state::copies::DataCopy;
use crate::state::release::Contents;
use crate::state::work::meshes::MeshConfiguration;
use crate::state::work::observed::{self, Observed, QueueMove};
use crate::state::work::{Infrastructure, Work};
use crate::state::{Snapshot, claimed, environment_address, environment_scope};
use crate::{DeploymentError, FailureClass};

// --- [MODULES] -------------------------------------------------------------------------

mod declarations;
mod relations;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug)]
pub(crate) struct Proposed {
    pub graph: Graph<Infrastructure>,
    pub scope: Scope,
    pub refusals: Refusals,
    pub awaiting_restore: BTreeMap<Address, BTreeSet<Address>>,
}

#[derive(Debug, Default, derive_more::Deref)]
pub(crate) struct Refusals(BTreeMap<Address, (FailureClass, String)>);

impl Refusals {
    pub(crate) fn of(&self, address: &Address) -> Option<(FailureClass, &str)> { self.0.get(address).or_else(|| self.0.get(&owner(address))).map(|(class, reason)| (*class, reason.as_str())) }
}

#[derive(Debug, thiserror::Error)]
#[error("a change of {machine} also writes {}", missing.iter().format(", "))]
pub(crate) struct Unclaimed {
    machine: Id<{ Kind::Machine }>,
    pub missing: BTreeSet<Address>,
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
    AwaitingImports(&'plan BTreeSet<MissingImport>),
    AwaitingVersion(&'plan Id<{ Kind::Volume }>),
    Refused(&'plan str),
    Excluded,
    Ready,
}

#[derive(derive_more::Deref)]
pub(crate) struct Assignment<'project> {
    #[deref]
    pub planner: Planner<'project>,
    pub placement: Placement,
    pub machines: BTreeMap<Name, Reached>,
    pub works: BTreeMap<Address, Work>,
    pub contents: BTreeMap<Name, Contents>,
    pub external: Vec<DesiredChange>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Planning<'plan> {
    #[deref]
    assignment: &'plan Assignment<'plan>,
    pub topology: Topology<'plan>,
    pub inventory: &'plan Inventory,
    pub state: &'plan Snapshot,
    pub connectivity: Connectivity<'plan>,
    pub certificates: BTreeMap<Address, EndEntity>,
    pub renames: Renames,
    pub entrances: BTreeSet<Id<{ Kind::Machine }>>,
    pub routes: BTreeMap<Address, Vec<&'plan Addressed>>,
    pub waiting: BTreeMap<Address, BTreeSet<Address>>,
    pub missing: BTreeMap<Address, BTreeSet<MissingImport>>,
    refusals: &'plan Refusals,
    prepared: BTreeSet<&'plan Name>,
    kept: OnceLock<BTreeSet<String>>,
    running: OnceLock<BTreeMap<Name, BTreeSet<Name>>>,
}

impl<'plan> Planning<'plan> {
    pub(crate) fn new(assignment: &'plan Assignment<'plan>, inventory: &'plan Inventory, state: &'plan Snapshot, refusals: &'plan Refusals) -> Self {
        let connectivity = Connectivity::new((assignment.operator.document, assignment.named, &assignment.operator.project), (&assignment.placement, state, inventory), |_| None);
        let prepared = assignment.named.machines.iter().filter(|machine| match assignment.review.machine() {
            Some(cut) => machine.id == *cut.machine,
            None => state.availability(machine).retains_work(),
        });
        let certificates = connectivity.end_entities();
        Self {
            assignment,
            topology: assignment.operator.topology(assignment.named, assignment.named.public_ingress(&assignment.placement.routes)),
            inventory,
            state,
            connectivity,
            certificates,
            renames: assignment.operator.document.renames(Some(assignment.named)),
            entrances: entrances(&assignment.placement, state),
            routes: routed(&assignment.placement),
            waiting: replacement::writers(state, &assignment.placement.dependencies),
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
        let declared = [self.infrastructure()?, self.machines(), self.clusters(), self.meshes(), self.certificates(), self.workloads(), self.traffic(&obsolete), self.releases(&obsolete)]
            .into_iter()
            .flatten()
            .chain(external)
            .filter(|change| change.part_of.iter().chain([&change.address]).all(|address| self.prepares(address)));
        let unread = self.inventory.unresolved().filter_map(|Unresolved { address, class, reason }| Some((address?, class, reason))).flat_map(|(address, class, reason)| {
            let holding = match address.segments() {
                [Segment::Machine(name), Segment::Daemon(_)] => vec![machine_address(name, Some(Segment::Daemons))],
                [Segment::Route(host)] if class == FailureClass::Refused =>
                    self.routes.iter().filter(|(_, routes)| routes.iter().any(|routed| routed.hostname == *host)).map(|(owner, _)| owner.clone()).collect(),
                _ => Vec::new(),
            };
            if holding.is_empty() { vec![(address, [(class, reason)])] } else { holding.into_iter().map(|held| (held, [(class, format!("{address}: {reason}"))])).collect() }
        });
        let unread = grouped::<_, _, Vec<_>>(unread).into_iter().map(|(subject, told)| {
            let (classes, reasons): (Vec<_>, Vec<_>) = told.into_iter().unzip();
            (subject, (classes.into_iter().max().unwrap_or(FailureClass::Unavailable), reasons.join("\n")))
        });
        let unread = unread.collect::<BTreeMap<_, _>>();
        let observations = self.observations(&obsolete);
        let reconciliation = Reconciliation {
            state: self.state,
            observations: &observations,
            protected: protected(self.operator.document, Some(self.named)),
            refusals: unread.iter().map(|(subject, (_, reason))| (subject.clone(), reason.clone())).collect(),
        };
        let stays = |address: &Address| match address.segments() {
            [Segment::Network(_) | Segment::Machine(_), Segment::Ingress] | [Segment::Machine(_), Segment::Daemon(_)] | [.., Segment::RouteTable] => false,
            [Segment::Mesh(_)] => self.review.machine().is_none() && !self.covers(address),
            _ => !self.covers(address),
        };
        let ordered = |change: &DesiredChange, declared: &BTreeMap<_, _>| relations.ordered(change, declared);
        let graph = reconciliation.graph(self.named.id.name(), declared, ordered, stays, |address| self.estimates(address), identity)?;
        let running = self.running_apps().iter().filter(|(name, _)| self.includes(&Segment::App((*name).clone()).into())).flat_map(|(_, on)| on);
        let placed = self.placement.processes.iter().filter(|run| self.includes(&(&run.process.app).into())).flat_map(|run| run.on.hosts()).map(Id::name).filter(|on| self.prepared.contains(on));
        let serving = running.chain(placed).chain(relations.started.values()).collect::<BTreeSet<_>>();
        let is_retiring = graph.changes().any(retires);
        let (graph, _) = graph.select(|change| match change.address.segments() {
            [Segment::Machine(_), Segment::Artifacts] if !is_retiring => false,
            _ => self.selects(&change.address, &serving),
        });
        let left = self.left_out(&graph, &unread);
        let (graph, _) = graph.select(|change| !left.contains_key(&owner(&change.address)));
        let awaiting_restore = withheld(&graph, |address| self.awaited_data(address).into_iter().flatten().cloned().collect());
        let awaiting_imports = withheld(&graph, |address| match self.readiness(address) {
            Readiness::AwaitingImports(imports) => imports.iter().collect(),
            Readiness::AwaitingRestore(_) | Readiness::AwaitingVersion(_) | Readiness::Refused(_) | Readiness::Excluded | Readiness::Ready => BTreeSet::new(),
        });
        let awaiting_version = withheld(&graph, |address| if let Readiness::AwaitingVersion(volume) = self.readiness(address) { BTreeSet::from([volume]) } else { BTreeSet::new() });
        let (graph, _) = graph.select(|change| !(awaiting_restore.contains_key(&change.address) || awaiting_imports.contains_key(&change.address) || awaiting_version.contains_key(&change.address)));
        self.require_continuous(&graph)?;
        let refusals = unread.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).chain(left).collect();
        let pauses = self.review.restates() && !lost_machine::Awaited::of(self.state).is_empty();
        let written = writes(&graph).filter_map(|change| change.address.root().try_as_machine_ref()).chain(serving).collect::<BTreeSet<_>>();
        let idle = self.named.machines.iter().filter(|machine| machine.pool.is_some() && !written.contains(machine.id.name())).map(|machine| &machine.id);
        let scope = if self.is_whole() || pauses { environment_scope().except(idle) } else { self.scope(&graph, &relations)? };
        Ok(Proposed { graph, scope, refusals: Refusals(refusals), awaiting_restore })
    }

    fn observations(&self, obsolete: &Obsolete<'_>) -> BTreeMap<Address, ResourceObservation> {
        let interrupted = self.state.resources().filter_map(|address| Some((address.clone(), ResourceObservation::from(ObservedState::Differs(nebts! { self.interrupted(address)?.to_owned() })))));
        let removing = obsolete.containers.iter().map(|(name, containers)| {
            let data = if containers.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
            let owned = |paths: &BTreeSet<&str>| paths.iter().map(|&path| path.to_owned()).collect();
            let containers = containers.iter().map(|(&container, Storage { kept, removed })| (container.to_owned(), observed::Storage { kept: owned(kept), removed: owned(removed) }));
            let observed = Some(Observed::Undeclared(containers.collect()));
            (machine_address(name, Some(Segment::Release)), ResourceObservation { effects: Some((Interruption::Service, data)), observed, ..ObservedState::Current.into() })
        });
        let closing = self.closing(obsolete).map(|entrance| {
            let observed = Some(Observed::Entrance { hostnames: obsolete.hostnames.iter().map(|&host| host.clone()).collect() });
            (entrance, ResourceObservation { effects: Some((Interruption::None, DataEffect::None)), observed, ..ObservedState::Current.into() })
        });
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let copied = shares.filter(|share| self.inventory.copies.contains_key(&share.owner)).filter_map(|share| {
            let ShareKind::Database { structure, .. } = &share.kind else { return None };
            let schema = observed::Schema::Follows(Segment::Backup.into());
            Some((share.owner.clone(), ResourceObservation { effects: Some(schema.effects(structure.as_ref())), observed: Some(schema.into()), ..ObservedState::Absent.into() }))
        });
        let shown = self.connectivity.hosts.hosts().flat_map(|host| &host.interfaces).filter_map(|interface| interface.attachment.address).collect::<BTreeSet<_>>();
        let joined = self.state.memberships().flat_map(|(.., joined)| joined.membership.addresses.iter().copied()).collect::<BTreeSet<_>>();
        let former = &joined - &shown;
        let moving = self
            .state
            .callers_through(|_, address| former.contains(address))
            .into_iter()
            .map(|caller| (caller.clone(), ResourceObservation::from(ObservedState::Differs(nebts! { "path".to_owned() }))));
        let now = Timestamp::now();
        let certified = self.certificates.iter().map(|(address, entity)| (address.clone(), ResourceObservation::from(self.state.observe_certificate(address, entity, now))));
        let read = self.inventory.observations.iter().map(|(address, observation)| (address.clone(), observation.clone()));
        read.chain(moving).chain(interrupted).chain(removing).chain(closing).chain(copied).chain(certified).chain(self.resizing()).collect()
    }

    fn interrupted(&self, address: &Address) -> Option<&'static str> {
        let is_registered = crate::application::workloads::recorded(self.state, address);
        let is_restored = self.review.recovery().zip(replacement::writer(address)).is_some_and(|(owners, owner)| owners.contains(&owner));
        match address.segments() {
            _ if is_restored && is_registered => Some("data"),
            [_, Segment::Attachment, Segment::Release] => Some("attachment"),
            _ => None,
        }
    }

    fn estimates(&self, address: &Address) -> Vec<Option<&'plan Estimate>> {
        match address.segments() {
            [Segment::Machine(name)] => match self.inventory.machines.get(name).and_then(|machine| machine.observed.as_ref()) {
                Some(offering) => offering.estimates().map(Some).collect(),
                None => vec![None],
            },
            [Segment::Disk(name)] => vec![self.inventory.disks.get(name)],
            [Segment::SharedFilesystem(_)] | [Segment::SharedFilesystem(_), Segment::Subnet(_)] => self.inventory.filesystems.get(address).map(Some).into_iter().collect(),
            [Segment::Instance(_), Segment::Runtime] => {
                let name = self.placement.instance(address).map(Instance::name).filter(|name| self.inventory.managed.contains_key(*name));
                name.map(|name| self.inventory.databases.get(name).map(|offer| &offer.estimate)).into_iter().collect()
            }
            [.., Segment::Bucket(_)] => {
                let hosted = self.placement.resources.instances.iter().filter(|instance| instance.hosting.provider().is_some());
                hosted.flat_map(|instance| &instance.shares).filter(|share| share.owner == *address).map(|_| None).collect()
            }
            _ => Vec::new(),
        }
    }

    fn selects(&self, address: &Address, serving: &BTreeSet<&Name>) -> bool {
        match (self.review.recovery(), address.segments()) {
            _ if let Some(cut) = self.review.machine() => self.stands_on(cut, address),
            (Some(owners), [Segment::Machine(machine), Segment::Daemon(_)]) => owners.contains(&machine_address(machine, Some(Segment::Daemons))),
            (Some(owners), [Segment::Route(host)]) => owners.iter().filter_map(|owner| self.routes.get(owner)).flatten().any(|route| route.hostname == *host),
            (Some(owners), _) => owners.iter().any(|owner| owner.contains(address)),
            (None, _) if self.is_whole() => true,
            (None, [Segment::Machine(name), Segment::Runtime | Segment::Artifacts]) => serving.contains(name),
            (None, [Segment::Machine(name), Segment::Daemon(_)]) => self.supervises(&self.placement, name),
            (None, [Segment::Machine(_), ..]) => false,
            (None, [Segment::Ingress, Segment::Certificate]) => true,
            (None, [Segment::Cluster(name)]) =>
                self.placement.processes.iter().any(|run| self.includes(&(&run.process).into()) && run.on.targets().any(|(on, _)| on.try_as_cluster_ref().is_some_and(|on| on.name() == name))),
            (None, _) => self.covers(address) || self.placement.refused.contains_key(address),
        }
    }

    fn stands_on(&self, Cut { machine, workloads, .. }: Cut<'_>, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(_), Segment::Artifacts | Segment::Release] | [Segment::Machine(_), Segment::Ingress, Segment::Release] => false,
            [Segment::Machine(name), ..] => name == machine.name(),
            [Segment::Mesh(_)] | [Segment::App(_), Segment::Artifacts] => true,
            [Segment::Address(_) | Segment::Disk(_), ..] => self.named.assets().any(|asset| asset.address().contains(address) && asset.attachment() == Some(machine)),
            [Segment::SharedFilesystem(_) | Segment::Volume(_), Segment::Machine(on), ..] => on == machine.name(),
            [Segment::SharedFilesystem(_), ..] => self.file_server(address) == Some(machine),
            [Segment::Volume(_)] => {
                let mut volumes = self.placement.resources.volumes.iter().filter(|volume| Address::from(&volume.id) == *address);
                volumes.any(|volume| volume.on.iter().filter_map(ComputeTarget::try_as_machine_ref).any(|on| on == machine))
            }
            _ => scheduling::proxy(machine).contains(address) || workloads.iter().any(|workload| workload.contains(address)),
        }
    }

    fn left_out(&self, graph: &Graph<Infrastructure>, refusals: &BTreeMap<Address, (FailureClass, String)>) -> BTreeMap<Address, (FailureClass, String)> {
        let Review::Repair(_) = self.review else { return BTreeMap::new() };
        let owners = graph.iter().map(|change| (owner(&change.address), change.needs().into_iter().map(owner).collect::<BTreeSet<_>>())).collect_vec();
        let unplaced = self.placement.refused.keys().map(|address| (owner(address), (FailureClass::Unavailable, "has no place".to_owned())));
        let is_off = |(name, machine): &(&Name, &inventory::Machine)| {
            let is_running = machine.server.as_ref().is_none_or(|server| server.observed.power == PowerState::Running);
            machine.provision == Some(Provision::Start) && !is_running && self.state.retains_work(name)
        };
        let off = self.inventory.machines.iter().filter(is_off).map(|(name, _)| (machine_address(name, None), (FailureClass::Unavailable, "is off, and a repair starts no server".to_owned())));
        let unread = unplaced.chain(off).chain(refusals.iter().map(|(address, reason)| (owner(address), reason.clone()))).collect::<BTreeMap<_, _>>();
        let extend = |left: &BTreeMap<Address, (FailureClass, String)>| {
            let dependent = owners.iter().filter(|(owner, _)| !left.contains_key(owner));
            let dependent = dependent.filter_map(|(owner, needs)| needs.iter().find_map(|need| Some((owner.clone(), (left.get(need)?.0, format!("needs {need}"))))));
            let extended = left.clone().into_iter().chain(dependent).collect::<BTreeMap<_, _>>();
            (extended.len() > left.len()).then_some(extended)
        };
        iter::successors(Some(unread), extend).last().unwrap_or_default()
    }

    fn require_continuous(&self, graph: &Graph<Infrastructure>) -> Result<(), DeploymentError> {
        let mut replaced = graph.changes().filter(|change| change.interruption == Interruption::Service && self.review.expected().is_none());
        let exclusive = replaced.find(|change| matches!(&change.work, Work::Container(container) if container.keep_running) && self.routes_container(&change.address));
        exclusive.map_or(Ok(()), |change| Err(refused(&change.address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources")))
    }

    fn scope(&self, graph: &Graph<Infrastructure>, relations: &Relations<'_>) -> Result<Scope, DeploymentError> {
        let extends = |change: &&Change<Infrastructure>| match &change.reason {
            Reason::Missing | Reason::Unrecorded | Reason::Unfinished | Reason::Adopted(_) => true,
            Reason::Declared(_) => change.work.extends(self.state.work(&change.address)),
            Reason::Drifted(_) | Reason::Undeclared | Reason::Required(_) | Reason::Stopped | Reason::Requested | Reason::Standing => false,
        };
        let changed = writes(graph).map(|change| claimed(&change.address));
        let attaching = writes(graph)
            .filter_map(|change| match change.address.segments() {
                [disk @ Segment::Disk(_), Segment::Attachment, ..] => relations.attachments.get(disk),
                _ => None,
            })
            .flat_map(|attachment| attachment.place.on().into_iter().chain(attachment.place.left()))
            .map(|host| machine_address(host, None));
        let serving = writes(graph).filter_map(|change| if let Work::Export(export) = &change.work { Some(Address::from(&export.on)) } else { None });
        let exchanging = writes(graph).filter_map(|change| change.observed.as_ref()?.queue()).flat_map(QueueMove::participants).map(|database| self.state.services.address(&database.instance));
        let extended = graph.changes().filter(extends).filter_map(|change| change.part_of.clone()).filter(|whole| whole.kind() == Kind::Instance);
        let apps = self.deployed().map(|app| &app.id).chain(&self.apps).map(Address::from);
        let servers = self.placement.resources.instances.iter().filter(|instance| instance.category != ServiceKind::ReverseProxy).map(Instance::address).filter(|address| self.includes(address));
        let is_enrolled = |name: &Name| self.state.hosts.get(name).is_some_and(|known| self.presented(name).is_none_or(|presented| presented == *known));
        let enrolling = graph.iter().filter_map(|change| match change.address.segments() {
            [Segment::Machine(name), Segment::Runtime] if !is_enrolled(name) => Some(machine_address(name, None)),
            _ => None,
        });
        let is_restated = self.state.key().is_none() || self.state.declared.as_deref() != Some(&self.state.declaration(self.named));
        let is_switched = matches!(&self.state.copy, Some(DataCopy::Published(published)) if self.review.original().is_some_and(|original| original.schedules != published.schedules.is_some()));
        let (now, mut certified) = (Timestamp::now(), writes(graph).filter_map(|change| self.certificates.get(&change.address)));
        let is_restated = is_restated || is_switched || self.copying().is_some() || certified.any(|entity| !self.state.permits(entity, now));
        let widened = self.inventory.mesh.as_ref().filter(|mesh| mesh.widens(&self.connectivity)).map(|mesh| Segment::Mesh(mesh.id).into());
        let joined = writes(graph).filter_map(|change| if let [Segment::Machine(_), mesh @ Segment::Mesh(_)] = change.address.segments() { Some(mesh.clone().into()) } else { None });
        let dialed = graph.changes().filter_map(|change| if let Work::Mesh(MeshConfiguration::Wireguard(network)) = &change.work { Some(network) } else { None });
        let dialed = dialed.flat_map(|network| network.members.keys()).filter(|member| configuration::managed(self.state, member.name()).guards_host()).map(Address::from);
        let written = changed.chain(attaching).chain(serving).chain(exchanging).chain(extended).chain(widened).chain(joined).chain(dialed).chain(enrolling).collect::<BTreeSet<_>>();
        let borrowing = self.planner.grants.borrowing_programs().filter(|program| self.includes(program)).cloned();
        let selected = apps.chain(servers).chain(borrowing);
        let selected = match self.review.machine() {
            Some(cut) => {
                cut.require_claimed(&written)?;
                Either::Left(selected.filter(move |address| cut.scope.writes(address)))
            }
            None => Either::Right(selected.chain(is_restated.then(environment_address))),
        };
        Ok(Scope::write(written).writing(selected).reading(graph.iter().map(|change| change.address.clone()).chain([environment_address(), Segment::Artifacts.into(), Segment::Backup.into()])))
    }

    // --- [FACTS]

    pub(crate) fn includes(&self, address: &Address) -> bool { self.planner.includes(&self.placement, address) }

    pub(crate) fn readiness(&self, address: &Address) -> Readiness<'_> {
        let missing = if address.kind() == Kind::Artifacts { self.missing.get(address) } else { self.missing.get(&owner(address)) };
        match (self.awaited_data(address), missing, self.refusals.of(address)) {
            (Some(owners), ..) => Readiness::AwaitingRestore(owners),
            (None, Some(imports), _) => Readiness::AwaitingImports(imports),
            (None, None, Some((_, reason))) => Readiness::Refused(reason),
            (None, None, None) if let Some(volume) = self.awaited_version(address) => Readiness::AwaitingVersion(volume),
            (None, None, None) if self.includes(address) => Readiness::Ready,
            (None, None, None) => Readiness::Excluded,
        }
    }

    fn awaited_version(&self, address: &Address) -> Option<&'plan Id<{ Kind::Volume }>> {
        let Resources { containers, volumes, .. } = &self.assignment.placement.resources;
        let container = containers.iter().find(|container| Address::from(&container.id) == *address)?;
        versions::awaited(volumes, Some(self.state), container.mounts.values())
    }

    pub(crate) fn replicates(&self, address: &Address) -> bool {
        let is_whole = self.review.machine().is_none() && self.review.recovery().is_none();
        self.placement.instance(address).is_some_and(|instance| is_whole && self.includes(&instance.address()) && self.state.is_replicated(instance))
    }

    fn starts_later(&self, workload: &Address) -> bool {
        let owner = owner(workload);
        let runs = || [owner.child(Segment::Release), owner.clone()].iter().any(|address| self.state.record(address).is_some_and(|record| !record.is_vacant()));
        self.awaited_data(workload).is_some() || self.missing.contains_key(&owner) && !runs()
    }

    fn awaited_data(&self, address: &Address) -> Option<&BTreeSet<Address>> { self.waiting.get(&replacement::writer(&owner(address))?) }

    fn covers(&self, address: &Address) -> bool { address.ancestors().any(|above| self.includes(&above)) }

    pub(crate) fn includes_placed(&self, address: &Address) -> bool { address.ancestors().any(|above| self.placement.selection.role(&above).is_some()) }

    pub(crate) fn is_complete(&self) -> bool { self.is_whole() && self.waiting.is_empty() && self.placement.refused.is_empty() && !self.inventory.is_partial() }

    fn hosts(&self) -> impl Iterator<Item = &'plan Name> { self.prepared.iter().copied() }

    pub(crate) fn prepares(&self, address: &Address) -> bool {
        match address.segments() {
            [Segment::Machine(name), ..] | [Segment::Instance(_) | Segment::SharedFilesystem(_) | Segment::Volume(_), Segment::Machine(name), ..] =>
                self.prepared.contains(name) || self.named.machines.iter().all(|machine| machine.id.name() != name),
            [Segment::SharedFilesystem(_), ..] => self.file_server(address).is_none_or(|server| self.prepared.contains(server.name())),
            [Segment::Address(_) | Segment::Disk(_), ..] =>
                self.named.assets().filter(|asset| asset.address().contains(address)).filter_map(Asset::attachment).all(|on| self.prepared.contains(on.name())),
            _ => true,
        }
    }

    fn file_server(&self, address: &Address) -> Option<&'plan Id<{ Kind::Machine }>> {
        let (_, disk) = self.connectivity.served_disks().find(|(filesystem, _)| Address::from(&filesystem.id).contains(address))?;
        Some(&disk.on)
    }

    pub(crate) fn routes_container(&self, owner: &Address) -> bool { self.placement.is_routed(owner) || self.state.publication(owner).is_some() }

    pub(crate) fn placed(&self, address: &Address) -> Vec<(&'plan Name, String)> {
        let Assignment { planner, placement, .. } = self.assignment;
        let containers = expected(&planner.operator.project, &planner.operator.document.apps, placement).filter(|container| container.owner == *address);
        containers.map(|container| (container.machine, container.name)).collect()
    }

    pub(crate) fn way<'host>(&'host self, host: &'host Name) -> impl Iterator<Item = &'host Name> {
        iter::successors(Some(host), move |host| self.named.machines.iter().find(|machine| machine.id.name() == *host)?.connection.jump.as_ref().map(Id::name))
    }

    fn presented(&self, machine: &Name) -> Option<String> { self.machines.get(machine)?.connection.host_key().to_openssh().ok() }

    fn observed(&self, machine: &Name) -> Option<&'plan Observation> { self.assignment.machines.get(machine)?.containers() }

    pub(crate) fn is_known(&self, name: &Name) -> bool {
        self.machines.contains_key(name) && self.inventory.machines.get(name).is_some_and(|machine| machine.provision.is_none() && machine.host.is_some())
    }

    pub(crate) fn unclaimed(&self, machine: &Name) -> BTreeMap<&str, Storage<'_>> {
        let is_ours = |held: &&Container| {
            let labels = held.labels();
            self.operator.project.owns(labels) && [Label::Session, Label::Manager].into_iter().all(|label| labelled(labels, label).is_none())
        };
        let needed = self.needed_units(machine);
        let ours = self.observed(machine).into_iter().flat_map(|observed| observed.containers.iter().filter(is_ours).map(move |held| (held.name.as_str(), observed.storage(held))));
        ours.filter(|(name, _)| !needed.contains(*name)).collect()
    }

    fn leaves(&self, address: &Address) -> bool {
        let is_moved = self.works.contains_key(address) || self.placement.dependencies.declares(address);
        !is_moved && !self.keeps(address) && (self.includes(address) || address.segments().len() > 1 && self.is_whole())
    }

    pub(crate) fn keeps(&self, address: &Address) -> bool { !self.placement.dependencies.declares(address) && self.state.protection(address).is_some() }

    pub(crate) fn kept_units(&self) -> &BTreeSet<String> { self.kept.get_or_init(|| self.units_beside(&self.inventory.exchange.awaited())) }

    pub(crate) fn units_beside(&self, awaited: &BTreeSet<Name>) -> BTreeSet<String> { self.state.kept_units(&self.operator.project, awaited, |address| self.placement.dependencies.declares(address)) }

    pub(crate) fn running_apps(&self) -> &BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.machines.iter().filter_map(|(on, reached)| Some((on, &reached.containers()?.listed)));
        let held = observed.flat_map(|(on, listed)| listed.iter().map(move |held| (on, held))).filter(|(_, held)| self.operator.project.runs_currently(held));
        self.running.get_or_init(|| grouped(held.filter_map(|(on, held)| Some((self.current(application(held)?), [on.clone()])))))
    }

    pub(crate) fn current(&self, app: Name) -> Name {
        let current = self.renames.current(&Segment::App(app.clone()).into());
        current.root().try_as_app_ref().cloned().unwrap_or(app)
    }

    pub(crate) fn leaving(&self) -> BTreeSet<Name> {
        let recorded = self.state.entered().map(|(machine, _)| machine).collect::<BTreeSet<_>>();
        let is_entrance = |labels: Option<&HashMap<String, String>>| self.operator.project.owns(labels) && matches!(Component::read(labels), Some(Component::Ingress | Component::Tunnel(_)));
        let labels = |observed: &'plan Observation| observed.listed.iter().map(|held| held.labels.as_ref()).chain(observed.volumes.iter().map(|held| Some(&held.labels)));
        let serves = |name: &Name| self.observed(name).into_iter().flat_map(labels).any(is_entrance);
        let is_entered = |name: &Name| !self.placement.routes.is_empty() && self.entrances.contains(name);
        self.hosts().filter(|name| !is_entered(name) && (recorded.contains(*name) || serves(name))).cloned().collect()
    }

    pub(crate) fn undeclared(&self) -> BTreeSet<Name> {
        let deployed = self.deployed().map(|app| app.id.name()).collect::<BTreeSet<_>>();
        let recorded = self.state.apps().filter(|(_, record)| !record.is_vacant()).map(|(app, _)| app.name().clone());
        let left = self.running_apps().keys().cloned().chain(recorded).filter(|name| !(deployed.contains(name) || self.is_kept(&Segment::App(name.clone()).into())));
        if self.is_complete() { left.collect() } else { BTreeSet::new() }
    }

    fn is_kept(&self, owner: &Address) -> bool {
        let release = (owner.kind() == Kind::App).then(|| owner.child(Segment::Release));
        self.left_alone.contains(owner) || self.state.protection(release.as_ref().unwrap_or(owner)).is_some()
    }

    pub(crate) fn deployed(&self) -> impl Iterator<Item = &'plan App> { self.assignment.planner.deployed(&self.assignment.placement) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn owner(address: &Address) -> Address {
    match address.segments() {
        [owner @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release]
        | [owner @ Segment::Container(_), Segment::Ingress]
        | [owner @ Segment::Instance(_), Segment::Certificate | Segment::Machine(_) | Segment::Runtime | Segment::Release, ..] => owner.clone().into(),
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

fn withheld<Need: Clone + Ord>(graph: &Graph<Infrastructure>, own: impl Fn(&Address) -> BTreeSet<Need>) -> BTreeMap<Address, BTreeSet<Need>> {
    graph.iter().fold(BTreeMap::new(), |mut withheld, change| {
        let direct = if change.action == Action::Remove { BTreeSet::new() } else { own(&change.address) };
        let needs = change.needs().into_iter().filter_map(|need| withheld.get(need)).flatten().cloned().chain(direct).collect::<BTreeSet<Need>>();
        withheld.extend((!needs.is_empty()).then(|| (change.address.clone(), needs)));
        withheld
    })
}

impl Planner<'_> {
    pub(crate) fn includes(&self, placement: &Placement, address: &Address) -> bool {
        let requested = |owners: &BTreeSet<Address>| match replacement::writer(address) {
            Some(owner) => owners.contains(&owner),
            None => owners.iter().any(|owner| replacement::writer(owner).is_some()),
        };
        let is_selected = || self.is_whole() || placement.selection.role(address) == Some(Role::Included) && self.review.recovery().is_none_or(requested);
        !self.left_alone.contains(&owner(address)) && is_selected()
    }

    pub(crate) fn serves(&self, placement: &Placement, machine: &Name) -> bool {
        let hosted = placement.resources.instances.iter().filter(|instance| instance.hosting.runs_on(machine)).flat_map(|instance| &instance.shares).map(|share| &share.owner);
        let relayed = placement.relays.iter().filter(|(_, on)| on.iter().any(|on| on.name() == machine)).map(|(database, _)| database);
        self.is_whole()
            || self.review.recovery().is_some_and(|owners| owners.contains(&machine_address(machine, Some(Segment::Daemons))))
            || self.review.machine().is_some_and(|cut| cut.machine.name() == machine)
            || hosted.chain(relayed).any(|owner| self.includes(placement, owner))
    }

    pub(crate) fn supervises(&self, placement: &Placement, machine: &Name) -> bool {
        let selected = |address: &Address| self.includes(placement, &claimed(address));
        let is_entrance = placement.entrances.contains(machine);
        self.serves(placement, machine)
            || placement.resources.daemons.iter().any(|daemon| daemon.on.name() == machine && selected(&(&daemon.id).into()))
            || placement.resources.containers.iter().any(|container| container.on.name() == machine && container.keep.live.is_some() && selected(&(&container.id).into()))
            || placement.processes.iter().any(|run| run.keep.live.is_some() && run.on.hosts().any(|on| on.name() == machine) && selected(&(&run.process).into()))
            || placement
                .routes
                .iter()
                .filter_map(|route| route.route.target.declared())
                .any(|target| selected(target) && (is_entrance || served(placement, target).is_some_and(|(on, _)| on.iter().any(|on| on.name() == machine))))
    }
}
