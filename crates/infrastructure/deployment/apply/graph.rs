use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::ContainerSummary;
use itertools::Itertools;
use nonempty_collections::NEBTreeMap;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::{Asset, Capacity};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Origin, ResourceOptions, Segment};
use zirbana::route::{Route, Visibility};
use zirbana_docker::Project;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::placement::Placement;
use zirbana_placement::postgres::POOLER;
use zirbana_placement::resources::Run;
use zirbana_placement::selection::Role;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_provisioning::graph::{Action, Change, Graph, Reason};
use zirbana_provisioning::record::Record;
use zirbana_state::Scope;

use crate::application::application;
use crate::application::container::process_name;
use crate::application::task::{Attempt, Purpose};
use crate::changes::{Changes, PROTECT, app, machine};
use crate::ingress::{Publication, ROUTES, publications, retained_backends, routed};
use crate::inventory::{Inventory, Provision, Reached};
use crate::machines::servers;
use crate::network::Topology;
use crate::ownership::{WorkloadLabel, labelled, unit};
use crate::release::{Contents, Running, evidence, is_resumed};
use crate::state::{Snapshot, claimed, environment};
use crate::suppliers::acquisition;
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
    pub protected: &'plan BTreeSet<Address>,
    pub is_whole: bool,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Planning<'plan> {
    pub(crate) fn proposed(&self) -> Result<Proposed, DeploymentError> {
        let mut changes = Changes { ordered: BTreeMap::new(), standing: self.standing(), state: self.state, works: self.works, refusals: BTreeMap::new(), protected: self.protected };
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
        let priced = |address: &Address| match address.segments() {
            [Segment::Machine(name)] => Some(self.inventory.machines.get(name).and_then(|machine| Some(machine.observed.as_ref()?.offer.prices.as_slice())).unwrap_or_default()),
            [Segment::Instance(_), Segment::Runtime] if let Some(name) = self.placement.instance(address).map(Instance::name).filter(|name| self.inventory.managed.contains_key(*name)) =>
                Some(self.inventory.databases.get(name).map_or_default(|offer| offer.prices.as_slice())),
            _ => None,
        };
        let (graph, refusals) = changes.graph(self.named.id.name(), is_chosen, priced)?;
        let scope = self.scope(&graph);
        Ok(Proposed { graph, scope, refusals })
    }

    fn scope(&self, graph: &Graph<Address, Value>) -> Scope {
        if self.is_whole {
            return Scope::everything();
        }
        let is_shared = |address: &Address| matches!(address.segments().first(), Some(Segment::Machine(_) | Segment::Network(_) | Segment::Zone(_)));
        let gains = |change: &Change<Address, Value>| match &change.reason {
            Reason::Missing | Reason::Unfinished => true,
            Reason::Declared(fields) => ["extensions", "queues", "streams"].into_iter().any(|field| fields.contains(field)),
            _ => false,
        };
        let changed = graph.changes().map(|change| claimed(&change.address));
        let extended = graph.changes().filter(|change| gains(change)).filter_map(|change| change.part_of.clone().filter(|whole| whole.kind() == Kind::Instance));
        let chosen = graph.iter().map(|change| claimed(&change.address)).filter(|address| address.kind() != Kind::Instance && !is_shared(address) && self.includes(address));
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
        let kept = self.kept_units();
        let observed = self.machines.get(machine).and_then(|reached| reached.engine.as_ref());
        observed.is_some_and(|(_, _, observed)| {
            let ours = observed.containers.iter().filter(|held| {
                let labels = zirbana_docker::containers::labels(held);
                self.project.owns(labels) && [zirbana_docker::Label::Session, zirbana_docker::Label::Manager].into_iter().all(|label| labelled(labels, label).is_none())
            });
            ours.filter_map(zirbana_docker::containers::name_of).any(|name| !(declared.contains(name) || kept.contains(name)))
        })
    }

    pub(crate) fn keeps(&self, address: &Address) -> bool { !self.placement.dependencies.declares(address) && self.state.protection(address).is_some() }

    pub(crate) fn kept_units(&self) -> BTreeSet<String> { self.state.kept_units(self.project, |address| self.placement.dependencies.declares(address)) }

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

    // --- [INFRASTRUCTURE]

    fn networks(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let network = |name: &Name| Address::from(Segment::Network(name.clone()));
        for (address, zone, origin) in crate::ingress::dns::adopted(self.named) {
            _ = changes.supply(address, acquisition(origin), [], crate::changes::stated(zone, &["aliases", "protect"])?);
        }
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
        let (instances, containers) = (&self.placement.resources.instances, &self.placement.resources.containers);
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            let here = instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == name)).collect::<Vec<_>>();
            changes.services(name, &here, containers.iter().filter(|container| container.on.name() == name), |address| self.includes(address))?;
            let peers = callers.get(name).into_iter().flatten().chain(gateway).filter(|peer| *peer != name && !self.is_known(peer));
            changes.follow(&machine(name, Some(Segment::Services)), peers.map(|peer| machine(peer, Some(Segment::Runtime))));
        }
        for instance in instances.iter().filter(|instance| instance.placed.machine().is_none()) {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_absent = self.state.record(&runtime).is_none_or(|record| record.standing.is_none());
            match self.inventory.managed.get(instance.name()).filter(|_| is_absent || self.includes(&address)) {
                Some(managed) => changes.supply(runtime, acquisition(&managed.configuration.origin), [], serde_json::to_value(&managed.configuration)?),
                None => changes.add(runtime, Action::Check, []),
            };
            changes.contents(instance, &[], &|owner| self.includes(owner));
        }
        Ok(())
    }

    fn daemons(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        for name in self.named.machines.iter().map(|machine| machine.id.name()) {
            let (whole, services) = (machine(name, Some(Segment::Daemons)), machine(name, Some(Segment::Services)));
            let declared = self.placement.resources.daemons.iter().filter(|daemon| daemon.on.name() == name && self.includes(&(&daemon.id).into()));
            changes.daemons(name, Some(services), declared)?;
            let kept = self.works.keys().filter(|address| matches!(address.segments(), [Segment::Machine(on), Segment::Daemon(_)] if on == name && self.serves(on)));
            kept.for_each(|daemon| changes.part(daemon.clone(), &whole, Value::Null));
        }
        Ok(())
    }

    fn serves(&self, machine: &Name) -> bool {
        let here = self.placement.resources.instances.iter().filter(|instance| instance.placed.machine().is_some_and(|on| on.name() == machine));
        here.flat_map(|instance| &instance.shares).any(|share| self.includes(&share.owner))
    }

    fn apps(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let Placement { dependencies, processes, .. } = self.placement;
        let runtimes = |on: &NEBTreeMap<Id<{ Kind::Machine }>, _>| on.keys().into_iter().map(|on| machine(on.name(), Some(Segment::Runtime))).collect();
        changes.apps(dependencies, self.deployed(), processes, runtimes, |run, changes| self.is_due(run, changes))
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
        let recorded = self
            .state
            .records
            .iter()
            .filter(|(_, record)| !record.is_vacant())
            .filter_map(|(address, _)| if let [Segment::App(name), Segment::Release] = address.segments() { Some(name.clone()) } else { None });
        let running = self.running_apps().into_keys().chain(recorded).filter(|_| self.is_complete());
        running.filter(|name| self.deployed().all(|app| app.id.name() != name) && !self.is_kept(&Segment::App(name.clone()).into())).collect()
    }

    fn is_kept(&self, owner: &Address) -> bool {
        let release = (owner.kind() == Kind::App).then(|| owner.child(Segment::Release));
        self.state.protection(release.as_ref().unwrap_or(owner)).is_some()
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
        let withdrawn = held.into_iter().filter(|(owner, held)| !(held.is_empty() || owners.contains_key(owner) || self.is_kept(owner))).map(|(owner, _)| owner).collect::<BTreeSet<_>>();
        owners.retain(|owner, _| self.includes(owner));
        let Some(gateway) = self.gateway.as_ref().map(Id::name).filter(|_| !owners.is_empty() || !withdrawn.is_empty()) else { return Ok(()) };
        let proxy = machine(gateway, Some(Segment::Ingress));
        let opened = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway)));
        changes.workload(proxy.clone(), iter::once(machine(gateway, Some(Segment::Runtime))).chain(opened), serde_json::to_value(&self.named.ingress)?);
        changes.follow(&proxy, self.leaving()?.iter().map(|left| machine(left, Some(Segment::Runtime))));
        for (tunnel, (zone, declared)) in crate::ingress::edge::tunnels(self.named) {
            if owners.values().flatten().any(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some() && route.address.zone == *zone.id()) {
                changes.supply(tunnel.clone(), acquisition(&declared.origin), [], serde_json::to_value(&declared.origin)?);
                changes.add(tunnel.child(Segment::Runtime), Action::Check, [tunnel, proxy.clone()]);
            }
        }
        for (owner, routes) in &owners {
            let publication = owner.child(Segment::Ingress);
            let processes = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] if owner.segments() == segments.get(..1).unwrap_or_default()));
            let is_replaced = processes.iter().any(|process| changes.ordered.get(process).is_some_and(|change| change.action.is_change()));
            let stated = routes.iter().map(|route| (route.address.fqdn.to_string(), Route { options: ResourceOptions::default(), ..route.route.clone() })).collect::<Vec<_>>();
            let (needs, work) = (processes.into_iter().chain([proxy.clone()]).collect::<Vec<_>>(), json!({ "routes": stated }));
            _ = if owner.kind() == Kind::Container { changes.tracked(publication.clone(), needs, work) } else { changes.workload(publication.clone(), needs, work) };
            if is_replaced {
                changes.renew(&publication, owner);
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
            let (protected, standing) = (changes.is_protected(&release), self.state.record(&release).and_then(|record| record.standing.as_ref()));
            let planned = changes.add(release.clone(), Action::Check, []);
            if standing.is_some_and(|request| request.protected != protected) {
                (planned.action, planned.reason) = (Action::Update, Reason::Declared(BTreeSet::from([PROTECT.to_owned()])));
            }
            planned.work = json!({ "identity": self.contents.get(deployed.id.name()).map(|contents| contents.identity) });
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
