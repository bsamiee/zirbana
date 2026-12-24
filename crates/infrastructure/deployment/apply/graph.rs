use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummary;
use itertools::Itertools;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::machine::{Asset, Capacity};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::route::{Route, Visibility};
use zirbana_costs::prices::Price;
use zirbana_docker::Project;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::POOLER;
use zirbana_placement::resources::Run;
use zirbana_placement::selection::Role;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement, ShareKind};
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Interruption, Invalid, Reason};
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use crate::application::application;
use crate::application::container::process_name;
use crate::application::task::{Attempt, Purpose};
use crate::ingress::{Publication, ROUTES, publications, retained_backends, routed};
use crate::inventory::{Inventory, Provision, Reached};
use crate::machines::servers;
use crate::network::Topology;
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::release::{Contents, Running, evidence, is_resumed};
use crate::state::{Snapshot, environment};
use crate::suppliers::{acquisition, change};
use crate::{DeploymentError, storage};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const CONTAINERS: &str = "containers";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Proposed {
    pub graph: Graph<Address, Value>,
    pub scope: Scope,
    pub refusals: BTreeMap<Address, String>,
}

pub(crate) struct Planning<'plan> {
    pub document: &'plan Document,
    pub named: &'plan Environment,
    pub project: &'plan Project,
    pub topology: Topology<'plan>,
    pub placement: &'plan Placement,
    pub inventory: &'plan Inventory,
    pub machines: &'plan BTreeMap<Name, Reached>,
    pub state: &'plan Snapshot,
    pub works: &'plan BTreeMap<Address, Value>,
    pub contents: &'plan BTreeMap<Name, Contents>,
    pub gateway: Option<Id<{ Kind::Machine }>>,
    pub is_whole: bool,
}

struct Changes<'run> {
    ordered: BTreeMap<Address, Change<Address, Value>>,
    refusals: BTreeMap<Address, String>,
    standing: BTreeSet<Address>,
    state: &'run Snapshot,
}

impl Changes<'_> {
    fn add(&mut self, address: Address, action: Action, needs: impl IntoIterator<Item = Address>) -> &mut Change<Address, Value> {
        let scope = address.segments().iter().find_map(|segment| if let Segment::Machine(name) = segment { Some(name.to_string()) } else { None });
        let reason = if action == Action::Check { Reason::Standing } else { Reason::Requested };
        let change = Change { dependencies: needs.into_iter().collect(), scope, reason, basis: None, recorded: false, ..change(self.state, address.clone(), action, Value::Null) };
        self.ordered.entry(address).or_insert(change)
    }

    fn supply(&mut self, address: Address, acquisition: Action, needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        self.converge(address, (acquisition, Action::Keep), needs, work)
    }

    fn workload(&mut self, address: Address, needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        self.converge(address, (Action::Create, Action::Check), needs, work)
    }

    fn tracked(&mut self, address: Address, needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        let record = self.state.record(&address);
        let (basis, open) = (record.and_then(Record::basis), record.and_then(Record::open).filter(|open| open.receipt.is_some()).map(|open| open.work.clone()));
        let change = self.workload(address, needs, work);
        (change.recorded, change.basis) = (true, basis);
        open.into_iter().for_each(|sent| change.work = sent);
        change
    }

    fn converge(&mut self, address: Address, (acquisition, settled): (Action, Action), needs: impl IntoIterator<Item = Address>, work: Value) -> &mut Change<Address, Value> {
        let standing = self.state.record(&address).and_then(|record| record.standing.as_ref()).map(|request| fields(&request.work, &work));
        let (action, reason) = match standing {
            None => (acquisition, Reason::Missing),
            Some(changed) if !changed.is_empty() => (Action::Update, Reason::Declared(changed)),
            Some(_) if self.standing.contains(&address) => (settled, Reason::Standing),
            Some(_) => (Action::Update, Reason::Drifted(BTreeSet::from([address.to_string()]))),
        };
        let planned = change(self.state, address.clone(), action, work);
        let reason = if planned.reason == Reason::Unfinished { planned.reason } else { reason };
        let is_recorded = planned.action != Action::Check;
        let change = Change { dependencies: needs.into_iter().collect(), recorded: is_recorded, basis: planned.basis.filter(|_| is_recorded), reason, ..planned };
        self.ordered.entry(address).insert_entry(change).into_mut()
    }

    fn withdraw(&mut self, address: Address, needs: impl IntoIterator<Item = Address>) {
        let removal = change(self.state, address.clone(), Action::Remove, Value::Null);
        self.ordered.insert(address, Change { dependencies: needs.into_iter().collect(), ..removal });
    }

    fn graph(self, is_chosen: impl Fn(&Address) -> bool, effects: impl Fn(&Change<Address, Value>) -> (Interruption, DataEffect, Option<Vec<Charge>>)) -> Result<(Graph<Address, Value>, BTreeMap<Address, String>), Invalid<Address>> {
        let Self { ordered, refusals, state, .. } = self;
        let is_moved = |change: &Change<Address, Value>| {
            let held = state.record(&change.address).and_then(|record| record.standing.as_ref()).map(|request| &request.dependencies);
            change.action == Action::Keep && held.is_none_or(|held| change.needs() != held.iter().collect())
        };
        let changes = ordered.into_values().map(|change| {
            let action = if is_moved(&change) { Action::Update } else { change.action };
            let (interruption, data, cost) = effects(&change);
            Change { action, interruption, data, cost, ..change }
        });
        let changes = changes.collect::<Vec<_>>();
        let records = state.records.iter().filter(|(address, _)| changes.iter().any(|change| change.address == **address)).collect::<Vec<_>>();
        let (graph, _) = Graph::new(changes, records)?.select(|change| is_chosen(&change.address));
        let refusals = refusals.into_iter().filter(|(address, _)| graph.iter().any(|change| change.address == *address)).collect();
        Ok((graph, refusals))
    }

    fn all(&self, is_chosen: impl Fn(&[Segment]) -> bool) -> BTreeSet<Address> { self.ordered.keys().filter(|address| is_chosen(address.segments())).cloned().collect() }

    fn need(&mut self, address: &Address, needs: impl IntoIterator<Item = Address>) {
        let needed = needs.into_iter().filter(|needed| self.ordered.contains_key(needed)).collect::<Vec<_>>();
        self.ordered.get_mut(address).into_iter().for_each(|change| change.dependencies.extend(needed.iter().cloned()));
    }

    fn follow(&mut self, address: &Address, earlier: impl IntoIterator<Item = Address>) {
        if let Some(change) = self.ordered.get_mut(address) {
            change.after.extend(earlier);
        }
    }

    fn refuse(&mut self, subject: &Address, reason: String) {
        let above = iter::successors(Some(subject.clone()), Address::parent).find(|above| self.ordered.keys().any(|address| above.contains(address)));
        let dependents = above.map_or_default(|above| self.ordered.keys().filter(|address| above.contains(address) && *address != subject).cloned().collect::<Vec<_>>());
        let change = self.add(subject.clone(), Action::Run, []);
        (change.action, change.recorded, change.basis) = (Action::Run, false, None);
        let refusal = self.refusals.remove(subject).into_iter().chain([reason]).join("\n");
        self.refusals.insert(subject.clone(), refusal);
        dependents.into_iter().for_each(|address| self.need(&address, [subject.clone()]));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn machine(name: &Name, part: Option<Segment>) -> Address { part.into_iter().fold(Segment::Machine(name.clone()).into(), |address: Address, part| address.child(part)) }

fn fields(held: &Value, work: &Value) -> BTreeSet<String> {
    let changed = held.as_object().zip(work.as_object()).map(|(held, work)| held.keys().chain(work.keys()).filter(|field| held.get(*field) != work.get(*field)).cloned().collect());
    changed.unwrap_or_else(|| if held == work { BTreeSet::new() } else { BTreeSet::from(["its settings".to_owned()]) })
}

fn app(app: &App, part: Segment) -> Address { Address::from(&app.id).child(part) }

impl<'plan> Planning<'plan> {
    pub(crate) fn proposed(&self) -> Result<Proposed, DeploymentError> {
        let mut changes = Changes { ordered: BTreeMap::new(), refusals: BTreeMap::new(), standing: self.standing(), state: self.state };
        self.networks(&mut changes)?;
        self.assets(&mut changes)?;
        self.machines(&mut changes)?;
        self.forwarding(&mut changes)?;
        self.services(&mut changes)?;
        self.daemons(&mut changes)?;
        self.apps(&mut changes)?;
        self.routes(&mut changes)?;
        self.moves(&mut changes);
        self.releases(&mut changes)?;
        self.refused().for_each(|(subject, reason)| changes.refuse(&subject, reason));
        self.settle_unselected(&mut changes);
        let running = self.running_apps().into_iter().filter(|(name, _)| self.includes(&Segment::App(name.clone()).into())).flat_map(|(_, on)| on);
        let placed = self.placement.processes.iter().filter(|run| self.includes(&(&run.process.app).into())).flat_map(|run| run.on.keys().into_iter().map(|on| on.name().clone()));
        let serving = running.chain(placed).collect::<BTreeSet<_>>();
        let is_chosen = |address: &Address| match address.segments() {
            _ if self.is_whole => true,
            [Segment::Machine(name), Segment::Runtime | Segment::Artifacts] => serving.contains(name),
            [Segment::Machine(_), ..] => false,
            _ => iter::successors(Some(address.clone()), Address::parent).any(|above| self.includes(&above)),
        };
        let refused = |invalid: Invalid<Address>| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: invalid.to_string() };
        let (graph, refusals) = changes.graph(is_chosen, |change| self.effects(change)).map_err(refused)?;
        let scope = self.scope(&graph);
        Ok(Proposed { graph, scope, refusals })
    }

    fn scope(&self, graph: &Graph<Address, Value>) -> Scope {
        if self.is_whole {
            return Scope::everything();
        }
        let is_shared = |address: &Address| matches!(address.segments().first(), Some(Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_)));
        let root = |address: &Address| address.segments().first().cloned().map(Address::from);
        let gains = |change: &Change<Address, Value>| match &change.reason {
            Reason::Missing | Reason::Unfinished => true,
            Reason::Declared(fields) => ["extensions", "queues", "streams"].into_iter().any(|field| fields.contains(field)),
            _ => false,
        };
        let changed = graph.changes().filter_map(|change| if is_shared(&change.address) { Some(change.address.clone()) } else { root(&change.address) });
        let extended = graph.changes().filter(|change| gains(change)).filter_map(|change| change.part_of.clone().filter(|whole| whole.kind() == Kind::Instance));
        let chosen = graph.iter().filter_map(|change| root(&change.address)).filter(|address| address.kind() != Kind::Instance && !is_shared(address) && self.includes(address));
        let unknown = graph.iter().filter_map(|change| if let [Segment::Machine(name), Segment::Runtime] = change.address.segments() { Some(name) } else { None });
        let unknown = unknown.filter(|name| !self.state.contents.hosts.contains_key(*name)).map(|name| machine(name, None));
        let is_restated = self.state.key().is_none() || self.state.contents.declared.as_deref() != Some(&self.state.contents.declaration(&self.state.records, self.named));
        let restated = is_restated.then(environment);
        Scope::write(changed.chain(extended).chain(chosen).chain(unknown).chain(restated)).reading(graph.iter().map(|change| change.address.clone()).chain([environment()]))
    }

    fn settle_unselected(&self, changes: &mut Changes<'_>) {
        let is_opened = |address: &Address| matches!(address.segments(), [Segment::Network(_), Segment::Ingress]);
        let kept = changes.ordered.values_mut().filter(|change| !self.is_whole && change.recorded && change.action == Action::Update && !is_opened(&change.address));
        let kept = kept.filter(|change| !iter::successors(Some(change.address.clone()), Address::parent).any(|above| self.includes(&above)));
        kept.for_each(|change| (change.action, change.reason) = (Action::Keep, Reason::Standing));
    }

    // --- [EFFECTS]

    fn effects(&self, change: &Change<Address, Value>) -> (Interruption, DataEffect, Option<Vec<Charge>>) {
        let free = Some(Vec::new());
        match (change.address.segments(), change.action) {
            (_, Action::Keep | Action::Check) => (Interruption::None, DataEffect::None, free),
            ([Segment::Machine(name)], action) => {
                let price = self.inventory.machines.get(name).and_then(|machine| charges(&machine.observed.as_ref()?.offer.prices));
                if matches!(action, Action::Create | Action::Adopt) { (Interruption::None, DataEffect::None, price) } else { (Interruption::Service, DataEffect::Retained, price) }
            }
            ([Segment::Instance(_), Segment::Runtime], action) if let Some(name) = self.placement.instance(&change.address).map(Instance::name).filter(|name| self.inventory.managed.contains_key(*name)) => {
                let price = self.inventory.databases.get(name).and_then(|offer| charges(&offer.prices));
                if action == Action::Create { (Interruption::None, DataEffect::None, price) } else { (Interruption::Connections, DataEffect::Retained, price) }
            }
            ([Segment::Address(_), Segment::Attachment], Action::Update) if change.reason != Reason::Missing => (Interruption::Connections, DataEffect::None, free),
            ([Segment::Network(_), Segment::Ingress, Segment::Release] | [Segment::App(_) | Segment::Container(_), Segment::Ingress], Action::Update | Action::Remove) =>
                (Interruption::Connections, DataEffect::None, free),
            ([Segment::Snapshot(_) | Segment::Image(_)], _) => (Interruption::None, DataEffect::Copied, None),
            ([Segment::Disk(_) | Segment::Address(_)] | [Segment::Network(_), Segment::Subnet(_), Segment::Gateway], _) => (Interruption::None, DataEffect::None, None),
            ([Segment::App(_), Segment::Process(_)], Action::Run) => (Interruption::None, DataEffect::Unknown, free),
            ([Segment::App(_), Segment::Process(_)], Action::Update) => {
                let is_exclusive = ["published", "gpus"].into_iter().any(|held| change.work.get(held).is_some_and(|value| !value.is_null()));
                (if is_exclusive { Interruption::Service } else { Interruption::Connections }, DataEffect::Retained, free)
            }
            (_, Action::Create | Action::Adopt | Action::Run) => (Interruption::None, DataEffect::None, free),
            ([Segment::Instance(_), Segment::Runtime] | [Segment::Container(_) | Segment::Daemon(_)] | [Segment::Machine(_), Segment::Daemon(_)], _)
            | ([Segment::App(_) | Segment::Machine(_), Segment::Release], Action::Remove) => (Interruption::Service, DataEffect::Retained, free),
            ([.., Segment::Database(_)], _) => {
                let may_drop = change.work.pointer("/structure/allow").and_then(Value::as_array).is_some_and(|allowed| !allowed.is_empty());
                (Interruption::Unknown, if may_drop { DataEffect::Unknown } else { DataEffect::Retained }, free)
            }
            _ => (Interruption::None, DataEffect::Retained, free),
        }
    }

    // --- [FACTS]

    pub(crate) fn includes(&self, address: &Address) -> bool { self.is_whole || self.placement.selection.role(address) == Some(Role::Included) }

    pub(crate) fn includes_placed(&self, address: &Address) -> bool { iter::successors(Some(address.clone()), Address::parent).any(|above| self.placement.selection.role(&above).is_some()) }

    pub(crate) fn is_complete(&self) -> bool { self.is_whole && self.placement.refused.is_empty() && !self.inventory.partial() }

    fn refused(&self) -> impl Iterator<Item = (Address, String)> {
        let unresolved = self.inventory.unresolved().filter_map(|(subject, reason)| Some((subject?, reason)));
        unresolved.filter(|(subject, _)| subject.segments().first().is_none_or(|root| !matches!(root, Segment::Environment(_))))
    }

    fn standing(&self) -> BTreeSet<Address> {
        let observed = self.inventory.machines.values().filter_map(|machine| machine.host.as_ref()?.containers()).flatten().filter(|(_, held)| held.running);
        let running = observed.map(|(unit, held)| (unit.as_str(), held.id.as_str())).collect::<BTreeSet<_>>();
        let stands = |address: &Address| {
            let held = self.state.record(address).and_then(|record| record.outputs()?.values.get(CONTAINERS)?.as_object());
            let runs = held.map_or_else(
                || self.units(address).iter().all(|unit| running.iter().any(|(name, _)| name == unit)),
                |held| !held.is_empty() && held.iter().all(|(unit, id)| id.as_str().is_some_and(|id| running.contains(&(unit.as_str(), id)))),
            );
            match address.segments() {
                [Segment::Container(_)] | [Segment::Instance(_), Segment::Runtime] | [Segment::App(_), Segment::Process(_)] => runs,
                [Segment::App(_) | Segment::Instance(_) | Segment::Queue(_) | Segment::Stream(_) | Segment::Route(_) | Segment::Daemon(_), ..] | [_, Segment::Ingress | Segment::Daemon(_)] => true,
                _ => false,
            }
        };
        self.state.standing().filter(|address| stands(address)).chain(&self.inventory.standing).cloned().collect()
    }

    pub(crate) fn units(&self, address: &Address) -> BTreeSet<String> {
        match address.segments() {
            [Segment::Container(name)] => BTreeSet::from([self.project.container_name(name)]),
            [Segment::Instance(_), Segment::Runtime] => {
                let name = self.placement.instance(address).map(Instance::name);
                name.into_iter().flat_map(|name| [None, Some(POOLER)].map(|role| unit(self.project, name, role).ok())).flatten().collect()
            }
            [Segment::App(app), Segment::Process(process)] => {
                let run = self.placement.processes.iter().find(|run| run.process.app.name() == app && run.process.process == *process && !run.trigger.is_task());
                let copies = run.into_iter().flat_map(|run| run.on.values().into_iter()).copied().max();
                copies.into_iter().flat_map(|copies| (1..=copies.get()).filter_map(core::num::NonZero::new)).map(|replica| process_name(self.project, app, process, Some(replica))).collect()
            }
            _ => BTreeSet::new(),
        }
    }

    pub(crate) fn is_known(&self, name: &Name) -> bool {
        self.machines.contains_key(name) && self.inventory.machines.get(name).is_some_and(|machine| machine.provision.is_none() && machine.host.is_some())
    }

    pub(crate) fn has_undeclared(&self, machine: &Name) -> bool {
        let on = |held: &Id<{ Kind::Machine }>| held.name() == machine;
        let instances = self.placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(on)).map(|instance| instance.address().child(Segment::Runtime));
        let containers = self.placement.resources.containers.iter().filter(|container| on(&container.on)).map(|container| Address::from(&container.id));
        let declared = instances.chain(containers).flat_map(|address| self.units(&address)).collect::<BTreeSet<_>>();
        let observed = self.machines.get(machine).and_then(|reached| reached.engine.as_ref());
        observed.is_some_and(|(_, _, observed)| {
            let ours = observed.containers.iter().filter(|held| {
                let labels = zirbana_docker::containers::labels(held);
                self.project.owns(labels) && [zirbana_docker::Label::Session, zirbana_docker::Label::Manager].into_iter().all(|label| labelled(labels, label).is_none())
            });
            ours.filter_map(zirbana_docker::containers::name_of).any(|name| !declared.contains(name))
        })
    }

    pub(crate) fn running_apps(&self) -> BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.machines.iter().filter_map(|(on, reached)| Some((on, &reached.engine.as_ref()?.2.listed)));
        let held = observed.flat_map(|(on, listed)| listed.iter().filter(|held| self.project.runs_currently(held)).filter_map(move |held| Some((self.current(application(held)?), [on.clone()]))));
        grouped(held)
    }

    pub(crate) fn current(&self, app: Name) -> Name { self.document.apps.iter().find(|declared| declared.names().any(|name| *name == app)).map_or(app, |declared| declared.id.name().clone()) }

    pub(crate) fn leaving(&self) -> Result<BTreeSet<Name>, DeploymentError> {
        let Some(gateway) = &self.gateway else { return Ok(BTreeSet::new()) };
        let published = publications(self.state)?.into_iter().map(|(_, held)| held.gateway.name().clone()).collect::<BTreeSet<_>>();
        let is_entrance = |held: &ContainerSummary| self.project.owns(held.labels.as_ref()) && labelled(held.labels.as_ref(), WorkloadLabel::Ingress).is_some();
        let serves = |name: &Name| self.machines.get(name).and_then(|reached| reached.engine.as_ref()).is_some_and(|(_, _, observed)| observed.listed.iter().any(is_entrance));
        let named = self.named.machines.iter().map(|machine| machine.id.name());
        Ok(named.filter(|name| *name != gateway.name() && (published.contains(*name) || serves(name))).cloned().collect())
    }

    fn holds_unclaimed(&self, instance: &Instance<InstancePlacement>) -> bool {
        matches!(instance.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. } | Hosting::Provider(_)) && !crate::hosted::unclaimed(instance, self.state).is_empty()
    }

    fn joins(&self, network: &Name, machine: &Name) -> bool { self.topology.members().any(|(name, member)| name == network && member.name() == machine) }

    fn is_member(&self, network: &Name, cidr: &ipnet::IpNet, machine: &Name) -> bool {
        self.topology
            .provided()
            .any(|declared| declared.id.name() == network && declared.subnets.iter().any(|subnet| subnet.cidr == *cidr && subnet.machines.iter().any(|member| member.name() == machine)))
    }

    fn is_moving(&self, asset: Asset<'_>) -> bool {
        let planned = self.inventory.assets.iter().find(|(address, _)| *address == asset.address()).and_then(|(_, found)| found.as_ref());
        let held = asset.attachment().and_then(|machine| self.state.held(&machine.into()).ok()??.identity.id.into());
        matches!(asset, Asset::Address(_)) && planned.is_some_and(|found| found.observed.attachments().iter().any(|attachment| Some(&attachment.machine) != held.as_ref()))
    }

    fn basis(&self, address: &Address) -> Option<Uuid> { self.state.record(address).and_then(Record::basis) }

    fn work(&self, address: &Address, stated: Value) -> Value {
        match (stated, self.works.get(address)) {
            (Value::Object(mut stated), Some(Value::Object(known))) => {
                stated.extend(known.clone());
                Value::Object(stated)
            }
            (Value::Null, Some(known)) => known.clone(),
            (stated, _) => stated,
        }
    }

    // --- [INFRASTRUCTURE]

    fn networks(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let network = |name: &Name| Address::from(Segment::Network(name.clone()));
        let mut supply = |address: Address, acquisition, needs: Vec<Address>| {
            let work = self.topology.work(&address)?;
            _ = changes.supply(address, acquisition, needs, work);
            Ok::<_, DeploymentError>(())
        };
        for declared in self.topology.provided() {
            let parent = network(declared.id.name());
            supply(parent.clone(), acquisition(&declared.origin), Vec::new())?;
            if declared.origin == Origin::Create {
                supply(parent.child(Segment::Ingress), Action::Update, vec![parent.clone()])?;
            }
            for subnet in &declared.subnets {
                let segment = parent.child(Segment::Subnet(subnet.cidr));
                supply(segment.clone(), acquisition(&subnet.origin), vec![parent.clone()])?;
                if let Some(nat) = &subnet.nat {
                    supply(segment.child(Segment::Gateway), acquisition(&nat.origin), vec![segment])?;
                }
            }
        }
        for (local, peer) in self.topology.peerings() {
            supply(network(&local).child(Segment::Peering(peer.clone())), Action::Create, vec![network(&local), network(&peer)])?;
        }
        Ok(())
    }

    fn assets(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        self.named.assets().try_for_each(|asset| {
            _ = changes.supply(asset.address(), acquisition(asset.origin()), asset.dependency(), storage::work(asset, self.named)?);
            Ok(())
        })
    }

    fn machines(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let restoring = self.unfinished()?.into_iter().map(|(_, publication)| publication.gateway.name().clone()).collect::<BTreeSet<_>>();
        for host in &self.named.machines {
            let name = host.id.name();
            let subnets = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Subnet(cidr)] if self.is_member(network, cidr, name)));
            let networks = |of: &Name| self.topology.members().filter(|(_, member)| member.name() == of).map(|(network, _)| network.clone()).collect::<Vec<_>>();
            let admitted = |of: &Name| networks(of).into_iter().map(|network| Address::from(Segment::Network(network)).child(Segment::Ingress)).collect::<Vec<_>>();
            match host.capacity {
                Capacity::Ssh(_) => {
                    let host_key = self.machines.get(name).and_then(|reached| reached.connection.host_key().to_openssh().ok());
                    let login = changes.add(machine(name, None), Action::Check, subnets);
                    login.work = json!({ "hostKey": host_key });
                    login
                }
                _ => changes.supply(machine(name, None), acquisition(&host.origin), subnets, servers::work(host)?),
            };
            let captured = self.named.assets().filter(|asset| matches!(asset, Asset::Image(_)) && asset.machine() == Some(&host.id)).map(Asset::address);
            changes.follow(&machine(name, None), captured);
            let runtime = machine(name, Some(Segment::Runtime));
            let observed = self.inventory.machines.get(name);
            let is_prepared = observed.is_some_and(|held| held.provision != Some(Provision::Allocate) && held.host.as_ref().is_some_and(|facts| !facts.bootstrap));
            let prepared = changes.add(runtime.clone(), if is_prepared { Action::Check } else { Action::Create }, [machine(name, None)]);
            (prepared.reason, prepared.work) = if is_prepared {
                (Reason::Standing, json!({ "engine": observed.and_then(|held| held.host.as_ref()?.engine()) }))
            } else {
                (Reason::Missing, json!({ "docker": zirbana_machine::docker::RELEASE.to_string() }))
            };
            changes.need(&runtime, admitted(name));
            let jump = host.connection.jump.as_ref().map(Id::name);
            changes.need(&runtime, jump.into_iter().flat_map(|jump| admitted(jump).into_iter().chain([machine(jump, None)])));
            changes.follow(&runtime, restoring.iter().filter(|gateway| *gateway != name).map(|gateway| machine(gateway, Some(Segment::Runtime))));
        }
        for asset in self.named.assets() {
            let Some(target) = asset.attachment() else { continue };
            let attachment = asset.address().child(Segment::Attachment);
            _ = changes.supply(attachment.clone(), Action::Update, [asset.address(), machine(target.name(), None)], serde_json::to_value(target).map_err(DeploymentError::from)?);
            if !self.is_moving(asset) {
                changes.need(&machine(target.name(), Some(Segment::Runtime)), [attachment]);
            }
        }
        Ok(())
    }

    fn forwarding(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let gateways = self.topology.gateways().collect::<BTreeSet<_>>();
        for &gateway in &gateways {
            let needs = iter::once(machine(gateway, None)).chain(changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway))));
            _ = changes.supply(machine(gateway, Some(Segment::Forwarding)), Action::Update, needs, Value::Null);
        }
        for declared in self.topology.provided() {
            for subnet in &declared.subnets {
                let segment = Address::from(Segment::Network(declared.id.name().clone())).child(Segment::Subnet(subnet.cidr));
                let hops = subnet.routes.iter().map(|route| machine(route.via.name(), Some(Segment::Forwarding))).collect::<BTreeSet<_>>();
                let parts = changes.all(|segments| {
                    matches!(segments, [Segment::Network(name), Segment::Peering(_)] if name == declared.id.name())
                        || matches!(segments, [Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] if name == declared.id.name() && *cidr == subnet.cidr)
                });
                let table = segment.child(Segment::RouteTable);
                _ = changes.supply(table.clone(), Action::Update, hops.iter().cloned().chain(parts).chain([segment]), self.topology.work(&table)?);
                changes.follow(&table, subnet.machines.iter().map(|member| machine(member.name(), None)));
                let members = subnet.machines.iter().map(|member| machine(member.name(), Some(Segment::Runtime)));
                let is_gateway = |runtime: &Address| hops.iter().any(|hop| hop.parent() == runtime.parent());
                members.filter(|runtime| !is_gateway(runtime)).for_each(|runtime| changes.need(&runtime, [table.clone()]));
            }
        }
        let tables = changes.all(|segments| matches!(segments, [.., Segment::RouteTable]));
        let state = self.state;
        for (_, member) in self
            .topology
            .members()
            .filter(|(_, member)| !gateways.contains(member.name()) && state.record(&machine(member.name(), Some(Segment::Forwarding))).is_some_and(|record| !record.is_vacant()))
        {
            changes.withdraw(machine(member.name(), Some(Segment::Forwarding)), tables.iter().cloned().chain([machine(member.name(), None)]));
        }
        for (network, peer) in self.topology.obsolete_peerings(state) {
            changes.withdraw(Address::from(Segment::Network(network)).child(Segment::Peering(peer)), tables.clone());
        }
        Ok(())
    }

    // --- [WORKLOADS]

    fn services(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let bindings = Bindings::new(&self.placement.resources.instances);
        let callers = self.placement.processes.iter().filter_map(|run| Some((run, self.document.apps.iter().find(|app| app.id == run.process.app)?))).flat_map(|(run, app)| {
            let bound = bindings.resolve(app).filter_map(|(_, _, row)| if let Ok(Binding::Service(row)) = row { row.instance.placed.machine().map(Id::name) } else { None }).collect::<Vec<_>>();
            bound.into_iter().cartesian_product(run.on.keys().into_iter().map(Id::name))
        });
        let callers = grouped::<_, _, BTreeSet<_>>(callers.map(|(host, caller)| (host.clone(), [caller.clone()])));
        let gateway = self.placement.ingress.as_ref().map(Id::name);
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            let services = machine(name, Some(Segment::Services));
            changes.add(services.clone(), Action::Check, [machine(name, Some(Segment::Runtime))]);
            let peers = callers.get(name).into_iter().flatten().chain(gateway).filter(|peer| *peer != name && !self.is_known(peer));
            changes.follow(&services, peers.map(|peer| machine(peer, Some(Segment::Runtime))));
        }
        let instances = &self.placement.resources.instances;
        for instance in instances {
            let address = instance.address();
            let (on, runtime) = (instance.placed.machine(), address.child(Segment::Runtime));
            let proxies = instances.iter().filter(|proxy| interface(instance.category).routing == Routing::Proxied && proxy.category == ServiceKind::ReverseProxy && proxy.placed.machine() == on);
            let needs = proxies.chain([instance]).map(|used| used.address().child(Segment::Runtime)).collect::<Vec<_>>();
            let is_absent = self.state.record(&runtime).is_none_or(|record| record.standing.is_none());
            match (on, self.inventory.managed.get(instance.name()).filter(|_| is_absent || self.includes(&address))) {
                (Some(on), _) if self.includes(&address) => {
                    let work = self.work(&runtime, json!({ "category": instance.category, "major": instance.placed.major, "on": on }));
                    changes.workload(runtime, [], work).part_of = Some(machine(on.name(), Some(Segment::Services)));
                }
                (Some(on), _) => _ = changes.add(runtime, Action::Check, [machine(on.name(), Some(Segment::Runtime))]),
                (None, Some(managed)) => _ = changes.supply(runtime, Action::Create, [], serde_json::to_value(&managed.configuration)?),
                (None, None) => _ = changes.add(runtime, Action::Check, []),
            }
            changes.add(address.clone(), Action::Check, needs);
            for share in instance.shares.iter().filter(|share| self.includes(&share.owner)) {
                let work = match &share.kind {
                    ShareKind::Database { structure, extensions, settings, limits, queues, streams } => json!({
                        "name": share.native_name, "extensions": extensions, "settings": settings, "limits": limits, "structure": structure, "replicas": share.replicas,
                        "queues": queues, "streams": streams,
                    }),
                    kind => json!({ "name": share.native_name, "settings": kind }),
                };
                changes.workload(share.owner.clone(), [], self.work(&share.owner, work)).part_of = Some(address.clone());
                for message in share.kind.messages().filter(|message| message.name != share.owner) {
                    changes.workload(message.name.clone(), [share.owner.clone()], json!({ "name": message.native_name, "in": share.owner, "delivery": message.delivery }));
                }
            }
        }
        for container in self.placement.resources.containers.iter().filter(|container| self.includes(&(&container.id).into())) {
            let address = Address::from(&container.id);
            let work = stated(container, &["id", "env", "image", "aliases", "protect"])?;
            changes.workload(address.clone(), [], self.work(&address, work)).part_of = Some(machine(container.on.name(), Some(Segment::Services)));
        }
        Ok(())
    }

    fn daemons(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            changes.add(machine(name, Some(Segment::Daemons)), Action::Check, [machine(name, Some(Segment::Services))]);
        }
        let declared = self.placement.resources.daemons.iter().map(|daemon| Ok((Address::from(&daemon.id), daemon.on.name().clone(), stated(daemon, &["id", "env", "aliases", "protect"])?)));
        let kept = self
            .works
            .iter()
            .filter_map(|(address, work)| if let [Segment::Machine(on), Segment::Daemon(_)] = address.segments() { Some(Ok((address.clone(), on.clone(), work.clone()))) } else { None });
        for daemon in declared.chain(kept) {
            let (address, on, work): (_, _, _) = daemon.map_err(|error: serde_json::Error| DeploymentError::from(error))?;
            let is_kept = matches!(address.segments(), [Segment::Machine(_), _]);
            if self.includes(&address) || is_kept && self.serves(&on) {
                changes.workload(address.clone(), [], self.work(&address, work)).part_of = Some(machine(&on, Some(Segment::Daemons)));
            }
        }
        Ok(())
    }

    fn serves(&self, machine: &Name) -> bool {
        let here = self.placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        here.flat_map(|instance| &instance.shares).any(|share| self.includes(&share.owner))
    }

    fn apps(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let dependencies = &self.placement.dependencies;
        let waves = dependencies.waves().into_iter().enumerate().flat_map(|(wave, apps)| apps.into_iter().map(move |app| (app, wave))).collect::<BTreeMap<_, _>>();
        let runs = grouped::<_, _, Vec<_>>(self.placement.processes.iter().map(|run| (&run.process.app, [run])));
        for deployed in self.deployed() {
            let (id, artifacts) = (&deployed.id, app(deployed, Segment::Artifacts));
            let runs = runs.get(id).map_or(&[][..], Vec::as_slice);
            let hosts = runs.iter().flat_map(|run| run.on.keys()).map(Id::name).collect::<BTreeSet<_>>();
            let source = self.work(&artifacts, Value::Null);
            changes.workload(artifacts.clone(), hosts.iter().map(|host| machine(host, Some(Segment::Runtime))), source.clone());
            let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == Address::from(id)).map(|link| link.to.clone());
            let sent = dependencies.links().iter().filter(|link| link.relation == Relation::Uses && link.from == Address::from(id) && link.to.kind() != Kind::Process).map(|link| link.to.clone());
            let called = dependencies.producers(id).into_iter().filter(|called| waves.get(&called.app) < waves.get(id)).map(|called| Address::from(&called));
            let common = needed.chain(sent).chain(called).filter(|address| changes.ordered.contains_key(address)).chain([artifacts]).collect::<BTreeSet<_>>();
            let renewed =
                common.iter().find(|address| changes.ordered.get(*address).is_some_and(|held| held.action == Action::Create && held.address.kind() != Kind::Artifacts)).map(ToString::to_string);
            let work = |run: &Run| {
                let Value::Object(mut stated) = stated(run, &["process"])? else { return Ok(Value::Null) };
                let known = [source.clone(), self.work(&Address::from(id), Value::Null)];
                stated.extend(known.into_iter().filter_map(|known| if let Value::Object(known) = known { Some(known) } else { None }).flatten());
                Ok::<_, serde_json::Error>(Value::Object(stated))
            };
            let (tasks, continuous): (Vec<&Run>, Vec<&Run>) = runs.iter().partition(|run| run.trigger.is_task());
            let order = deployed.processes().filter_map(|(name, _)| tasks.iter().find(|run| run.process.process == *name)).map(|run| Address::from(&run.process)).collect::<Vec<_>>();
            for run in continuous {
                let started = changes.workload((&run.process).into(), common.iter().chain(&order).cloned(), work(run)?);
                renewed.iter().for_each(|renewed| started.require(renewed, self.basis(&(&run.process).into())));
            }
            for (position, task) in order.iter().enumerate() {
                let Some(run) = tasks.iter().find(|run| Address::from(&run.process) == *task) else { continue };
                let earlier = position.checked_sub(1).and_then(|earlier| order.get(earlier)).cloned();
                let is_due = self.is_due(run, changes)?;
                let stated = if matches!(run.trigger, Trigger::Seed(_)) { Value::Null } else { work(run)? };
                let planned = changes.tracked(task.clone(), common.iter().cloned().chain(earlier), stated);
                if planned.reason != Reason::Unfinished {
                    (planned.action, planned.reason) = if is_due { (Action::Run, Reason::Required(id.to_string())) } else { (Action::Check, Reason::Standing) };
                }
            }
        }
        Ok(())
    }

    fn is_due(&self, run: &Run, changes: &Changes<'_>) -> Result<bool, DeploymentError> {
        let app = Address::from(&run.process.app);
        match &run.trigger {
            Trigger::Continuous => Ok(false),
            Trigger::Seed(database) => {
                let database = Segment::Database(database.clone());
                Ok(changes.ordered.iter().any(|(address, change)| change.action == Action::Create && address.segments().last() == Some(&database) && app.contains(address)))
            }
            Trigger::Release => {
                let finished = self.state.record(&(&run.process).into()).and_then(|record| record.standing.as_ref()).map(Attempt::of).transpose()?.flatten();
                let identity = self.contents.get(run.process.app.name()).map(|contents| contents.identity);
                Ok(identity.is_some_and(|identity| finished.is_none_or(|finished| finished.purpose != Purpose::Release(identity))))
            }
        }
    }

    pub(crate) fn undeclared(&self) -> BTreeSet<Name> {
        let recorded = self.state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| if let [Segment::App(name), Segment::Release] = address.segments() { Some(name.clone()) } else { None });
        let running = self.running_apps().into_keys().chain(recorded).filter(|_| self.is_complete());
        running.filter(|name| self.deployed().all(|app| app.id.name() != name)).collect()
    }

    pub(crate) fn unfinished(&self) -> Result<Vec<(Address, Publication)>, DeploymentError> {
        let routes = routed(self.placement);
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
        self.document.apps.iter().filter(move |app| placed.contains(&app.id) && self.includes(&(&app.id).into()))
    }

    // --- [TRAFFIC]

    fn routes(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let mut owners = routed(self.placement);
        let held = if self.is_complete() { publications(self.state)? } else { Vec::new() };
        let withdrawn = held.into_iter().filter(|(owner, held)| !held.is_empty() && !owners.contains_key(owner)).map(|(owner, _)| owner).collect::<BTreeSet<_>>();
        owners.retain(|owner, _| self.includes(owner));
        let Some(gateway) = self.gateway.as_ref().map(Id::name).filter(|_| !owners.is_empty() || !withdrawn.is_empty()) else { return Ok(()) };
        let proxy = machine(gateway, Some(Segment::Ingress));
        let opened = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway)));
        changes.workload(proxy.clone(), iter::once(machine(gateway, Some(Segment::Runtime))).chain(opened), serde_json::to_value(&self.named.ingress)?);
        changes.follow(&proxy, self.leaving()?.iter().map(|left| machine(left, Some(Segment::Runtime))));
        for (tunnel, (zone, _)) in crate::ingress::edge::tunnels(self.named) {
            if owners.values().flatten().any(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some() && route.address.zone == *zone.id()) {
                changes.supply(tunnel.clone(), Action::Create, [], Value::Null);
                changes.add(tunnel.child(Segment::Runtime), Action::Check, [tunnel, proxy.clone()]);
            }
        }
        for (owner, routes) in &owners {
            let publication = owner.child(Segment::Ingress);
            let processes = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] if owner.segments() == segments.get(..1).unwrap_or_default()));
            let is_replaced = processes.iter().any(|process| changes.ordered.get(process).is_some_and(|change| change.action.is_change()));
            let stated = routes.iter().map(|route| (route.address.fqdn.to_string(), Route { options: ResourceOptions::default(), ..route.route.clone() })).collect::<Vec<_>>();
            let (needs, work) = (processes.into_iter().chain([proxy.clone()]).collect::<Vec<_>>(), json!({ "routes": stated }));
            let served = if owner.kind() == Kind::Container { changes.tracked(publication.clone(), needs, work) } else { changes.workload(publication.clone(), needs, work) };
            if is_replaced {
                served.require(owner, self.basis(&publication));
            }
            for route in routes.iter().filter(|route| route.route.visibility == Visibility::Public) {
                let host = Address::from(Segment::Route(route.address.fqdn.clone()));
                let zone = Address::from(&route.address.zone);
                changes.tracked(host.clone(), [publication.clone()], json!({ "zone": zone, "edge": route.route.edge, "at": self.named.ingress.as_ref().map(|ingress| &ingress.addresses) }));
                let tunnel = route.route.edge.is_some().then(|| zone.child(Segment::Tunnel).child(Segment::Runtime));
                changes.need(&host, iter::once(zone).chain(tunnel));
            }
        }
        for owner in withdrawn {
            let (publication, is_recorded) = (owner.child(Segment::Ingress), owner.kind() == Kind::Container);
            let basis = self.basis(&publication).filter(|_| is_recorded);
            let withdrawal = changes.add(publication, Action::Remove, [proxy.clone()]);
            (withdrawal.reason, withdrawal.recorded, withdrawal.basis) = (Reason::Undeclared, is_recorded, basis);
        }
        Ok(())
    }

    fn moves(&self, changes: &mut Changes<'_>) {
        for asset in self.named.assets().filter(|asset| self.is_moving(*asset)) {
            let Some(target) = asset.attachment() else { continue };
            let hosted = self.placement.runs_on(target).filter(|(run, _)| !run.trigger.is_task()).map(|(run, _)| Address::from(&run.process));
            let attachment = asset.address().child(Segment::Attachment);
            changes.need(&attachment, hosted.chain([machine(target.name(), Some(Segment::Services))]));
            if self.gateway.as_ref() == Some(target) {
                let published = changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Container(_), Segment::Ingress]));
                changes.need(&attachment, published);
                changes.all(|segments| matches!(segments, [Segment::Route(_)])).into_iter().for_each(|route| changes.need(&route, [attachment.clone()]));
            }
        }
    }

    // --- [RELEASES]

    fn releases(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let running = self.running_apps();
        for deployed in self.deployed() {
            let (id, release) = (Address::from(&deployed.id), app(deployed, Segment::Release));
            let parts = changes.all(|segments| segments.len() > 1 && id.segments() == segments.get(..1).unwrap_or_default());
            let hosts = routed(self.placement)
                .remove(&id)
                .into_iter()
                .flatten()
                .map(|route| Address::from(Segment::Route(route.address.fqdn.clone())))
                .filter(|host| changes.ordered.contains_key(host))
                .collect::<Vec<_>>();
            changes.add(release.clone(), Action::Check, []).work = json!({ "identity": self.contents.get(deployed.id.name()).map(|contents| contents.identity) });
            let held = running.get(deployed.id.name()).into_iter().flatten().map(|on| machine(on, Some(Segment::Runtime)));
            changes.follow(&release, parts.into_iter().chain(hosts).chain(held));
        }
        let committed = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            let unused = machine(name, Some(Segment::Artifacts));
            changes.add(unused.clone(), Action::Check, [machine(name, Some(Segment::Runtime))]);
            changes.follow(&unused, committed.iter().cloned());
        }
        if !self.is_complete() {
            return Ok(());
        }
        let remove = |planned: &mut Changes<'_>, address: Address, needs: Vec<Address>| planned.add(address, Action::Remove, needs).reason = Reason::Undeclared;
        let retained = retained_backends(self.state)?;
        for name in self.undeclared() {
            let id = Address::from(Segment::App(name.clone()));
            let release = id.child(Segment::Release);
            let withdrawal = Some(id.child(Segment::Ingress)).filter(|withdrawal| changes.ordered.contains_key(withdrawal));
            let hosts = running.get(&name).into_iter().flatten().map(|host| machine(host, Some(Segment::Runtime)));
            let basis = self.basis(&release);
            let removal = changes.add(release, Action::Remove, withdrawal.into_iter().chain(hosts));
            (removal.reason, removal.recorded, removal.basis) = (Reason::Undeclared, true, basis);
        }
        let released = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        changes.all(|segments| matches!(segments, [Segment::Machine(_), Segment::Artifacts])).iter().for_each(|unused| changes.follow(unused, released.iter().cloned()));
        let published = changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Route(_)]));
        for instance in self.placement.resources.instances.iter().filter(|instance| self.holds_unclaimed(instance)) {
            remove(changes, instance.address().child(Segment::Release), released.iter().cloned().chain([instance.address()]).collect());
        }
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            let containers = changes.all(|segments| matches!(segments, [Segment::Container(_), Segment::Ingress]));
            if retained.contains_key(name) || !containers.is_empty() || self.has_undeclared(name) {
                let action = if self.has_undeclared(name) { Action::Remove } else { Action::Check };
                let left = changes.add(machine(name, Some(Segment::Release)), action, containers.into_iter().chain(released.iter().cloned()).chain([machine(name, Some(Segment::Services))]));
                left.reason = if action == Action::Remove { Reason::Undeclared } else { Reason::Standing };
            }
        }
        for network in changes.all(|segments| matches!(segments, [Segment::Network(_), Segment::Ingress])) {
            changes.add(network.child(Segment::Release), Action::Check, published.iter().cloned().chain([network]));
        }
        let moved = changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Route(_)]));
        for left in self.leaving()? {
            let entrance = machine(&left, Some(Segment::Ingress));
            remove(changes, entrance.clone(), moved.iter().cloned().chain([machine(&left, Some(Segment::Runtime))]).collect());
            changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Machine(_), Segment::Release])).iter().for_each(|release| changes.follow(release, [entrance.clone()]));
        }
        Ok(())
    }
}

// --- [WORK]

fn stated(declared: &impl serde::Serialize, omitted: &[&str]) -> Result<Value, serde_json::Error> {
    let mut stated = serde_json::to_value(declared)?;
    if let Value::Object(fields) = &mut stated {
        fields.retain(|name, value| !(omitted.contains(&name.as_str()) || value.is_null()));
    }
    Ok(stated)
}

fn charges(prices: &[Price]) -> Option<Vec<Charge>> {
    let price = prices.iter().filter(|price| price.measure == zirbana_costs::prices::Measure::Item).exactly_one().ok()?;
    let per = match (price.period, price.count) {
        (zirbana_costs::prices::Period::Once, _) => None,
        (period, 1) => Some(period.to_string()),
        (period, count) => Some(format!("{count} {period}s")),
    };
    Some(vec![Charge { amount: price.amount.normalize(), currency: price.currency.clone(), per }])
}
