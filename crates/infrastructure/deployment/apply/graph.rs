use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use itertools::Itertools;
use serde_json::Value;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::machine::{Asset, Capacity};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Visibility;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_provisioning::graph::{Action, Change, Graph, Invalid, Reason};

use super::Deploying;
use super::releases::ReleaseRecord;
use crate::application::application;
use crate::ingress::{Publication, ROUTES, publications, retained_backends, routed};
use crate::machines::servers;
use crate::release::{Running, evidence, is_resumed};
use crate::state::Snapshot;
use crate::suppliers::{acquisition, change};
use crate::{DeploymentError, storage};

// --- [TYPES] ---------------------------------------------------------------------------

struct Changes<'run> {
    ordered: BTreeMap<Address, Change<Address, Value>>,
    refusals: BTreeMap<Address, String>,
    standing: &'run BTreeSet<Address>,
    state: Arc<Snapshot>,
}

impl Changes<'_> {
    fn add(&mut self, address: Address, action: Action, needs: impl IntoIterator<Item = Address>) -> &mut Change<Address, Value> {
        let scope = address.segments().iter().find_map(|segment| if let Segment::Machine(name) = segment { Some(name.to_string()) } else { None });
        let change = Change { dependencies: needs.into_iter().collect(), scope, basis: None, recorded: false, ..change(&self.state, address.clone(), action, Value::Null) };
        self.ordered.entry(address).or_insert(change)
    }

    fn record(&mut self, address: Address, needs: impl IntoIterator<Item = Address>) {
        let run = change(&self.state, address.clone(), Action::Run, Value::Null);
        self.ordered.insert(address, Change { dependencies: needs.into_iter().collect(), ..run });
    }

    fn replace(&mut self, address: Address, action: Action, work: Value, needs: impl IntoIterator<Item = Address>) {
        let replacing = change(&self.state, address.clone(), action, work);
        self.ordered.insert(address, Change { action, dependencies: needs.into_iter().collect(), ..replacing });
    }

    fn supply(&mut self, address: Address, acquisition: Action, needs: impl IntoIterator<Item = Address>, work: Value) {
        let standing = self.state.record(&address).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
        let action = match standing {
            None => acquisition,
            Some(held) if self.standing.contains(&address) && *held == work => Action::Keep,
            Some(_) => Action::Update,
        };
        let changed = standing.map(|held| fields(held, &work)).filter(|changed| !changed.is_empty());
        let planned = change(&self.state, address.clone(), action, work);
        let reason = changed.filter(|_| planned.reason != Reason::Unfinished).map_or(planned.reason, Reason::Declared);
        self.ordered.insert(address, Change { dependencies: needs.into_iter().collect(), reason, ..planned });
    }

    fn withdraw(&mut self, address: Address, needs: impl IntoIterator<Item = Address>) {
        let removal = change(&self.state, address.clone(), Action::Remove, Value::Null);
        self.ordered.insert(address, Change { dependencies: needs.into_iter().collect(), ..removal });
    }

    fn graph(self) -> Result<(Graph<Address, Value>, BTreeMap<Address, String>), Invalid<Address>> {
        let Self { ordered, refusals, state, .. } = self;
        let is_moved = |change: &Change<Address, Value>| {
            let held = state.record(&change.address).and_then(|record| record.standing.as_ref()).map(|request| &request.dependencies);
            change.action == Action::Keep && held.is_none_or(|held| change.needs() != held.iter().collect())
        };
        let changes = ordered.into_values().map(|change| if is_moved(&change) { Change { action: Action::Update, ..change } } else { change });
        let changes = changes.collect::<Vec<_>>();
        let records = state.records.iter().filter(|(address, _)| changes.iter().any(|change| change.address == **address)).collect::<Vec<_>>();
        Ok((Graph::new(changes, records)?, refusals))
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

impl Deploying<'_> {
    pub(super) fn graph(&self) -> Result<(Graph<Address, Value>, BTreeMap<Address, String>), DeploymentError> {
        let nothing = BTreeSet::new();
        let standing = self.plan.inventory().map_or(&nothing, |inventory| &inventory.standing);
        let mut changes = Changes { ordered: BTreeMap::new(), refusals: BTreeMap::new(), standing, state: self.claim.state() };
        self.networks(&mut changes)?;
        self.assets(&mut changes)?;
        self.machines(&mut changes)?;
        self.forwarding(&mut changes)?;
        self.services(&mut changes)?;
        self.apps(&mut changes);
        self.routes(&mut changes)?;
        self.moves(&mut changes);
        self.releases(&mut changes)?;
        self.withheld().for_each(|(subject, reason)| changes.refuse(&subject, reason));
        changes.graph().map_err(|invalid| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: invalid.to_string() })
    }

    // --- [INFRASTRUCTURE]

    fn networks(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let network = |name: &Name| Address::from(Segment::Network(name.clone()));
        let mut supply = |address: Address, acquisition, needs: Vec<Address>| {
            let work = self.topology.work(&address)?;
            changes.supply(address, acquisition, needs, work);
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
            changes.supply(asset.address(), acquisition(asset.origin()), asset.dependency(), storage::work(asset, self.named)?);
            Ok(())
        })
    }

    fn machines(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let restoring = self.unfinished()?.into_iter().map(|(_, publication)| publication.gateway.name().clone()).collect::<BTreeSet<_>>();
        for (&name, host) in self.hosts {
            let subnets = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Subnet(cidr)] if self.is_member(network, cidr, name)));
            let networks = |of: &Name| self.topology.members().filter(|(_, member)| member.name() == of).map(|(network, _)| network.clone()).collect::<Vec<_>>();
            let admitted = |of: &Name| networks(of).into_iter().map(|network| Address::from(Segment::Network(network)).child(Segment::Ingress)).collect::<Vec<_>>();
            match host.machine.capacity {
                Capacity::Ssh(_) => _ = changes.add(machine(name, None), Action::Run, subnets),
                _ => changes.supply(machine(name, None), acquisition(&host.machine.origin), subnets, servers::work(host.machine)?),
            }
            let captured = self.named.assets().filter(|asset| matches!(asset, Asset::Image(_)) && asset.machine() == Some(&host.machine.id)).map(Asset::address);
            changes.follow(&machine(name, None), captured);
            let runtime = machine(name, Some(Segment::Runtime));
            changes.add(runtime.clone(), Action::Update, [machine(name, None)]);
            changes.need(&runtime, admitted(name));
            let jump = host.machine.connection.jump.as_ref().map(Id::name);
            changes.need(&runtime, jump.into_iter().flat_map(|jump| admitted(jump).into_iter().chain([machine(jump, None)])));
            changes.follow(&runtime, restoring.iter().filter(|gateway| *gateway != name).map(|gateway| machine(gateway, Some(Segment::Runtime))));
        }
        for asset in self.named.assets() {
            let Some(target) = asset.attachment() else { continue };
            let attachment = asset.address().child(Segment::Attachment);
            changes.supply(attachment.clone(), Action::Update, [asset.address(), machine(target.name(), None)], serde_json::to_value(target).map_err(DeploymentError::from)?);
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
            changes.supply(machine(gateway, Some(Segment::Forwarding)), Action::Update, needs, Value::Null);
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
                changes.supply(table.clone(), Action::Update, hops.iter().cloned().chain(parts).chain([segment]), self.topology.work(&table)?);
                changes.follow(&table, subnet.machines.iter().map(|member| machine(member.name(), None)));
                let members = subnet.machines.iter().map(|member| machine(member.name(), Some(Segment::Runtime)));
                let is_gateway = |runtime: &Address| hops.iter().any(|hop| hop.parent() == runtime.parent());
                members.filter(|runtime| !is_gateway(runtime)).for_each(|runtime| changes.need(&runtime, [table.clone()]));
            }
        }
        let tables = changes.all(|segments| matches!(segments, [.., Segment::RouteTable]));
        let state = self.claim.state();
        for (_, member) in self
            .topology
            .members()
            .filter(|(_, member)| !gateways.contains(member.name()) && state.record(&machine(member.name(), Some(Segment::Forwarding))).is_some_and(|record| !record.is_vacant()))
        {
            changes.withdraw(machine(member.name(), Some(Segment::Forwarding)), tables.iter().cloned().chain([machine(member.name(), None)]));
        }
        for (network, peer) in self.topology.obsolete_peerings(&state) {
            changes.withdraw(Address::from(Segment::Network(network)).child(Segment::Peering(peer)), tables.clone());
        }
        Ok(())
    }

    // --- [WORKLOADS]

    fn services(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let bindings = Bindings::new(&self.placement.resources.instances);
        let callers = self.placement.processes.iter().filter_map(|run| Some((run, self.operator.document.apps.iter().find(|app| app.id == run.process.app)?))).flat_map(|(run, app)| {
            let bound = bindings.resolve(app).filter_map(|(_, _, row)| if let Ok(Binding::Service(row)) = row { row.instance.placed.machine().map(Id::name) } else { None }).collect::<Vec<_>>();
            bound.into_iter().cartesian_product(run.on.keys().into_iter().map(Id::name))
        });
        let callers = grouped::<_, _, BTreeSet<_>>(callers.map(|(host, caller)| (host.clone(), [caller.clone()])));
        let gateway = self.placement.ingress.as_ref().map(Id::name);
        for &name in self.hosts.keys() {
            let services = machine(name, Some(Segment::Services));
            changes.add(services.clone(), Action::Update, [machine(name, Some(Segment::Runtime))]);
            let peers = callers.get(name).into_iter().flatten().chain(gateway).filter(|peer| *peer != name && !self.is_known(peer));
            changes.follow(&services, peers.map(|peer| machine(peer, Some(Segment::Runtime))));
            if self.reviewed.is_none() {
                changes.add(machine(name, Some(Segment::Daemons)), Action::Update, [services]);
            }
        }
        let instances = &self.placement.resources.instances;
        for instance in instances {
            let address = instance.address();
            let on = instance.placed.machine();
            let proxies = instances.iter().filter(|proxy| interface(instance.category).routing == Routing::Proxied && proxy.category == ServiceKind::ReverseProxy && proxy.placed.machine() == on);
            let needs = proxies.chain([instance]).map(|used| used.address().child(Segment::Runtime)).collect::<Vec<_>>();
            match (on, self.plan.inventory().and_then(|inventory| inventory.managed.get(instance.name()))) {
                (Some(on), _) => changes.add(address.child(Segment::Runtime), Action::Update, []).part_of = Some(machine(on.name(), Some(Segment::Services))),
                (None, Some(managed)) => changes.supply(address.child(Segment::Runtime), Action::Create, [], serde_json::to_value(&managed.configuration)?),
                (None, None) => _ = changes.add(address.child(Segment::Runtime), Action::Run, []),
            }
            changes.add(address.clone(), Action::Update, needs);
            for share in &instance.shares {
                changes.add(share.owner.clone(), Action::Update, []).part_of = Some(address.clone());
                for message in share.kind.messages().filter(|message| message.name != share.owner) {
                    changes.add(message.name.clone(), Action::Update, [share.owner.clone()]);
                }
            }
        }
        for container in &self.placement.resources.containers {
            changes.add(Address::from(&container.id), Action::Update, []).part_of = Some(machine(container.on.name(), Some(Segment::Services)));
        }
        Ok(())
    }

    fn apps(&self, changes: &mut Changes<'_>) {
        let dependencies = &self.placement.dependencies;
        let waves = dependencies.waves().into_iter().enumerate().flat_map(|(wave, apps)| apps.into_iter().map(move |app| (app, wave))).collect::<BTreeMap<_, _>>();
        let runs = grouped::<_, _, Vec<_>>(self.placement.processes.iter().map(|run| (&run.process.app, [run])));
        for state in self.apps.values() {
            let (id, artifacts) = (&state.app.id, app(state.app, Segment::Artifacts));
            let runs = runs.get(id).map_or(&[][..], Vec::as_slice);
            let hosts = runs.iter().flat_map(|run| run.on.keys()).map(Id::name).collect::<BTreeSet<_>>();
            changes.add(artifacts.clone(), Action::Run, hosts.iter().map(|host| machine(host, Some(Segment::Runtime))));
            let needed = dependencies.links().iter().filter(|link| link.relation == Relation::Needs && link.from == Address::from(id)).map(|link| link.to.clone());
            let sent = dependencies.links().iter().filter(|link| link.relation == Relation::Uses && link.from == Address::from(id) && link.to.kind() != Kind::Process).map(|link| link.to.clone());
            let called = dependencies.producers(id).into_iter().filter(|called| waves.get(&called.app) < waves.get(id)).map(|called| Address::from(&called));
            let shared = needed.chain(sent).filter(|address| changes.ordered.contains_key(address));
            let common = shared.chain(called).chain([artifacts]).collect::<BTreeSet<_>>();
            let (tasks, continuous): (Vec<&Run>, Vec<&Run>) = runs.iter().partition(|run| run.trigger.is_task());
            let order = state.app.processes().filter_map(|(name, _)| tasks.iter().find(|run| run.process.process == *name)).map(|run| Address::from(&run.process)).collect::<Vec<_>>();
            for (position, task) in order.iter().enumerate() {
                changes.record(task.clone(), common.iter().cloned().chain(position.checked_sub(1).and_then(|earlier| order.get(earlier)).cloned()));
            }
            continuous.into_iter().for_each(|run| _ = changes.add((&run.process).into(), Action::Update, common.iter().chain(&order).cloned()));
        }
    }

    // --- [TRAFFIC]

    fn routes(&self, changes: &mut Changes<'_>) -> Result<(), DeploymentError> {
        let owners = routed(self.placement);
        let withdrawn = match self.gateway.as_ref().filter(|_| self.is_complete) {
            Some(_) => publications(&self.claim.state())?.into_iter().filter(|(owner, held)| !held.is_empty() && !owners.contains_key(owner)).map(|(owner, _)| owner).collect(),
            None => BTreeSet::new(),
        };
        let Some(gateway) = self.gateway.as_ref().map(Id::name).filter(|_| !owners.is_empty() || !withdrawn.is_empty()) else { return Ok(()) };
        let proxy = machine(gateway, Some(Segment::Ingress));
        let opened = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway)));
        changes.add(proxy.clone(), Action::Update, iter::once(machine(gateway, Some(Segment::Runtime))).chain(opened));
        changes.follow(&proxy, self.leaving()?.into_iter().map(|left| machine(left, Some(Segment::Runtime))));
        for (tunnel, (zone, _)) in crate::ingress::edge::tunnels(self.named) {
            if self.placement.routes.iter().any(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some() && route.address.zone == *zone.id()) {
                changes.supply(tunnel.clone(), Action::Create, [], Value::Null);
                changes.add(tunnel.child(Segment::Runtime), Action::Update, [tunnel, proxy.clone()]);
            }
        }
        for (owner, routes) in &owners {
            let publication = owner.child(Segment::Ingress);
            let processes = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] if owner.segments() == segments.get(..1).unwrap_or_default()));
            let needs = processes.into_iter().chain([proxy.clone()]);
            match owner.kind() {
                Kind::Container => {
                    let is_standing = changes.state.record(&publication).is_some_and(|record| record.standing.is_some());
                    changes.replace(publication.clone(), if is_standing { Action::Update } else { Action::Create }, Value::Null, needs);
                }
                _ => _ = changes.add(publication.clone(), Action::Update, needs),
            }
            for route in routes.iter().filter(|route| route.route.visibility == Visibility::Public) {
                let host = Address::from(Segment::Route(route.address.fqdn.clone()));
                let zone = Address::from(&route.address.zone);
                if !changes.ordered.contains_key(&host) {
                    changes.supply(host.clone(), Action::Create, [], Value::Null);
                }
                changes.need(&host, [publication.clone()]);
                let tunnel = route.route.edge.is_some().then(|| zone.child(Segment::Tunnel).child(Segment::Runtime));
                changes.need(&host, iter::once(zone).chain(tunnel));
            }
        }
        for owner in withdrawn {
            let publication = owner.child(Segment::Ingress);
            match owner.kind() {
                Kind::Container => changes.replace(publication, Action::Remove, Value::Null, [proxy.clone()]),
                _ => _ = changes.add(publication, Action::Remove, [proxy.clone()]),
            }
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
        for state in self.apps.values() {
            let (id, release) = (Address::from(&state.app.id), app(state.app, Segment::Release));
            let parts = changes.all(|segments| segments.len() > 1 && id.segments() == segments.get(..1).unwrap_or_default());
            let hosts = routed(self.placement)
                .remove(&id)
                .into_iter()
                .flatten()
                .map(|route| Address::from(Segment::Route(route.address.fqdn.clone())))
                .filter(|host| changes.ordered.contains_key(host))
                .collect::<Vec<_>>();
            changes.replace(release.clone(), state.record.action, state.record.work.clone(), []);
            let held = running.get(state.app.id.name()).into_iter().flatten().map(|on| machine(on, Some(Segment::Runtime)));
            changes.follow(&release, parts.into_iter().chain(hosts).chain(held));
        }
        let committed = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        for &name in self.hosts.keys() {
            let unused = machine(name, Some(Segment::Artifacts));
            changes.add(unused.clone(), Action::Remove, [machine(name, Some(Segment::Runtime))]);
            changes.follow(&unused, committed.iter().cloned());
        }
        if !self.is_complete {
            return Ok(());
        }
        let retained = retained_backends(&self.claim.state())?;
        for (name, record) in &self.removed {
            let withdrawal = Some(Address::from(Segment::App(name.clone())).child(Segment::Ingress)).filter(|withdrawal| changes.ordered.contains_key(withdrawal));
            let hosts = running.get(name).into_iter().flatten().map(|host| machine(host, Some(Segment::Runtime)));
            changes.replace(record.address.clone(), record.action, record.work.clone(), withdrawal.into_iter().chain(hosts));
        }
        let released = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
        changes.all(|segments| matches!(segments, [Segment::Machine(_), Segment::Artifacts])).iter().for_each(|unused| changes.follow(unused, released.iter().cloned()));
        let published = changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Route(_)]));
        for instance in self.placement.resources.instances.iter().filter(|instance| self.holds_unclaimed(instance)) {
            changes.add(instance.address().child(Segment::Release), Action::Remove, released.iter().cloned().chain([instance.address()]));
        }
        for (&name, host) in self.hosts {
            let containers = changes.all(|segments| matches!(segments, [Segment::Container(_), Segment::Ingress]));
            if retained.contains_key(name) || !containers.is_empty() || self.reviewed.is_none() && self.has_undeclared(host) {
                changes.add(machine(name, Some(Segment::Release)), Action::Remove, containers.into_iter().chain(released.iter().cloned()).chain([machine(name, Some(Segment::Services))]));
            }
        }
        for network in changes.all(|segments| matches!(segments, [Segment::Network(_), Segment::Ingress])) {
            changes.add(network.child(Segment::Release), Action::Remove, published.iter().cloned().chain([network]));
        }
        let moved = changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Route(_)]));
        for left in self.leaving()? {
            let entrance = machine(left, Some(Segment::Ingress));
            changes.add(entrance.clone(), Action::Remove, moved.iter().cloned().chain([machine(left, Some(Segment::Runtime))]));
            changes.all(|segments| matches!(segments, [Segment::App(_) | Segment::Machine(_), Segment::Release])).iter().for_each(|release| changes.follow(release, [entrance.clone()]));
        }
        Ok(())
    }

    // --- [FACTS]

    fn is_member(&self, network: &Name, cidr: &ipnet::IpNet, machine: &Name) -> bool {
        self.topology
            .provided()
            .any(|declared| declared.id.name() == network && declared.subnets.iter().any(|subnet| subnet.cidr == *cidr && subnet.machines.iter().any(|member| member.name() == machine)))
    }

    fn joins(&self, network: &Name, machine: &Name) -> bool { self.topology.members().any(|(name, member)| name == network && member.name() == machine) }

    fn is_moving(&self, asset: Asset<'_>) -> bool {
        let planned = self.plan.assets().iter().find(|(address, _)| *address == asset.address()).and_then(|(_, found)| found.as_ref());
        let held = asset.attachment().and_then(|machine| self.claim.state().held(&machine.into()).ok()??.identity.id.into());
        matches!(asset, Asset::Address(_)) && planned.is_some_and(|found| found.observed.attachments().iter().any(|attachment| Some(&attachment.machine) != held.as_ref()))
    }

    pub(super) fn running_apps(&self) -> BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.hosts.iter().filter_map(|(&on, host)| Some((on, &host.planned.as_ref()?.engine.as_ref()?.2.listed)));
        let held =
            observed.flat_map(|(on, listed)| listed.iter().filter(|held| self.operator.project.runs_currently(held)).filter_map(move |held| Some((application(held)?.parse().ok()?, [on.clone()]))));
        grouped(held)
    }

    pub(super) fn undeclared(&self, state: &Snapshot) -> Result<BTreeMap<Name, ReleaseRecord>, DeploymentError> {
        let recorded = state
            .records
            .iter()
            .filter(|(_, record)| !record.is_vacant())
            .filter_map(|(address, _)| if let [Segment::App(name), Segment::Release] = address.segments() { Some(name.clone()) } else { None });
        let undeclared = self.running_apps().into_keys().chain(recorded).filter(|name| !self.apps.contains_key(name)).collect::<BTreeSet<_>>();
        undeclared.into_iter().map(|name| ReleaseRecord::new(&Segment::App(name.clone()).into(), None, state).map(|record| (name, record))).collect()
    }

    pub(super) fn unfinished(&self) -> Result<Vec<(Address, Publication)>, DeploymentError> {
        let (state, routes) = (self.claim.state(), routed(self.placement));
        let open = state.records.iter().filter_map(|(address, record)| Some((address, record, record.open()?)));
        let held = open.map(|(address, record, open)| {
            let publication = match address.segments() {
                [Segment::App(name), Segment::Release] if !is_resumed(record, self.release.contents.get(name))? => Running::read(open)?.and_then(|running| running.routes),
                [container @ Segment::Container(_), Segment::Ingress] if routes.contains_key(&container.clone().into()) == (open.action == Action::Remove) => evidence(open, ROUTES)?,
                _ => None,
            };
            Ok(publication.map(|publication| (address.clone(), publication)))
        });
        held.filter_map(Result::transpose).collect()
    }

    fn holds_unclaimed(&self, instance: &Instance<InstancePlacement>) -> bool {
        matches!(instance.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. } | Hosting::Provider(_)) && !crate::hosted::unclaimed(instance, &self.claim.state()).is_empty()
    }
}
