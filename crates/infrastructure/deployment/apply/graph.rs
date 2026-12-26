use core::{iter, net::Ipv4Addr, num::NonZero, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use bollard::models::HostConfig;
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::names::{Domain, Name};
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::route::{Addressed, Route, Visibility};
use zirbana::{app::App, app::process::Trigger, container::Lifetime, errors::grouped, hosting::ServiceKind, machine::Capacity, machine::assets::Asset};
use zirbana_docker::Label;
use zirbana_docker::containers::ports::{PublishedPort, publish};
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::replacement::stops_first;
use zirbana_docker::projects::{Observation, Storage};
use zirbana_machine::facts::Fact;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_placement::{catalog::ServiceEngine, placement::Placement, selection::Role};
use zirbana_postgres::installation::POOLER;
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason};
use zirbana_state::Scope;

use crate::application::task::{TaskRun, data_shares};
use crate::changes::{
    DesiredAction, DesiredChange, EDGES, ObservedState, Order, Reconciliation, ResourceObservation, acquisition_action, ancestors, apps, contents, daemons, machine_address, protected,
    resource_settings, services,
};
use crate::hosted::unclaimed;
use crate::ingress::{Publication, ROUTES, dns, edge, publications, routed};
use crate::inventory::{Inventory, Provision, Reached, ssh};
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::plan::Planner;
use crate::release::{Contents, Running, evidence, is_resumed};
use crate::state::{Snapshot, claimed, environment};
use crate::storage::{self, Place};
use crate::{DeploymentError, application::application, application::container::process_name};
use crate::{machines::servers, network::Topology};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONTAINERS: &str = "containers";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PLANS]

#[derive(Debug)]
pub(crate) struct Proposed {
    pub graph: Graph<Address, Value>,
    pub scope: Scope,
    pub refusals: BTreeMap<Address, String>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Assignment<'project> {
    #[deref]
    pub planner: Planner<'project>,
    pub placement: Placement,
    pub machines: BTreeMap<Name, Reached>,
    pub specifications: BTreeMap<Address, Value>,
    pub contents: BTreeMap<Name, Contents>,
}

#[derive(derive_more::Deref)]
pub(crate) struct Planning<'plan> {
    #[deref]
    assignment: &'plan Assignment<'plan>,
    pub topology: Topology<'plan>,
    pub inventory: &'plan Inventory,
    pub state: &'plan Snapshot,
    pub gateway: Option<Id<{ Kind::Machine }>>,
    published: Vec<(Address, Publication)>,
    kept: OnceLock<BTreeSet<String>>,
    running: OnceLock<BTreeMap<Name, BTreeSet<Name>>>,
}

impl<'plan> Planning<'plan> {
    pub(crate) fn new(assignment: &'plan Assignment<'plan>, inventory: &'plan Inventory, state: &'plan Snapshot) -> Result<Self, DeploymentError> {
        let gateway = crate::ingress::owner(&assignment.placement, state)?;
        let (topology, published) = (assignment.operator.topology(assignment.named), publications(state)?);
        Ok(Self { assignment, topology, inventory, state, gateway, published, kept: OnceLock::new(), running: OnceLock::new() })
    }

    pub(crate) fn proposed(&self) -> Result<Proposed, DeploymentError> {
        let relations = Relations::new(self)?;
        let wanted = [self.infrastructure()?, self.machines()?, self.workloads()?, relations.traffic()?, relations.releases()].concat();
        let unresolved = self.inventory.unresolved().filter_map(|(subject, reason)| Some((subject.filter(|subject| !matches!(subject.root(), Segment::Environment(_)))?, [reason])));
        let removing = relations.unclaimed.iter().map(|(name, left)| {
            let data = if left.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
            Ok((machine_address(name, Some(Segment::Release)), ResourceObservation { status: ObservedState::Same, effects: (Interruption::Service, data), shown: serde_json::to_value(left)? }))
        });
        let closing = ResourceObservation { status: ObservedState::Same, effects: (Interruption::None, DataEffect::None), shown: json!({ "hostnames": relations.former }) };
        let closing = relations.entered().map(|entered| Ok((entered, closing)));
        let live = self.inventory.live.iter().map(|(address, live)| Ok((address.clone(), live.clone()))).chain(removing).chain(closing).collect::<Result<_, serde_json::Error>>()?;
        let decisions = Reconciliation {
            state: self.state,
            standing: self.standing(),
            specifications: &self.specifications,
            live: &live,
            protected: protected(self.operator.document, Some(self.named)),
            stopping: self.stopping(),
            refusals: grouped::<_, _, Vec<_>>(unresolved).into_iter().map(|(subject, reasons)| (subject, reasons.join("\n"))).collect(),
        };
        let stays = |address: &Address| !(matches!(address.segments(), [Segment::Network(_) | Segment::Machine(_), Segment::Ingress] | [.., Segment::RouteTable]) || self.covers(address));
        let priced = |address: &Address| match address.segments() {
            [Segment::Machine(name)] => Some(self.inventory.machines.get(name).and_then(|machine| Some(machine.observed.as_ref()?.offer.prices.as_slice())).unwrap_or_default()),
            [Segment::Disk(name)] => Some(self.inventory.disks.get(name).map_or_default(slice::from_ref)),
            [Segment::Instance(_), Segment::Runtime] => {
                let name = self.placement.instance(address).map(Instance::name).filter(|name| self.inventory.managed.contains_key(*name))?;
                Some(self.inventory.databases.get(name).map_or_default(|offer| offer.prices.as_slice()))
            }
            _ => None,
        };
        let graph = decisions.graph(self.named.id.name(), wanted, |of, on| relations.order(of, on), stays, priced)?;
        let running = self.running_apps().iter().filter(|(name, _)| self.includes(&Segment::App((*name).clone()).into())).flat_map(|(_, on)| on);
        let placed = self.placement.processes.iter().filter(|run| self.includes(&(&run.process.app).into())).flat_map(|run| run.on.keys()).map(Id::name);
        let serving = running.chain(placed).chain(&relations.restoring).chain(relations.started.values()).collect::<BTreeSet<_>>();
        let (graph, _) = graph.select(|change| match change.address.segments() {
            _ if self.is_whole() => true,
            [Segment::Machine(name), Segment::Runtime | Segment::Artifacts] => serving.contains(name),
            [Segment::Machine(_), ..] => false,
            _ => self.covers(&change.address) || self.placement.refused.contains_key(&change.address),
        });
        let refusals = decisions.refusals.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).collect();
        let scope = self.scope(&graph);
        Ok(Proposed { graph, scope, refusals })
    }

    fn scope(&self, graph: &Graph<Address, Value>) -> Scope {
        if self.is_whole() {
            return Scope::everything();
        }
        let is_written = |change: &&Change<Address, Value>| change.action.is_change() || change.recorded && change.action == Action::Check;
        let extends = |change: &&Change<Address, Value>| match &change.reason {
            Reason::Missing | Reason::Unrecorded | Reason::Unfinished | Reason::Adopted(_) => true,
            Reason::Declared(fields) => ["name", "origin", "queues", "streams", "structure"].into_iter().any(|field| fields.contains(field)),
            _ => false,
        };
        let changed = graph.iter().filter(is_written).map(|change| claimed(&change.address));
        let extended = graph.changes().filter(extends).filter_map(|change| change.part_of.clone()).filter(|whole| whole.kind() == Kind::Instance);
        let apps = self.deployed().map(|app| &app.id).chain(&self.apps).map(Address::from);
        let servers = self.placement.resources.instances.iter().filter(|instance| instance.category != ServiceKind::ReverseProxy).map(Instance::address).filter(|address| self.includes(address));
        let is_enrolled = |name: &Name| self.state.hosts.get(name).is_some_and(|known| self.presented(name).is_none_or(|presented| presented == *known));
        let enrolling = graph.iter().filter_map(|change| match change.address.segments() {
            [Segment::Machine(name), Segment::Runtime] if !is_enrolled(name) => Some(machine_address(name, None)),
            _ => None,
        });
        let is_restated = self.state.key().is_none() || self.state.declared.as_deref() != Some(&self.state.declaration(self.named));
        let written = changed.chain(extended).chain(apps).chain(servers).chain(enrolling).chain(is_restated.then(environment));
        Scope::write(written).reading(graph.iter().map(|change| change.address.clone()).chain([environment()]))
    }

    // --- [FACTS]

    pub(crate) fn includes(&self, address: &Address) -> bool { self.is_whole() || self.placement.selection.role(address) == Some(Role::Included) }

    fn covers(&self, address: &Address) -> bool { ancestors(address).any(|above| self.includes(&above)) }

    pub(crate) fn includes_placed(&self, address: &Address) -> bool { ancestors(address).any(|above| self.placement.selection.role(&above).is_some()) }

    pub(crate) fn is_complete(&self) -> bool { self.is_whole() && self.placement.refused.is_empty() && !self.inventory.is_partial() }

    fn hosts(&self) -> impl Iterator<Item = &'plan Name> + use<'plan> { self.named.machines.iter().map(|machine| machine.id.name()) }

    fn standing(&self) -> BTreeSet<Address> {
        let stands = |address: &&Address| match address.segments() {
            [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime] => self.is_up(address),
            [Segment::App(_) | Segment::Container(_) | Segment::Instance(_) | Segment::Daemon(_) | Segment::Queue(_) | Segment::Stream(_) | Segment::Route(_), ..]
            | [Segment::Machine(_), Segment::Daemon(_) | Segment::Ingress | Segment::Release, ..] => true,
            _ => false,
        };
        self.state.standing().filter(stands).chain(&self.inventory.standing).cloned().collect()
    }

    fn stopping(&self) -> BTreeSet<Address> {
        let held = |address: &Address, on: &Name| {
            let units = self.units(address);
            self.observed(on).into_iter().flat_map(|observed| &observed.containers).filter(move |held| name_of(held).is_some_and(|name| units.contains(name)))
        };
        let processes = self.placement.processes.iter().filter(|run| !run.trigger.is_task()).filter_map(|run| {
            let address = Address::from(&run.process);
            let ports = run.port.zip(run.published).map(|(port, published)| publish([PublishedPort::tcp(port, Ipv4Addr::LOCALHOST.into(), Some(published))]));
            let next = |host: HostConfig| HostConfig { port_bindings: ports.clone(), device_requests: host.device_requests.filter(|_| run.gpus.is_some()), ..host };
            run.on.keys().into_iter().any(|on| held(&address, on.name()).any(|held| stops_first(held, next))).then_some(address)
        });
        let containers = self.placement.resources.containers.iter().map(|container| (Address::from(&container.id), container.on.name()));
        let containers = containers.filter(|(address, on)| held(address, on).any(|held| stops_first(held, |host| host)));
        processes.chain(containers.map(|(address, _)| address)).collect()
    }

    fn is_up(&self, address: &Address) -> bool {
        let (placed, container) = (self.placed(address), self.placement.resources.containers.iter().find(|held| Address::from(&held.id) == *address));
        let is_expiring = container.is_some_and(|held| matches!(held.lifetime, Lifetime::Expiring { .. }));
        let recorded = self.state.record(address).and_then(|record| record.outputs()?.values.get(CONTAINERS)?.as_object());
        let is_present = |on: &Name, unit: &str, id: Option<&str>| {
            let held = self.inventory.machines.get(on).and_then(|machine| machine.host.as_ref()?.containers()?.get(unit));
            self.is_silent(on) || held.is_some_and(|held| held.running && id.is_none_or(|id| held.id == id))
        };
        let is_same = |(unit, id): (&String, &Value)| placed.iter().any(|(on, held)| held == unit && is_present(on, unit, id.as_str()));
        is_expiring || !placed.is_empty() && placed.iter().all(|(on, unit)| is_present(on, unit, None)) && recorded.into_iter().flatten().all(is_same)
    }

    pub(super) fn placed(&self, address: &Address) -> Vec<(&Name, String)> {
        let (project, Placement { resources, processes, .. }) = (&self.operator.project, &self.placement);
        match address.segments() {
            [Segment::Container(name)] => resources.containers.iter().filter(|held| held.id.name() == name).map(|held| (held.on.name(), project.container_name(name))).collect(),
            [Segment::Instance(_), Segment::Runtime] => {
                let held = self.placement.instance(address).and_then(|held| Some((held, held.placed.machine()?.name())));
                let units = held.into_iter().flat_map(|(held, on)| {
                    let pooler = matches!(held.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. }).then_some(Some(POOLER));
                    iter::once(None).chain(pooler).filter_map(move |role| Some((on, unit(project, held.name(), role).ok()?)))
                });
                units.collect()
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

    pub(crate) fn units(&self, address: &Address) -> BTreeSet<String> { self.placed(address).into_iter().map(|(_, unit)| unit).collect() }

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

    pub(crate) fn kept_units(&self) -> &BTreeSet<String> {
        self.kept.get_or_init(|| self.state.kept_units(&self.operator.project, &self.inventory.awaited, |address| self.placement.dependencies.declares(address)))
    }

    pub(crate) fn running_apps(&self) -> &BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.machines.iter().filter_map(|(on, reached)| Some((on, &reached.engine.as_ref()?.2.listed)));
        let held = observed.flat_map(|(on, listed)| listed.iter().map(move |held| (on, held))).filter(|(_, held)| self.operator.project.runs_currently(held));
        self.running.get_or_init(|| grouped(held.filter_map(|(on, held)| Some((self.current(application(held)?), [on.clone()])))))
    }

    pub(crate) fn current(&self, app: Name) -> Name { self.operator.document.apps.iter().find(|declared| declared.names().any(|name| *name == app)).map_or(app, |declared| declared.id.name().clone()) }

    pub(crate) fn leaving(&self) -> Result<BTreeSet<Name>, DeploymentError> {
        let published = publications(self.state)?.into_iter().map(|(_, held)| held.gateway).collect::<BTreeSet<_>>();
        let is_entrance = |labels: Option<&HashMap<String, String>>| self.operator.project.owns(labels) && labelled(labels, WorkloadLabel::Ingress).is_some();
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
        let open = open.filter(|(address, ..)| address.parent().is_some_and(|owner| self.includes(&owner)));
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

    pub(crate) fn deployed(&self) -> impl Iterator<Item = &'plan App> {
        let placed = self.placement.processes.iter().map(|run| &run.process.app).collect::<BTreeSet<_>>();
        self.operator.document.apps.iter().filter(move |app| placed.contains(&app.id) && self.includes(&(&app.id).into()))
    }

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
        let assets = self.named.assets().flat_map(|asset| {
            let held = storage::work(asset, self.named).map(|work| DesiredChange::new(asset.address(), DesiredAction::Supplied(acquisition_action(asset.origin())), work).needing(asset.dependency()));
            let attachment = asset.address().child(Segment::Attachment);
            let attached = match asset.attachment() {
                Some(target) => Some(serde_json::to_value(target).map(|work| DesiredChange::new(attachment, DesiredAction::Supplied(Action::Update), work).needing([asset.address(), target.into()]))),
                None =>
                    self.state.record(&attachment).filter(|record| !record.is_vacant()).map(|_| Ok(DesiredChange::new(attachment, DesiredAction::Withdrawn, Value::Null).needing([asset.address()]))),
            };
            iter::once(held).chain(attached)
        });
        let is_reviewed = |address: &Address| !matches!(address.segments(), [Segment::Network(name), Segment::Subnet(_), ..] if !self.inventory.connectivity.contains_key(name));
        let left = self.topology.obsolete(self.state).into_iter().filter(is_reviewed).map(|address| Ok(DesiredChange::new(address, DesiredAction::Withdrawn, Value::Null)));
        Ok(zones.chain(networks).chain(assets).chain(left).collect::<Result<_, serde_json::Error>>()?)
    }

    fn machines(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let machines = self.named.machines.iter().flat_map(|host| {
            let (name, observed) = (host.id.name(), self.inventory.machines.get(host.id.name()));
            let held = match host.capacity {
                Capacity::Ssh(_) => Ok(DesiredChange::new(machine_address(name, None), DesiredAction::Step(Action::Check), json!({ "hostKey": self.presented(name) }))),
                _ => servers::work(host).map(|work| DesiredChange::new(machine_address(name, None), DesiredAction::Supplied(acquisition_action(&host.origin)), work)),
            };
            let facts = observed.filter(|seen| seen.provision != Some(Provision::Allocate)).and_then(|seen| seen.host.as_ref()).filter(|facts| !facts.bootstrap);
            let (action, work) = match facts {
                Some(ssh::Observation { docker: Ok(ssh::Docker { id, missing_registries: Fact(Ok(missing)), .. }), .. }) if !missing.is_empty() =>
                    (Action::Update, json!({ "engine": id, "registries": missing })),
                Some(facts) => (Action::Check, json!({ "engine": facts.engine() })),
                None if self.is_silent(name) => (Action::Check, Value::Null),
                None => (Action::Create, json!({ "docker": zirbana_machine::docker::RELEASE.to_string() })),
            };
            [held, Ok(DesiredChange::new(machine_address(name, Some(Segment::Runtime)), DesiredAction::Step(action), work))]
        });
        Ok(machines.collect::<Result<_, serde_json::Error>>()?)
    }

    fn workloads(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let (resources, includes) = (&self.placement.resources, |address: &Address| self.includes(address));
        let recorded = &self.state.services;
        let hosted = self.hosts().map(|name| {
            let here = resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == name)).collect::<Vec<_>>();
            let whole = machine_address(name, Some(Segment::Daemons));
            let serves = here.iter().flat_map(|instance| &instance.shares).any(|share| self.includes(&share.owner));
            let kept = self.specifications.keys().filter(|address| serves && matches!(address.segments(), [Segment::Machine(on), Segment::Daemon(_)] if on == name));
            let left = self.inventory.leaving.iter().filter(|(address, on)| *on == name && self.leaves(address));
            let left = left.map(|(address, _)| DesiredChange { part_of: Some(whole.clone()), ..DesiredChange::new(address.clone(), DesiredAction::Withdrawn, Value::Null) });
            let kept = kept.map(|daemon| DesiredChange::part(daemon.clone(), &whole, Value::Null)).chain(left).collect();
            let services = services(name, &here, resources.containers.iter().filter(|container| container.on.name() == name), recorded, &includes)?;
            Ok([services, daemons(name, resources.daemons.iter().filter(|daemon| daemon.on.name() == name && includes(&(&daemon.id).into())))?, kept].concat())
        });
        let managed = resources.instances.iter().filter(|instance| instance.placed.machine().is_none()).map(|instance| {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_open = self.includes(&address) || self.state.record(&runtime).is_none_or(|record| record.standing.is_none());
            let held = match self.inventory.managed.get(instance.name()).filter(|_| is_open) {
                Some(managed) => DesiredChange::new(runtime, DesiredAction::Supplied(acquisition_action(&managed.configuration.origin)), serde_json::to_value(&managed.configuration)?)
                    .needing(managed.configuration.machines.iter().map(Address::from)),
                None => DesiredChange::step(runtime, Action::Check),
            };
            Ok([contents(instance, &[], recorded, &includes), vec![held]].concat())
        });
        let is_held = |address: &Address| self.state.record(address).is_some_and(|record| record.standing.is_some());
        let is_due = |run: &zirbana_placement::resources::Run| match &run.trigger {
            Trigger::Continuous => false,
            Trigger::Seed(database) => !is_held(&Address::from(&run.process.app).child(Segment::Database(database.clone()))),
            Trigger::Release => self.contents.get(run.process.app.name()).is_some_and(|contents| {
                let is_finished = self.state.last_runs.get(&Address::from(&run.process)).is_some_and(|last| last.has_finished(contents.identity));
                !is_finished || data_shares(&self.placement.dependencies, &resources.instances, &run.process.app).into_iter().any(|(_, share)| !is_held(&share.owner))
            }),
        };
        let deployed = apps(&self.placement.dependencies, self.deployed(), &self.placement.processes, is_due);
        hosted.chain(managed).chain([deployed]).collect::<Result<Vec<_>, DeploymentError>>().map(|wanted| wanted.concat())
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
        let (routes, connections) = (routed(&planning.placement), planning.placement.connections(&planning.operator.document.apps));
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
            places: planning.named.assets().map(|asset| Ok((asset.address().root().clone(), Place::of(asset, planning.state)?))).collect::<Result<_, DeploymentError>>()?,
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
            let work = json!({ "identity": planning.contents.get(app.id.name()).map(|contents| contents.identity) });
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
        let is_shared = |instance: &&Instance<InstancePlacement>| matches!(instance.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. } | Hosting::Provider(_));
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

    fn is_on(&self, asset: &Segment, host: &Name) -> bool { self.places.get(asset).is_some_and(|place| place.on == Some(host)) }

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
        let takes_over = |host: &Name| self.places.values().any(|place| place.on == Some(host) && place.left().is_some());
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

            ([Segment::Machine(host)], [Segment::Network(network), Segment::Subnet(cidr)]) => needs(topology.is_member(network, cidr, host)),
            ([Segment::Machine(host), Segment::Runtime | Segment::Forwarding], [Segment::Machine(other)]) => needs(is_same || !is_leaving && planning.way(host).any(|step| step == other)),
            ([Segment::Machine(host)], [asset @ (Segment::Image(_) | Segment::Address(_))]) => after(self.is_on(asset, host)),
            ([Segment::Machine(host)], [disk @ Segment::Disk(_)]) => after(self.places.get(disk).is_some_and(|place| place.from.as_ref() == Some(host))),
            ([Segment::Machine(host)], [disk @ Segment::Disk(_), Segment::Attachment]) => after(self.leaves(disk, host) && !takes_over(host)),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Network(network), Segment::Ingress]) => needs(planning.way(host).any(|step| topology.joins(network, step))),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable]) =>
                needs(topology.is_member(network, cidr, host) && !topology.routes_through(network, cidr, host)),
            ([Segment::Machine(host), Segment::Runtime], [asset, Segment::Attachment]) => needs(self.is_on(asset, host) && !self.moves_to(asset, host)),
            ([Segment::Machine(host), Segment::Runtime], [Segment::Machine(earlier), Segment::Runtime]) => after(restoring.contains(earlier) && !restoring.contains(host)),
            ([Segment::Machine(host), Segment::Services], [Segment::Machine(caller), Segment::Runtime]) =>
                after(!is_same && !self.planning.is_known(caller) && callers.get(host).is_some_and(|callers| callers.contains(caller))),
            ([Segment::App(app), Segment::Artifacts], [Segment::Machine(host), Segment::Runtime]) => needs(self.runs_on(app, None, host)),

            ([Segment::App(_), Segment::Process(_)], [Segment::Machine(host), Segment::Runtime]) => after(started.get(&of.address) == Some(host)),

            ([asset, Segment::Attachment], [earlier, Segment::Attachment]) => after(self.follows(asset, earlier)),
            ([asset, Segment::Attachment], [other @ (Segment::Image(_) | Segment::Address(_))]) => after(self.shares(asset, other)),
            ([asset, Segment::Attachment], [Segment::Machine(host)]) => after(self.moving.contains(asset) && self.leaves(asset, host)),
            ([asset, Segment::Attachment], [Segment::App(app), Segment::Process(process)]) =>
                needs(self.planning.hosts().any(|host| self.moves_to(asset, host) && self.runs_on(app, Some(process), host))),
            ([asset, Segment::Attachment], [Segment::Machine(host), Segment::Services]) => needs(self.moves_to(asset, host)),
            ([asset, Segment::Attachment], [Segment::App(_) | Segment::Container(_), Segment::Ingress]) | ([Segment::Route(_)], [asset, Segment::Attachment]) => needs(enters_at(asset)),

            ([Segment::Machine(_), Segment::Ingress], [Segment::Machine(host), Segment::Runtime]) => needs(is_same).or_else(|| after(leaving.contains(host))),
            ([Segment::App(_), Segment::Release], [Segment::App(_), _]) => needs(is_same && is_leaving).or_else(|| after(is_same)),
            ([Segment::App(app), Segment::Release], [Segment::Machine(host), Segment::Runtime]) => {
                let is_running = planning.running_apps().get(app).is_some_and(|hosts| hosts.contains(host));
                needs(is_running && is_leaving).or_else(|| after(is_running))
            }
            ([app @ Segment::App(_), Segment::Release], [Segment::Route(host)]) => after(routes.get(&app.clone().into()).into_iter().flatten().any(|route| route.address.fqdn == *host)),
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
