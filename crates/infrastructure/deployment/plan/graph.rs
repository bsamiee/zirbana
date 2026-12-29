use core::{convert::identity, iter, net::Ipv4Addr, num::NonZero};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use bollard::models::HostConfig;
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::machine::{Capacity, Machine};
use zirbana::names::{Domain, Name};
use zirbana::project::Renames;
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::route::{Addressed, Route, Visibility};
use zirbana::{app::App, app::process::Trigger, container::Lifetime, errors::grouped, hosting::ServiceKind, machine::assets::Asset};
use zirbana_docker::Label;
use zirbana_docker::containers::ports::{PublishedPort, publish};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::replacement::stops_first;
use zirbana_docker::projects::{Observation, Storage};
use zirbana_machine::facts::Fact;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ServicePlacement, Share, ShareKind};
use zirbana_placement::{catalog::ServiceEngine, placement::Placement, selection::Role};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason};
use zirbana_state::Scope;

use crate::DeploymentError;
use crate::application::application;
use crate::application::container::process_name;
use crate::application::task::{TaskRun, data_shares};
use crate::changes::{
    DesiredAction, DesiredChange, EDGES, ObservedState, Order, Reconciliation, ResourceObservation, acquisition_action, ancestors, apps, contents, daemons, machine_address, overlay, protected,
    resource_settings, services, writes,
};
use crate::continuity::replacement;
use crate::grants::imports::MissingImport;
use crate::host::ownership::{Component, ServiceRole, labelled};
use crate::machines::storage::{self, attachments::Place};
use crate::machines::{configuration, servers};
use crate::network::Topology;
use crate::network::connectivity::openings;
use crate::network::ingress::{Publication, ROUTES, dns, edge, publications, routed};
use crate::plan::inventory::{Inventory, Provision, Reached, ssh};
use crate::plan::{Planner, Review};
use crate::services::external::ExternalRequest;
use crate::services::hosted::unclaimed;
use crate::services::postgres::schemas::may_lose;
use crate::state::copies::DataCopy;
use crate::state::release::{Contents, Running, evidence, is_resumed};
use crate::state::{Snapshot, claimed, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug)]
pub(crate) struct Proposed {
    pub graph: Graph<Address, Value>,
    pub scope: Scope,
    pub refusals: BTreeMap<Address, String>,
    pub awaiting_restore: BTreeMap<Address, BTreeSet<Address>>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Assignment<'project> {
    #[deref]
    pub planner: Planner<'project>,
    pub placement: Placement,
    pub machines: BTreeMap<Name, Reached>,
    pub specifications: BTreeMap<Address, Value>,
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
    pub renames: Renames,
    pub gateway: Option<Id<{ Kind::Machine }>>,
    pub waiting: BTreeMap<Address, BTreeSet<Address>>,
    pub missing: BTreeMap<Address, BTreeSet<MissingImport>>,
    published: Vec<(Address, Publication)>,
    kept: OnceLock<BTreeSet<String>>,
    running: OnceLock<BTreeMap<Name, BTreeSet<Name>>>,
}

impl<'plan> Planning<'plan> {
    pub(crate) fn new(assignment: &'plan Assignment<'plan>, inventory: &'plan Inventory, state: &'plan Snapshot) -> Result<Self, DeploymentError> {
        let gateway = crate::network::ingress::owner(&assignment.placement, state)?;
        let topology = Topology { ingress: assignment.named.public_ingress(&assignment.placement.routes), ..assignment.operator.topology(assignment.named) };
        let published = publications(state)?;
        let waiting = replacement::writers(state, &assignment.placement.dependencies)?;
        let missing = assignment.grants.missing(Some(&assignment.placement));
        let renames = assignment.operator.document.renames(Some(assignment.named));
        Ok(Self { assignment, topology, inventory, state, renames, gateway, waiting, missing, published, kept: OnceLock::new(), running: OnceLock::new() })
    }

    pub(crate) fn proposed(&self) -> Result<Proposed, DeploymentError> {
        let relations = Relations::new(self)?;
        let external = self.external.iter().filter(|change| self.covers(&change.address)).cloned();
        let wanted = [self.infrastructure()?, self.machines()?, self.workloads()?, relations.traffic()?, relations.releases()].into_iter().flatten().chain(external);
        let unresolved = self.inventory.unresolved().filter_map(|(subject, reason)| {
            let address = subject?;
            match address.segments() {
                [Segment::Machine(name), Segment::Daemon(_)] => Some((machine_address(name, Some(Segment::Daemons)), [format!("{address}: {reason}")])),
                _ => Some((address, [reason])),
            }
        });
        let removing = relations.unclaimed.iter().map(|(name, left)| {
            let data = if left.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
            Ok((machine_address(name, Some(Segment::Release)), ResourceObservation { status: ObservedState::Same, effects: (Interruption::Service, data), shown: serde_json::to_value(left)?, .. }))
        });
        let closing = ResourceObservation { status: ObservedState::Same, effects: (Interruption::None, DataEffect::None), shown: json!({ "hostnames": relations.former }), .. };
        let closing = relations.entered().map(|entered| Ok((entered, closing)));
        let copied = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| self.inventory.copies.contains_key(&share.owner)).filter_map(|share| {
            let ShareKind::Database { structure, .. } = &share.kind else { return None };
            let data = if structure.as_ref().is_some_and(may_lose) { DataEffect::Unknown } else { DataEffect::Retained };
            let shown = json!({ "schema": { "follows": Address::from(Segment::Backup) } });
            Some(Ok((share.owner.clone(), ResourceObservation { effects: (Interruption::None, data), ..ResourceObservation::absent(shown) })))
        });
        let live = self.inventory.live.iter().map(|(address, live)| Ok((address.clone(), live.clone()))).chain(removing).chain(closing).chain(copied).collect::<Result<_, serde_json::Error>>()?;
        let decisions = Reconciliation {
            state: self.state,
            standing: self.standing(),
            specifications: &self.specifications,
            live: &live,
            protected: protected(self.operator.document, Some(self.named)),
            stopping: self.stopping(),
            refusals: grouped::<_, _, Vec<_>>(unresolved).into_iter().map(|(subject, reasons)| (subject, reasons.join("\n"))).collect(),
        };
        let stays = |address: &Address| match address.segments() {
            [Segment::Network(_) | Segment::Machine(_), Segment::Ingress] | [Segment::Machine(_), Segment::Daemon(_)] | [.., Segment::RouteTable] => false,
            _ => !self.covers(address),
        };
        let priced = |address: &Address| match address.segments() {
            [Segment::Machine(name)] => {
                let machine = self.inventory.machines.get(name);
                let server = machine.and_then(|evidence| evidence.observed.as_ref()).map(|offering| &offering.offer.estimate);
                let disk = machine.and_then(|evidence| evidence.boot_price.as_ref());
                iter::once(server).chain(disk.map(Some)).collect()
            }
            [Segment::Disk(name)] => vec![self.inventory.disks.get(name)],
            [Segment::Instance(_), Segment::Runtime] => {
                let name = self.placement.instance(address).map(Instance::name).filter(|name| self.inventory.managed.contains_key(*name));
                name.map(|name| self.inventory.databases.get(name).map(|offer| &offer.estimate)).into_iter().collect()
            }
            [.., Segment::Bucket(_)] => {
                let hosted = self.placement.resources.instances.iter().filter(|instance| instance.placed.provider().is_some());
                hosted.flat_map(|instance| &instance.shares).filter(|share| share.owner == *address).map(|_| None).collect()
            }
            _ => Vec::new(),
        };
        let graph = decisions.graph(self.named.id.name(), wanted, |of, on| relations.order(of, on), stays, priced, identity)?;
        let running = self.running_apps().iter().filter(|(name, _)| self.includes(&Segment::App((*name).clone()).into())).flat_map(|(_, on)| on);
        let placed = self.placement.processes.iter().filter(|run| self.includes(&(&run.process.app).into())).flat_map(|run| run.on.keys()).map(Id::name);
        let serving = running.chain(placed).chain(&relations.restoring).chain(relations.started.values()).collect::<BTreeSet<_>>();
        let (graph, _) = graph.select(|change| match change.address.segments() {
            [Segment::Machine(machine), Segment::Daemon(_)] if let Some(owners) = self.review.recovery() => owners.contains(&machine_address(machine, Some(Segment::Daemons))),
            [Segment::Route(host)] if self.review.recovery().is_some() =>
                relations.routes.iter().any(|(owner, routes)| self.review.recovery().is_some_and(|owners| owners.contains(owner)) && routes.iter().any(|route| route.address.fqdn == *host)),
            _ if let Some(owners) = self.review.recovery() => owners.iter().any(|owner| owner.contains(&change.address)),
            _ if self.is_whole() => true,
            [Segment::Machine(name), Segment::Runtime | Segment::Artifacts] => serving.contains(name),
            [Segment::Machine(name), Segment::Daemon(_)] => self.supervises(&self.placement, name),
            [Segment::Machine(_), ..] => false,
            _ => self.covers(&change.address) || self.placement.refused.contains_key(&change.address),
        });
        let left = self.left_out(&graph, &decisions.refusals);
        let (graph, _) = graph.select(|change| !left.contains_key(&unit(&change.address)));
        let mut awaiting_restore = BTreeMap::<_, BTreeSet<_>>::new();
        for change in &*graph {
            let direct = (change.action != Action::Remove).then(|| self.waits_for(&change.address)).flatten();
            let needs = direct.into_iter().flatten().chain(change.needs().into_iter().filter_map(|need| awaiting_restore.get(need)).flatten());
            let needs = needs.cloned().collect::<BTreeSet<_>>();
            awaiting_restore.extend((!needs.is_empty()).then(|| (change.address.clone(), needs)));
        }
        let (graph, _) = graph.select(|change| !awaiting_restore.contains_key(&change.address));
        let mut unsupplied = BTreeSet::<Address>::new();
        for change in &*graph {
            let is_unsupplied = change.action != Action::Remove && self.lacks_imports(&change.address) || change.needs().into_iter().any(|need| unsupplied.contains(need));
            unsupplied.extend(is_unsupplied.then(|| change.address.clone()));
        }
        let (graph, _) = graph.select(|change| !unsupplied.contains(&change.address));
        let exclusive = graph.changes().find(|change| {
            self.review.expected().is_none()
                && change.interruption == Interruption::Service
                && change.address.kind() == Kind::Container
                && self.routes_container(&change.address)
                && self.placement.resources.containers.iter().any(|container| container.keep_running && Address::from(&container.id) == change.address)
        });
        exclusive.map_or(Ok(()), |change| {
            Err(crate::errors::refused(&change.address, "keepRunning requires the running container to stay available, but its replacement needs the same exclusive resources"))
        })?;
        let refusals = decisions.refusals.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).chain(left).collect();
        let needs_pause = self.review.recovery().is_none() && !crate::continuity::lost_machine::awaiting(self.state)?.is_empty();
        let scope = if self.is_whole() || needs_pause { Scope::everything() } else { self.scope(&graph, &relations.places) };
        Ok(Proposed { graph, scope, refusals, awaiting_restore })
    }

    fn left_out(&self, graph: &Graph<Address, Value>, refusals: &BTreeMap<Address, String>) -> BTreeMap<Address, String> {
        let Review::Repair(_) = self.review else { return BTreeMap::new() };
        let units = graph.iter().map(|change| (unit(&change.address), change.needs().into_iter().map(unit).collect::<BTreeSet<_>>())).collect::<Vec<_>>();
        let unplaced = self.placement.refused.keys().map(|address| (unit(address), "has no place".to_owned()));
        let unread = unplaced.chain(refusals.iter().map(|(address, reason)| (unit(address), reason.clone()))).collect::<BTreeMap<_, _>>();
        let extend = |left: &BTreeMap<Address, String>| {
            let dependent = units.iter().filter(|(owner, _)| !left.contains_key(owner));
            let dependent = dependent.filter_map(|(owner, needs)| Some((owner.clone(), format!("needs {}", needs.iter().find(|need| left.contains_key(*need))?))));
            let extended = left.clone().into_iter().chain(dependent).collect::<BTreeMap<_, _>>();
            (extended.len() > left.len()).then_some(extended)
        };
        iter::successors(Some(unread), extend).last().unwrap_or_default()
    }

    fn scope(&self, graph: &Graph<Address, Value>, places: &BTreeMap<Segment, Place<'_>>) -> Scope {
        let extends = |change: &&Change<Address, Value>| match &change.reason {
            Reason::Missing | Reason::Unrecorded | Reason::Unfinished | Reason::Adopted(_) => true,
            Reason::Declared(fields) => ["name", "origin", "queues", "streams", "structure"].into_iter().any(|field| fields.contains(field)),
            _ => false,
        };
        let changed = writes(graph).map(|change| claimed(&change.address));
        let attaching = writes(graph)
            .filter_map(|change| match change.address.segments() {
                [disk @ Segment::Disk(_), Segment::Attachment, ..] => places.get(disk),
                _ => None,
            })
            .flat_map(|place| place.on().into_iter().chain(place.left()))
            .map(|host| machine_address(host, None));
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
        let is_restated = is_restated || is_switched || self.copying().is_some();
        let written = changed.chain(attaching).chain(extended).chain(apps).chain(servers).chain(enrolling).chain(is_restated.then(environment_address));
        Scope::write(written).reading(graph.iter().map(|change| change.address.clone()).chain([environment_address(), Segment::Backup.into()]))
    }

    // --- [FACTS]

    pub(crate) fn includes(&self, address: &Address) -> bool { self.planner.includes(&self.placement, address) }

    pub(crate) fn waits_for(&self, address: &Address) -> Option<&BTreeSet<Address>> { self.waiting.get(&workload(address)?) }

    pub(crate) fn lacks_imports(&self, address: &Address) -> bool { address.kind() != Kind::Artifacts && workload(address).is_some_and(|owner| self.missing.contains_key(&owner)) }

    fn covers(&self, address: &Address) -> bool { ancestors(address).any(|above| self.includes(&above)) }

    pub(crate) fn includes_placed(&self, address: &Address) -> bool { ancestors(address).any(|above| self.placement.selection.role(&above).is_some()) }

    pub(crate) fn is_complete(&self) -> bool { self.is_whole() && self.waiting.is_empty() && self.placement.refused.is_empty() && !self.inventory.is_partial() }

    fn hosts(&self) -> impl Iterator<Item = &'plan Name> + use<'plan> { self.named.machines.iter().map(|machine| machine.id.name()) }

    fn standing(&self) -> BTreeSet<Address> {
        let stands = |address: &&Address| match address.segments() {
            [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] => crate::application::workloads::recorded(self.state, address) || self.is_up(address),
            [Segment::Instance(_), Segment::Runtime] => self.is_up(address),
            [Segment::App(_) | Segment::Container(_) | Segment::Instance(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_) | Segment::Route(_) | Segment::Volume(_), ..]
            | [Segment::Machine(_), Segment::Daemon(_) | Segment::Ingress | Segment::Release, ..] => true,
            _ => false,
        };
        let refreshes = |address: &&Address| {
            self.review.recovery().is_some_and(|owners| replacement::writer(address).is_some_and(|owner| owners.contains(&owner)) && crate::application::workloads::recorded(self.state, address))
        };
        self.state.standing().filter(stands).chain(&self.inventory.standing).filter(|address| !refreshes(address)).cloned().collect()
    }

    pub(crate) fn routes_container(&self, owner: &Address) -> bool { self.placement.is_routed(owner) || self.published.iter().any(|(held, publication)| held == owner && !publication.is_empty()) }

    fn stopping(&self) -> BTreeSet<Address> {
        let containers_on = |address: &Address, on: &Name| {
            let units = self.placed(address).into_iter().filter_map(|(machine, name)| (machine == on).then_some(name)).collect::<BTreeSet<_>>();
            self.observed(on).into_iter().flat_map(|observed| &observed.containers).filter(move |held| name_of(held).is_some_and(|name| units.contains(name)))
        };
        let processes = self.placement.processes.iter().filter(|run| !run.trigger.is_task()).filter_map(|run| {
            let address = Address::from(&run.process);
            let ports = run.port.zip(run.published).map(|(port, published)| publish([PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), Some(published))]));
            let next = |host: HostConfig| HostConfig { port_bindings: ports.clone(), device_requests: host.device_requests.filter(|_| run.gpus.is_some()), ..host };
            run.on.keys().into_iter().any(|on| containers_on(&address, on.name()).any(|held| stops_first(held, next))).then_some(address)
        });
        let containers = self.placement.resources.containers.iter().filter_map(|container| {
            let (project, volumes, address) = (&self.operator.project, &self.state.volumes, Address::from(&container.id));
            let observed = self.observed(container.on.name())?;
            let current = container.names().map(|name| project.container_name(name)).find_map(|name| observed.containers.iter().find(|held| name_of(held) == Some(name.as_str())))?;
            let declared_mounts = crate::containers::volumes::mounts(project, volumes, &container.mounts);
            let retained = volumes.of(&address).filter(|(point, _)| container.mounts.keys().all(|target| target.as_ref() != point.path));
            let mounts = declared_mounts.into_iter().chain(retained.map(|(point, held)| crate::containers::volumes::mounted(held.volume.clone(), point.path.clone())));
            stops_first(current, |host| HostConfig { mounts: Some(mounts.collect()), ..host }).then_some(address)
        });
        processes.chain(containers).collect()
    }

    fn is_up(&self, address: &Address) -> bool {
        let (placed, container) = (self.placed(address), self.placement.resources.containers.iter().find(|held| Address::from(&held.id) == *address));
        let is_expiring = container.is_some_and(|held| matches!(held.lifetime, Lifetime::Expiring { .. }));
        let is_present = |(on, unit): &(&Name, String)| {
            let id = self.state.container_id(address, on, unit);
            let held = self.inventory.machines.get(*on).and_then(|machine| machine.host.as_ref()?.containers()?.get(unit));
            self.is_silent(on) || held.is_some_and(|held| held.running && id.is_none_or(|id| held.id == id))
        };
        is_expiring || !placed.is_empty() && placed.iter().all(is_present)
    }

    pub(crate) fn placed(&self, address: &Address) -> Vec<(&'plan Name, String)> {
        let (project, Placement { resources, processes, .. }) = (&self.operator.project, &self.assignment.placement);
        match address.segments() {
            [Segment::Container(name)] => resources
                .containers
                .iter()
                .filter(|held| held.id.name() == name && held.run == zirbana::container::Run::Continuous)
                .map(|held| (held.on.name(), project.container_name(name)))
                .collect(),
            [Segment::Instance(_), Segment::Runtime] => {
                let held = self.assignment.placement.instance(address).and_then(|held| Some((held.name(), held.placed.machine()?.name(), held.placed.engine()?)));
                held.into_iter().flat_map(|(instance, on, engine)| ServiceRole::of(engine).iter().map(move |role| (on, role.container_name(project, instance)))).collect()
            }
            [Segment::App(app), Segment::Process(process)] => {
                let run = processes.iter().find(|run| run.process.app.name() == app && run.process.process == *process && !run.trigger.is_task());
                let copies = run.into_iter().flat_map(|run| run.on.iter()).flat_map(|(on, copies)| (1..=copies.get()).map(move |replica| (on.name(), NonZero::new(replica))));
                copies.map(|(on, replica)| (on, process_name(project, app, process, replica))).collect()
            }
            _ => Vec::new(),
        }
    }

    pub(crate) fn way<'host>(&'host self, host: &'host Name) -> impl Iterator<Item = &'host Name> {
        iter::successors(Some(host), move |host| self.named.machines.iter().find(|machine| machine.id.name() == *host)?.connection.jump.as_ref().map(Id::name))
    }

    fn presented(&self, machine: &Name) -> Option<String> { self.machines.get(machine)?.connection.host_key().to_openssh().ok() }

    fn observed(&self, machine: &Name) -> Option<&'plan Observation> { Some(&self.assignment.machines.get(machine)?.engine.as_ref()?.2) }

    fn is_silent(&self, machine: &Name) -> bool {
        let is_unread = |host: &ssh::Observation| !host.bootstrap && host.containers().is_none();
        self.inventory.machines.get(machine).is_none_or(|held| held.provision.is_none() && held.host.as_ref().is_none_or(is_unread))
    }

    pub(crate) fn is_known(&self, name: &Name) -> bool {
        self.machines.contains_key(name) && self.inventory.machines.get(name).is_some_and(|machine| machine.provision.is_none() && machine.host.is_some())
    }

    pub(crate) fn unclaimed(&self, machine: &Name) -> BTreeMap<&str, Storage<'_>> {
        let is_ours = |held: &&bollard::models::ContainerInspectResponse| {
            let labels = labels(held);
            self.operator.project.owns(labels) && [Label::Session, Label::Manager].into_iter().all(|label| labelled(labels, label).is_none())
        };
        let needed = self.needed_units(machine);
        let ours = self.observed(machine).into_iter().flat_map(|observed| observed.containers.iter().filter(is_ours).filter_map(move |held| Some((name_of(held)?, observed.storage(held)))));
        ours.filter(|(name, _)| !needed.contains(*name)).collect()
    }

    fn leaves(&self, address: &Address) -> bool {
        let is_moved = self.specifications.contains_key(address) || self.placement.dependencies.declares(address);
        !is_moved && !self.keeps(address) && (self.includes(address) || address.segments().len() > 1 && self.is_whole())
    }

    pub(crate) fn keeps(&self, address: &Address) -> bool { !self.placement.dependencies.declares(address) && self.state.protection(address).is_some() }

    pub(crate) fn kept_units(&self) -> &BTreeSet<String> { self.kept.get_or_init(|| self.units_beside(&self.inventory.awaited)) }

    pub(crate) fn units_beside(&self, awaited: &BTreeSet<Name>) -> BTreeSet<String> { self.state.kept_units(&self.operator.project, awaited, |address| self.placement.dependencies.declares(address)) }

    pub(crate) fn running_apps(&self) -> &BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.machines.iter().filter_map(|(on, reached)| Some((on, &reached.engine.as_ref()?.2.listed)));
        let held = observed.flat_map(|(on, listed)| listed.iter().map(move |held| (on, held))).filter(|(_, held)| self.operator.project.runs_currently(held));
        self.running.get_or_init(|| grouped(held.filter_map(|(on, held)| Some((self.current(application(held)?), [on.clone()])))))
    }

    pub(crate) fn current(&self, app: Name) -> Name { self.renames.name::<{ Kind::App }>(app) }

    pub(crate) fn leaving(&self) -> Result<BTreeSet<Name>, DeploymentError> {
        let published = publications(self.state)?.into_iter().map(|(_, held)| held.gateway).collect::<BTreeSet<_>>();
        let is_entrance = |labels: Option<&HashMap<String, String>>| self.operator.project.owns(labels) && matches!(Component::read(labels), Some(Component::Ingress | Component::Tunnel(_)));
        let labels = |observed: &'plan Observation| observed.listed.iter().map(|held| held.labels.as_ref()).chain(observed.volumes.iter().map(|held| Some(&held.labels)));
        let serves = |name: &Name| self.observed(name).into_iter().flat_map(labels).any(is_entrance);
        let is_entered = |name: &Name| !self.placement.routes.is_empty() && self.gateway.as_ref().is_some_and(|gateway| gateway.name() == name);
        Ok(self.hosts().filter(|name| !is_entered(name) && (published.contains(*name) || serves(name))).cloned().collect())
    }

    pub(crate) fn undeclared(&self) -> BTreeSet<Name> {
        let deployed = self.deployed().map(|app| app.id.name()).collect::<BTreeSet<_>>();
        let recorded = self.state.apps().filter(|(_, record)| !record.is_vacant()).map(|(name, _)| name);
        let left = self.running_apps().keys().chain(recorded).filter(|name| !(deployed.contains(*name) || self.is_kept(&Segment::App((*name).clone()).into())));
        if self.is_complete() { left.cloned().collect() } else { BTreeSet::new() }
    }

    fn is_kept(&self, owner: &Address) -> bool {
        let release = (owner.kind() == Kind::App).then(|| owner.child(Segment::Release));
        self.state.protection(release.as_ref().unwrap_or(owner)).is_some()
    }

    pub(crate) fn unfinished(&self) -> Result<Vec<(Address, Publication)>, DeploymentError> {
        let routes = routed(&self.placement);
        let open = self.state.records.iter().filter_map(|(address, record)| Some((address, record, record.open()?)));
        let open = open.filter(|(address, ..)| self.waits_for(address).is_none() && address.parent().is_some_and(|owner| self.includes(&owner)));
        let held = open.map(|(address, record, open)| {
            let publication = match address.segments() {
                [Segment::App(name), Segment::Release] if !is_resumed(record, self.contents.get(name))? => Running::read(open)?.and_then(|running| running.routes),
                [container @ Segment::Container(_), Segment::Ingress] if routes.contains_key(&container.clone().into()) == (open.action == Action::Remove) => evidence(open, ROUTES)?,
                _ => None,
            };
            Ok(publication.map(|publication| (address.clone(), publication)))
        });
        held.filter_map(Result::transpose).collect()
    }

    pub(crate) fn deployed(&self) -> impl Iterator<Item = &'plan App> { self.assignment.planner.deployed(&self.assignment.placement) }

    fn moving(&self) -> BTreeSet<Segment> {
        let is_moving = |asset: &Asset<'_>| {
            let planned = self.inventory.assets.iter().find(|(address, _)| *address == asset.address()).and_then(|(_, found)| found.as_ref());
            let held = asset.attachment().and_then(|machine| self.state.held(&machine.into()).ok()??.identity.id.into());
            matches!(asset, Asset::Address(_)) && planned.is_some_and(|found| found.observed.attachments().iter().any(|attachment| Some(&attachment.machine) != held.as_ref()))
        };
        self.named.assets().filter(is_moving).map(|asset| asset.address().root().clone()).collect()
    }

    // --- [DECLARATIONS]

    fn infrastructure(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let zones = dns::followed(self.named, self.state).map(|(address, zone, origin)| {
            let first = if matches!(origin, Origin::Adopt(_)) { Action::Adopt } else { Action::Read };
            Ok(DesiredChange::new(address, DesiredAction::Supplied(first), resource_settings(zone, &["aliases", "protect"])?))
        });
        let networks = self.topology.declared_parts()?.into_iter().map(|part| {
            let first = if part.address.kind() == Kind::Peering { Action::Create } else { part.origin.map_or(Action::Update, acquisition_action) };
            Ok(DesiredChange::new(part.address, DesiredAction::Supplied(first), part.work))
        });
        let assets = self.named.assets().map(|asset| storage::changes(asset, self.named, self.state)).collect::<Result<Vec<_>, _>>()?;
        let is_reviewed = |address: &Address| !matches!(address.segments(), [Segment::Network(name), Segment::Subnet(_), ..] if !self.inventory.connectivity.contains_key(name));
        let left = self.topology.obsolete(self.state).into_iter().filter(is_reviewed).map(|address| Ok(DesiredChange::new(address, DesiredAction::Withdrawn, Value::Null)));
        Ok(zones.chain(networks).chain(assets.into_iter().flatten().map(Ok)).chain(left).collect::<Result<_, serde_json::Error>>()?)
    }

    fn machines(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let machines = self.named.machines.iter().flat_map(|host| {
            let name = host.id.name();
            let held = match host.capacity {
                Capacity::Ssh(_) => Ok(DesiredChange::new(machine_address(name, None), DesiredAction::Step(Action::Check), json!({ "hostKey": self.presented(name) }))),
                _ => serde_json::to_value(servers::Order::from(host)).map(|work| DesiredChange::new(machine_address(name, None), DesiredAction::Supplied(acquisition_action(&host.origin)), work)),
            };
            [held.map_err(DeploymentError::from), self.preparation(host)]
        });
        machines.collect()
    }

    fn preparation(&self, host: &Machine) -> Result<DesiredChange, DeploymentError> {
        let name = host.id.name();
        let address = machine_address(name, Some(Segment::Runtime));
        let facts = self.inventory.machines.get(name).filter(|seen| seen.provision != Some(Provision::Allocate)).and_then(|seen| seen.host.as_ref()).filter(|facts| !facts.bootstrap);
        let (action, work) = match facts {
            Some(ssh::Observation { docker: Ok(ssh::Docker { id, missing_registries: Fact(Ok(missing)), .. }), .. }) if !missing.is_empty() =>
                (Action::Update, json!({ "engine": id, "registries": missing })),
            Some(facts) => (Action::Check, json!({ "engine": facts.engine() })),
            None if self.is_silent(name) => (Action::Check, Value::Null),
            None => (Action::Create, json!({ "docker": zirbana_machine::docker::RELEASE.to_string() })),
        };
        let record = self.state.record(&address);
        let previous = record.and_then(|record| record.current.as_ref()?.work.get("upkeep"));
        let (wanted, prior) = (&host.upkeep, configuration::managed(self.state, name)?);
        let managed = !wanted.is_empty() || prior.profile || prior.tracks_firewall() || self.named.maintenance.is_some();
        let upkeep = managed.then(|| json!({ "upkeep": configuration::Recorded::new(wanted, self.named.maintenance.clone()) }));
        let work = overlay(work, upkeep.unwrap_or_default());
        let applied = prior.applied.as_ref();
        let granted = || openings(&self.placement, &host.id, &self.inventory.consumers, &self.state.services);
        let reached = self.machines.get(name).filter(|_| wanted.firewall);
        let policy = reached.and_then(|reached| configuration::policy(self.named, host, &self.placement.routes, granted(), (reached.connection.port(), facts, self.inventory)));
        let opens = policy.as_ref().is_some_and(|rule| applied.is_none_or(|held| !held.contains(rule)));
        let installed = applied.map_or(0, BTreeSet::len).max(usize::from(prior.firewall));
        let closes = installed > usize::from(wanted.firewall) && self.is_complete();
        let engine = record.filter(|record| record.open().is_none()).and_then(|record| record.outputs()?.values.get("engine")?.as_str());
        let unchanged = engine.is_some() && engine == facts.and_then(ssh::Observation::engine) && wanted.firewall == policy.is_some();
        let intent = match action {
            Action::Check if !self.is_silent(name) && (opens || closes || previous != work.get("upkeep")) => DesiredAction::Prepare(Action::Update),
            Action::Check if !self.is_whole() && self.is_known(name) && unchanged => DesiredAction::Step(Action::Check),
            _ => DesiredAction::Prepare(action),
        };
        Ok(DesiredChange::new(address, intent, work))
    }

    fn workloads(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let (resources, includes) = (&self.placement.resources, |address: &Address| self.includes(address));
        let restores = matches!(self.review, Review::Recovery(_));
        let installs = |address: &Address| (!restores || address.kind() == Kind::Container) && includes(address);
        let recorded = &self.state.services;
        let hosted = self.hosts().map(|name| {
            let here = resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == name)).collect::<Vec<_>>();
            let whole = machine_address(name, Some(Segment::Daemons));
            let serves = self.serves(&self.placement, name);
            let needed = |duty: &str| serves || matches!(duty, zirbana::daemon::COLLECTOR | zirbana::daemon::MONITOR | zirbana::daemon::LIVENESS);
            let kept = self.specifications.keys().filter(|address| matches!(address.segments(), [Segment::Machine(on), Segment::Daemon(duty)] if on == name && needed(duty.as_ref())));
            let left = self.inventory.leaving.iter().filter(|(address, on)| *on == name && self.leaves(address));
            let left = left.map(|(address, _)| DesiredChange { part_of: Some(whole.clone()), ..DesiredChange::new(address.clone(), DesiredAction::Withdrawn, Value::Null) });
            let kept = kept.cloned().map(|daemon| DesiredChange::part(daemon, &whole, Value::Null)).chain(left);
            let services = services(name, &here, resources.containers.iter().filter(|container| container.on.name() == name), &self.placement.dependencies, recorded, &installs)?;
            let restored_contents = here
                .iter()
                .filter(|_| restores)
                .flat_map(|instance| instance.shares.iter().flat_map(Share::sources).unique().map(move |owner| DesiredChange::step(owner.clone(), Action::Keep).needing([instance.address()])));
            let supervised = daemons(name, resources.daemons.iter().filter(|daemon| daemon.on.name() == name && includes(&(&daemon.id).into())), &self.placement.dependencies)?;
            Ok(services.into_iter().chain(restored_contents).chain(supervised).chain(kept).collect())
        });
        let managed = resources.instances.iter().filter(|instance| instance.placed.machine().is_none()).map(|instance| {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_open = self.includes(&address) || self.state.record(&runtime).is_none_or(|record| record.current.is_none());
            let held = match self.inventory.managed.get(instance.name()).filter(|_| is_open) {
                Some(managed) => DesiredChange::new(runtime, DesiredAction::Supplied(acquisition_action(&managed.configuration.origin)), serde_json::to_value(&managed.configuration)?)
                    .needing(managed.configuration.machines.iter().map(Address::from)),
                None => DesiredChange::step(runtime, Action::Check),
            };
            Ok(contents(instance, &[], recorded, &includes).into_iter().chain([held]).collect())
        });
        let is_held = |address: &Address| self.state.record(address).is_some_and(|record| record.current.is_some());
        let creating = resources.instances.iter().flat_map(|instance| &instance.shares).filter(|share| share.owner.kind() == Kind::Database && share.origin == Origin::Create);
        let creating = creating
            .map(|share| &share.owner)
            .filter(|address| {
                let observed = self.inventory.live.get(*address).filter(|live| live.status != ObservedState::Unread);
                includes(address) && !self.inventory.copies.contains_key(*address) && observed.map_or_else(|| !is_held(address), |live| live.status == ObservedState::Absent)
            })
            .collect::<BTreeSet<_>>();
        let withheld = ExternalRequest::declared(self.planner.values().view()).flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect_vec());
        let withheld = withheld.collect::<BTreeSet<_>>();
        let is_due = |run: &zirbana_placement::resources::Run| match &run.trigger {
            _ if withheld.contains(&Address::from(&run.process)) => false,
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => false,
            Trigger::Seed(database) => creating.contains(&Address::from(&run.process.app).child(Segment::Database(database.clone()))),
            Trigger::Release => self.contents.get(run.process.app.name()).is_some_and(|contents| {
                let task = Address::from(&run.process);
                let is_finished = self.state.last_runs.get(&task).is_some_and(|last| last.has_finished(contents.identity));
                !is_finished || data_shares(&self.placement.dependencies, &resources.instances, &task).into_iter().any(|(_, share)| creating.contains(&share.owner) || !is_held(&share.owner))
            }),
        };
        let deployed = apps(&self.placement.dependencies, self.deployed(), &self.placement.processes, is_due)
            .map(|wanted| wanted.into_iter().filter(|step| !restores || !matches!(step.intent, DesiredAction::Task { .. })).collect::<Vec<_>>());
        let volumes = resources
            .volumes
            .iter()
            .map(|volume| {
                let runtime = machine_address(volume.on.name(), Some(Segment::Runtime));
                if restores {
                    Ok(DesiredChange::step(Address::from(&volume.id), Action::Keep).needing([runtime]))
                } else {
                    crate::containers::volumes::change(volume, runtime).map_err(DeploymentError::from)
                }
            })
            .collect();
        hosted.chain(managed).chain([deployed, volumes, Ok(self.copying().into_iter().collect())]).process_results(|wanted| wanted.flatten().collect())
    }

    fn is_loading(&self, owner: &Address) -> bool { self.inventory.copies.contains_key(owner) || self.state.awaited().contains(owner) }

    fn copying(&self) -> Option<DesiredChange> {
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let loading = shares.map(|share| &share.owner).filter(|owner| self.is_loading(owner)).collect::<BTreeSet<_>>();
        let original = self.review.original();
        let work = json!({ "environment": original.map(|original| original.environment), "resources": loading, "schedules": original.is_some_and(|original| original.schedules) });
        (!loading.is_empty()).then(|| DesiredChange::new(Segment::Backup.into(), DesiredAction::Step(Action::Run), work))
    }
}

// --- [RELATIONS]

struct Relations<'plan> {
    planning: &'plan Planning<'plan>,
    routes: BTreeMap<Address, Vec<&'plan Addressed>>,
    withdrawn: BTreeSet<Address>,
    callers: BTreeMap<&'plan Name, BTreeSet<&'plan Name>>,
    moving: BTreeSet<Segment>,
    places: BTreeMap<Segment, Place<'plan>>,
    started: BTreeMap<Address, Name>,
    restoring: BTreeSet<Name>,
    leaving: BTreeSet<Name>,
    former: BTreeSet<&'plan Domain>,
    unclaimed: BTreeMap<&'plan Name, BTreeMap<&'plan str, Storage<'plan>>>,
}

impl<'plan> Relations<'plan> {
    fn new(planning: &'plan Planning<'plan>) -> Result<Self, DeploymentError> {
        let (routes, connections) = (routed(&planning.placement), planning.placement.connections());
        let is_complete = planning.is_complete();
        let withdrawn = planning.published.iter().filter(|(owner, held)| is_complete && !(held.is_empty() || routes.contains_key(owner) || planning.is_kept(owner)));
        let withdrawn = withdrawn.map(|(owner, _)| owner.clone()).collect();
        let open = planning.state.records.iter().filter(|(address, record)| record.open().is_some() && address.kind() == Kind::Process && address.parent().is_some_and(|app| planning.includes(&app)));
        Ok(Self {
            planning,
            routes: routes.into_iter().filter(|(owner, _)| planning.includes(owner)).collect(),
            withdrawn,
            callers: grouped(
                connections
                    .keys()
                    .map(|[source, target]| (target.name(), [source.name()]))
                    .chain(planning.hosts().cartesian_product(&planning.placement.ingress).map(|(host, entry)| (host, [entry.name()]))),
            ),
            moving: planning.moving(),
            places: planning.named.assets().map(|asset| Ok((asset.address().root().clone(), Place::of(asset, planning.state.into())?))).collect::<Result<_, DeploymentError>>()?,
            started: open.filter_map(|(task, record)| Some((task.clone(), TaskRun::latest(record)?.machine?.name().clone()))).collect(),
            restoring: planning.unfinished()?.into_iter().map(|(_, publication)| publication.gateway.name().clone()).collect(),
            leaving: planning.leaving()?,
            former: dns::former(&planning.placement, planning.state)?,
            unclaimed: planning.hosts().map(|name| (name, planning.unclaimed(name))).filter(|(_, left)| !left.is_empty()).collect(),
        })
    }

    // --- [DECLARATIONS]

    fn entered(&self) -> Option<Address> {
        let gateway = self.planning.gateway.as_ref().filter(|_| !self.former.is_empty())?;
        Some(machine_address(gateway.name(), Some(Segment::Ingress)).child(Segment::Release))
    }

    fn traffic(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let Self { planning, routes: owners, withdrawn, .. } = self;
        let (named, gateway) = (planning.named, &planning.gateway);
        let Some(gateway) = gateway.as_ref().filter(|_| !owners.is_empty() || !withdrawn.is_empty()) else { return Ok(Vec::new()) };
        let is_proxied =
            |zone: &Address| owners.values().flatten().any(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some() && Address::from(route.address.zone.id()) == *zone);
        let tunnels = edge::tunnels(named).into_iter().filter(|(tunnel, _)| tunnel.parent().is_some_and(|zone| is_proxied(&zone))).flat_map(|(tunnel, (_, declared))| {
            let held = serde_json::to_value(&declared.origin).map(|work| DesiredChange::new(tunnel.clone(), DesiredAction::Supplied(acquisition_action(&declared.origin)), work));
            [held, Ok(DesiredChange::step(tunnel.child(Segment::Runtime), Action::Check))]
        });
        let publications = owners.iter().flat_map(|(owner, routes)| {
            let stated = routes.iter().map(|route| (route.address.fqdn.to_string(), Route { options: ResourceOptions::default(), edge: None, ..route.route.clone() })).collect::<Vec<_>>();
            let edges = routes.iter().filter_map(|route| Some((route.address.fqdn.to_string(), route.route.edge.as_ref()?))).collect::<BTreeMap<_, _>>();
            let intent = if owner.kind() == Kind::Container { DesiredAction::Recorded } else { DesiredAction::Workload };
            let hosts = routes.iter().filter(|route| route.route.visibility == Visibility::Public).map(|route| {
                let zone = Address::from(route.address.zone.id());
                let tunnel = route.route.edge.is_some().then(|| zone.child(Segment::Tunnel).child(Segment::Runtime));
                let entry = named.ingress.as_ref().filter(|_| route.route.edge.is_none());
                let (machine, addresses, ttl) = (entry.map(|entry| &entry.machine), entry.map(|entry| &entry.addresses), entry.and_then(|entry| entry.ttl));
                let work = json!({ "zone": zone, "edge": route.route.edge, "machine": machine, "addresses": addresses, "ttl": ttl });
                DesiredChange::new(Segment::Route(route.address.fqdn.clone()).into(), DesiredAction::Recorded, work).needing(tunnel.into_iter().chain([zone, owner.child(Segment::Ingress)]))
            });
            hosts.chain([DesiredChange::new(owner.child(Segment::Ingress), intent, json!({ "routes": stated, EDGES: edges }))]).collect::<Vec<_>>()
        });
        let left = withdrawn
            .iter()
            .map(|owner| DesiredChange::new(owner.child(Segment::Ingress), if owner.kind() == Kind::Container { DesiredAction::Withdrawn } else { DesiredAction::Step(Action::Remove) }, Value::Null));
        let proxy = serde_json::to_value(&named.ingress).map(|work| DesiredChange::new(machine_address(gateway.name(), Some(Segment::Ingress)), DesiredAction::Workload, work));
        Ok(tunnels.chain([proxy]).chain(publications.chain(left).map(Ok)).collect::<Result<_, serde_json::Error>>()?)
    }

    fn releases(&self) -> Vec<DesiredChange> {
        let planning = self.planning;
        let deployed = planning.deployed().map(|app| {
            let contents = planning.contents.get(app.id.name());
            let work = json!({ "identity": contents.map(|contents| contents.identity), "credentials": contents.map(|contents| &contents.credentials) });
            DesiredChange::new(Address::from(&app.id).child(Segment::Release), DesiredAction::Step(Action::Check), work)
        });
        let unused = planning.hosts().map(|name| DesiredChange::step(machine_address(name, Some(Segment::Artifacts)), Action::Check));
        let kept = deployed.chain(unused).collect::<Vec<_>>();
        let created = planning.topology.provided().filter(|network| network.origin == Origin::Create);
        let closing = created.map(|network| DesiredChange::step(Address::from(&network.id).child(Segment::Ingress).child(Segment::Release), Action::Check));
        if !planning.is_complete() {
            let refused = planning.inventory.unresolved().filter_map(|(subject, _)| subject).collect::<BTreeSet<_>>();
            return kept.into_iter().chain(closing.filter(|step| refused.contains(&step.address))).collect();
        }
        let retained = planning.published.iter().flat_map(|(_, held)| held.backends.keys()).collect::<BTreeSet<_>>();
        let has_routes = self.routes.keys().chain(&self.withdrawn).any(|owner| owner.kind() == Kind::Container);
        let removed = planning.undeclared().into_iter().map(|name| DesiredChange::new(Address::from(Segment::App(name)).child(Segment::Release), DesiredAction::Withdrawn, Value::Null));
        let is_shared = |instance: &&Instance<InstancePlacement>| {
            matches!(
                instance.placed.hosting,
                Hosting::Machine { engine: ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs, .. } | Hosting::Provider(_)
            )
        };
        let shares = planning.placement.resources.instances.iter().filter(is_shared).map(|instance| {
            let action = if unclaimed(instance, planning.state).is_empty() { Action::Check } else { Action::Remove };
            DesiredChange::step(instance.address().child(Segment::Release), action)
        });
        let hosts = planning.hosts().filter_map(|name| {
            let action = if self.unclaimed.contains_key(name) { Action::Remove } else { Action::Check };
            (action == Action::Remove || has_routes || retained.contains(name)).then(|| DesiredChange::step(machine_address(name, Some(Segment::Release)), action))
        });
        let entrances = self.leaving.iter().map(|left| machine_address(left, Some(Segment::Ingress)).child(Segment::Release));
        let entrances = entrances.chain(self.entered()).map(|entrance| DesiredChange::step(entrance, Action::Remove));
        kept.into_iter().chain(removed).chain(shares).chain(hosts).chain(closing).chain(entrances).collect()
    }

    // --- [ORDER]

    fn is_on(&self, asset: &Segment, host: &Name) -> bool { self.places.get(asset).is_some_and(|place| place.on() == Some(host)) }

    fn leaves(&self, asset: &Segment, host: &Name) -> bool { self.places.get(asset).is_some_and(|place| place.left() == Some(host)) }

    fn shares(&self, asset: &Segment, other: &Segment) -> bool { self.places.get(asset).zip(self.places.get(other)).is_some_and(|(place, other)| place.meets(other)) }

    fn moves_to(&self, asset: &Segment, host: &Name) -> bool { self.moving.contains(asset) && self.is_on(asset, host) }

    fn follows(&self, asset: &Segment, earlier: &Segment) -> bool {
        let [turn, before] = [asset, earlier].map(|asset| (self.moving.contains(asset), self.places.get(asset).is_some_and(|place| place.left().is_none()), asset));
        before < turn && self.shares(asset, earlier)
    }

    fn runs_on(&self, app: &Name, process: Option<&Name>, host: &Name) -> bool {
        let runs = self.planning.placement.processes.iter().filter(|run| run.process.app.name() == app && process.is_none_or(|process| run.process.process == *process && !run.trigger.is_task()));
        runs.flat_map(|run| run.on.keys()).any(|on| on.name() == host)
    }

    fn order(&self, of: &DesiredChange, on: &DesiredChange) -> Option<Order> {
        let Self { planning, routes, callers, started, restoring, leaving, .. } = self;
        let (topology, gateway) = (&planning.topology, &planning.gateway);
        let (needs, after) = (|holds: bool| holds.then_some(Order::Needs), |holds: bool| holds.then_some(Order::After));
        let (is_same, is_leaving) = (of.address.root() == on.address.root(), of.is_leaving());
        let enters_at = |asset: &Segment| gateway.as_ref().is_some_and(|gateway| self.moves_to(asset, gateway.name()));
        match (of.address.segments(), on.address.segments()) {
            ([Segment::Network(_), Segment::Subnet(_) | Segment::Ingress], [Segment::Network(_)])
            | ([Segment::Network(_), Segment::Ingress, Segment::Release], [Segment::Network(_), Segment::Ingress])
            | ([Segment::Zone(_), Segment::Tunnel, Segment::Runtime], [Segment::Zone(_), Segment::Tunnel])
            | ([Segment::Instance(_), Segment::Release], [Segment::Instance(_)])
            | ([Segment::Machine(_), Segment::Artifacts] | [Segment::Machine(_), Segment::Ingress, Segment::Release], [Segment::Machine(_), Segment::Runtime])
            | ([Segment::Machine(_), Segment::Daemons | Segment::Release], [Segment::Machine(_), Segment::Services])
            | ([Segment::App(_) | Segment::Container(_), Segment::Ingress], [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)]) => needs(is_same),

            ([Segment::Network(_), Segment::Subnet(_)], [Segment::Network(_), Segment::Subnet(_)]) => after(is_same && !is_leaving && on.is_leaving()),
            ([Segment::Network(_), Segment::Ingress], [Segment::Network(_), Segment::Subnet(_)])
            | ([Segment::Network(_), Segment::Subnet(_), Segment::Gateway | Segment::RouteTable], [Segment::Network(_), Segment::Ingress]) => needs(is_same && !is_leaving && !on.is_leaving()),
            ([Segment::Network(network), Segment::Subnet(cidr), Segment::Gateway | Segment::RouteTable], [Segment::Network(_), Segment::Subnet(held)])
            | ([Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable], [Segment::Network(_), Segment::Subnet(held), Segment::Gateway]) =>
                needs(is_same && !is_leaving && (cidr == held || topology.uplink(network, cidr).as_ref() == Some(held))),
            ([Segment::Network(_), Segment::Peering(peer)], [Segment::Network(network)]) => needs(!is_leaving && (is_same || peer == network)),
            ([Segment::Network(network), Segment::Subnet(_), Segment::RouteTable], [Segment::Network(_), Segment::Peering(peer)]) => needs(!on.is_leaving() && (is_same || network == peer)),
            ([Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable], [Segment::Machine(hop), Segment::Forwarding]) => needs(topology.routes_through(network, cidr, hop)),
            ([Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable], [Segment::Machine(host)]) =>
                needs(topology.routes_through(network, cidr, host)).or_else(|| after(topology.is_member(network, cidr, host))),
            ([Segment::Network(_), Segment::Peering(_)] | [Segment::Machine(_), Segment::Forwarding], [.., Segment::RouteTable]) => needs(is_leaving),
            ([Segment::Machine(host), Segment::Forwarding], [Segment::Network(network), Segment::Ingress]) => needs(!is_leaving && topology.joins(network, host)),
            ([Segment::Machine(host)], [Segment::Network(network)]) | ([Segment::Machine(host), Segment::Ingress], [Segment::Network(network), Segment::Ingress]) =>
                needs(topology.joins(network, host)),
            ([owner @ (Segment::App(_) | Segment::Container(_)), Segment::Ingress], [Segment::Machine(host), Segment::Daemons]) => {
                let targets = routes.get(&owner.clone().into()).into_iter().flatten().filter_map(|route| route.route.target.declared());
                let serving = targets.filter_map(|target| crate::network::ingress::served(&planning.placement, target));
                needs(gateway.as_ref().is_some_and(|gateway| gateway.name() == host) || serving.flat_map(|(machines, _)| machines).any(|machine| machine.name() == host))
            }

            ([Segment::Machine(host)], [Segment::Network(network), Segment::Subnet(cidr)]) => needs(topology.is_member(network, cidr, host)),
            ([Segment::Machine(host), Segment::Runtime | Segment::Forwarding], [Segment::Machine(other)]) => needs(is_same || !is_leaving && planning.way(host).any(|step| step == other)),
            ([Segment::Machine(host)], [asset @ (Segment::Image(_) | Segment::Address(_))]) => after(self.is_on(asset, host)),
            ([Segment::Machine(host)], [disk @ Segment::Disk(_)]) => after(!on.needs.contains(&of.address) && self.places.get(disk).is_some_and(|place| place.former() == Some(host))),
            ([Segment::Machine(host)], [disk @ Segment::Disk(_), Segment::Attachment, Segment::Release]) | ([disk @ Segment::Disk(_), Segment::Attachment], [Segment::Machine(host)]) =>
                needs(self.leaves(disk, host)),
            ([disk @ Segment::Disk(_), Segment::Attachment, Segment::Release], [Segment::Machine(host)]) =>
                needs(self.is_on(disk, host) && self.places.values().all(|place| place.left() != Some(host))),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Network(network), Segment::Ingress]) => needs(planning.way(host).any(|step| topology.joins(network, step))),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable]) =>
                needs(topology.is_member(network, cidr, host) && !topology.routes_through(network, cidr, host)),
            ([Segment::Machine(host), Segment::Runtime], [asset, Segment::Attachment]) => needs(self.is_on(asset, host) && !self.moves_to(asset, host)),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Machine(earlier), Segment::Runtime]) => after(restoring.contains(earlier) && !restoring.contains(host)),
            ([Segment::Machine(_), Segment::Daemons], [Segment::Instance(instance)]) =>
                after(crate::observation::collection::requested(planning.named) && planning.inventory.managed.contains_key(instance)),
            ([Segment::Backup], [Segment::Machine(host), Segment::Services]) => {
                let loading = planning.placement.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| planning.is_loading(&share.owner)));
                needs(loading.filter_map(|instance| instance.placed.machine()).any(|on| on.name() == host))
            }
            ([Segment::Machine(_), Segment::Daemons], [Segment::Backup]) => after(true),
            ([Segment::Instance(_)], [Segment::Backup]) =>
                needs(planning.placement.instance(&of.address).is_some_and(|instance| instance.shares.iter().any(|share| planning.is_loading(&share.owner)))),
            ([Segment::Machine(host), Segment::Services], [Segment::Machine(caller), Segment::Runtime]) =>
                after(!is_same && !self.planning.is_known(caller) && callers.get(host).is_some_and(|callers| callers.contains(caller))),
            ([Segment::App(app), Segment::Artifacts], [Segment::Machine(host), Segment::Runtime]) => needs(self.runs_on(app, None, host)),

            ([Segment::App(_), Segment::Process(_)], [Segment::Machine(host), Segment::Runtime]) => after(started.get(&of.address) == Some(host)),

            ([asset, Segment::Attachment], [earlier, Segment::Attachment]) | ([asset, Segment::Attachment, Segment::Release], [earlier, Segment::Attachment, Segment::Release]) =>
                after(self.follows(asset, earlier)),
            ([asset, Segment::Attachment], [other @ (Segment::Image(_) | Segment::Address(_))]) => after(self.shares(asset, other)),
            ([asset, Segment::Attachment], [Segment::Machine(host)]) => after(self.moving.contains(asset) && self.leaves(asset, host)),
            ([asset, Segment::Attachment], [Segment::App(app), Segment::Process(process)]) =>
                needs(planning.waits_for(&on.address).is_none() && planning.hosts().any(|host| self.moves_to(asset, host) && self.runs_on(app, Some(process), host))),
            ([asset, Segment::Attachment], [Segment::Machine(host), Segment::Services]) => needs(self.moves_to(asset, host)),
            ([asset, Segment::Attachment], [Segment::App(_) | Segment::Container(_), Segment::Ingress]) => needs(planning.waits_for(&on.address).is_none() && enters_at(asset)),
            ([Segment::Route(_)], [asset, Segment::Attachment]) => needs(enters_at(asset)),

            ([Segment::Machine(_), Segment::Ingress], [Segment::Machine(host), Segment::Runtime]) => needs(is_same).or_else(|| after(leaving.contains(host))),
            ([Segment::Container(_)], [Segment::Machine(_), Segment::Ingress]) => needs(planning.routes_container(&of.address)),
            ([Segment::App(_), Segment::Release], [Segment::App(_), _]) => needs(is_same && is_leaving).or_else(|| after(is_same)),
            ([Segment::App(app), Segment::Release], [Segment::Machine(host), Segment::Runtime]) => {
                let is_running = planning.running_apps().get(app).is_some_and(|hosts| hosts.contains(host));
                needs(is_running && is_leaving).or_else(|| after(is_running))
            }
            ([app @ Segment::App(_), Segment::Release], [Segment::Route(host)]) => after(routes.get(&app.clone().into()).into_iter().flatten().any(|route| route.address.fqdn == *host)),
            ([Segment::Machine(_), Segment::Release], [Segment::Route(host)]) =>
                needs(routes.iter().any(|(owner, routes)| owner.kind() == Kind::Container && routes.iter().any(|route| route.address.fqdn == *host))),
            ([Segment::App(_) | Segment::Machine(_), Segment::Release], [Segment::Machine(_), Segment::Ingress, Segment::Release])
            | ([Segment::Machine(_), Segment::Artifacts], [Segment::App(_), Segment::Release]) => Some(Order::After),
            ([Segment::Instance(_) | Segment::Machine(_), Segment::Release], [Segment::App(_), Segment::Release])
            | ([Segment::Machine(_), Segment::Release], [Segment::Container(_), Segment::Ingress])
            | (
                [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] | [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Machine(_), Segment::Ingress, Segment::Release],
                [Segment::Machine(_), Segment::Ingress],
            )
            | ([Segment::Network(_), Segment::Ingress, Segment::Release], [Segment::Machine(_), Segment::Ingress, Segment::Release])
            | ([Segment::Network(_) | Segment::Machine(_), Segment::Ingress, Segment::Release], [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Route(_)]) =>
                Some(Order::Needs),
            _ => None,
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn workload(address: &Address) -> Option<Address> {
    match address.segments() {
        [owner @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release] | [owner @ Segment::Container(_), Segment::Ingress] => Some(owner.clone().into()),
        _ => replacement::writer(address),
    }
}

pub(super) fn unit(address: &Address) -> Address {
    match address.segments() {
        [owner @ Segment::App(_), Segment::Artifacts | Segment::Ingress | Segment::Process(_) | Segment::Release]
        | [owner @ Segment::Container(_), Segment::Ingress]
        | [owner @ Segment::Instance(_), Segment::Runtime | Segment::Release] => owner.clone().into(),
        _ => address.clone(),
    }
}

impl Planner<'_> {
    pub(crate) fn includes(&self, placement: &Placement, address: &Address) -> bool {
        let requested = |owners: &BTreeSet<Address>| match replacement::writer(address) {
            Some(owner) => owners.contains(&owner),
            None => owners.iter().any(|owner| replacement::writer(owner).is_some()),
        };
        self.is_whole() || placement.selection.role(address) == Some(Role::Included) && self.review.recovery().is_none_or(requested)
    }

    pub(crate) fn serves(&self, placement: &Placement, machine: &Name) -> bool {
        let hosted = placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        self.is_whole()
            || self.review.recovery().is_some_and(|owners| owners.contains(&machine_address(machine, Some(Segment::Daemons))))
            || hosted.flat_map(|instance| &instance.shares).any(|share| self.includes(placement, &share.owner))
    }

    pub(crate) fn supervises(&self, placement: &Placement, machine: &Name) -> bool {
        let selected = |address: &Address| self.includes(placement, &claimed(address));
        let gateway = placement.ingress.as_ref().is_some_and(|on| on.name() == machine);
        self.serves(placement, machine)
            || placement.resources.daemons.iter().any(|daemon| daemon.on.name() == machine && selected(&(&daemon.id).into()))
            || placement
                .routes
                .iter()
                .filter_map(|route| route.route.target.declared())
                .any(|target| selected(target) && (gateway || crate::network::ingress::served(placement, target).is_some_and(|(on, _)| on.iter().any(|on| on.name() == machine))))
    }
}
