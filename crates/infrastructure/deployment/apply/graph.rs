use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::SignedDuration;
use zirbana::app::App;
use zirbana::errors::grouped;
use zirbana::hosting::ServiceKind;
use zirbana::machine::Asset;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Visibility;
use zirbana_placement::catalog::{Routing, ServiceEngine, interface};
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::dependencies::Relation;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, InstancePlacement};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason};

use super::Deploying;
use crate::DeploymentError;
use crate::application::application;
use crate::ingress::{published, retained_backends, routed};
use crate::journal::OperationTarget;
use crate::provisioning::expected;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Default)]
struct Changes(BTreeMap<Address, Change<Address, Option<String>>>);

impl Changes {
    fn add(&mut self, address: Address, action: Action, needs: impl IntoIterator<Item = Address>) -> &mut Change<Address, Option<String>> {
        let within = expected(address.kind()).and_then(|within| SignedDuration::try_from(within).ok());
        let scope = address.segments().iter().find_map(|segment| if let Segment::Machine(name) = segment { Some(name.to_string()) } else { None });
        let reason = if action == Action::Remove { Reason::Undeclared } else { Reason::Requested };
        let (interruption, data) = (Interruption::Unknown, DataEffect::Unknown);
        let change = Change { address: address.clone(), action, reason, work: None, dependencies: needs.into_iter().collect(), scope, within, interruption, data, .. };
        self.0.entry(address).or_insert(change)
    }

    fn all(&self, is_chosen: impl Fn(&[Segment]) -> bool) -> BTreeSet<Address> { self.0.keys().filter(|address| is_chosen(address.segments())).cloned().collect() }

    fn need(&mut self, address: &Address, needs: impl IntoIterator<Item = Address>) {
        let needed = needs.into_iter().filter(|needed| self.0.contains_key(needed)).collect::<Vec<_>>();
        self.0.get_mut(address).into_iter().for_each(|change| change.dependencies.extend(needed.iter().cloned()));
    }

    fn follow(&mut self, address: &Address, earlier: impl IntoIterator<Item = Address>) {
        if let Some(change) = self.0.get_mut(address) {
            change.after.extend(earlier);
        }
    }

    fn refuse(&mut self, subject: &Address, reason: String) {
        let above = iter::successors(Some(subject.clone()), Address::parent).find(|above| self.0.keys().any(|address| above.contains(address)));
        let dependents = above.map_or_default(|above| self.0.keys().filter(|address| above.contains(address) && *address != subject).cloned().collect::<Vec<_>>());
        let refusal = &mut self.add(subject.clone(), Action::Run, []).work;
        *refusal = Some(refusal.take().into_iter().chain([reason]).join("\n"));
        dependents.into_iter().for_each(|address| self.need(&address, [subject.clone()]));
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn machine(name: &Name, part: Option<Segment>) -> Address { part.into_iter().fold(Segment::Machine(name.clone()).into(), |address: Address, part| address.child(part)) }

fn app(app: &App, part: Segment) -> Address { Address::from(&app.id).child(part) }

impl Deploying<'_> {
    pub(super) fn graph(&self) -> Result<Graph<Address, Option<String>>, DeploymentError> {
        let mut changes = Changes::default();
        self.networks(&mut changes);
        self.assets(&mut changes);
        self.machines(&mut changes);
        self.forwarding(&mut changes);
        self.services(&mut changes);
        self.apps(&mut changes);
        self.routes(&mut changes)?;
        self.moves(&mut changes);
        self.releases(&mut changes)?;
        self.withheld().for_each(|(subject, reason)| changes.refuse(&subject, reason));
        Graph::new(changes.0.into_values(), []).map_err(|invalid| DeploymentError::Unsupported { target: self.named.id.name().clone(), reason: invalid.to_string() })
    }

    // --- [INFRASTRUCTURE]

    fn networks(&self, changes: &mut Changes) {
        let network = |name: &Name| Address::from(Segment::Network(name.clone()));
        for declared in self.topology.provided() {
            let parent = network(declared.id.name());
            changes.add(parent.clone(), Action::Create, []);
            if declared.origin == Origin::Create {
                changes.add(parent.child(Segment::Ingress), Action::Update, [parent.clone()]);
            }
            for subnet in &declared.subnets {
                let segment = parent.child(Segment::Subnet(subnet.cidr));
                changes.add(segment.clone(), Action::Create, [parent.clone()]);
                if subnet.nat.is_some() {
                    changes.add(segment.child(Segment::Gateway), Action::Create, [segment]);
                }
            }
        }
        for (local, peer) in self.topology.peerings() {
            changes.add(network(&local).child(Segment::Peering(peer.clone())), Action::Create, [network(&local), network(&peer)]);
        }
    }

    fn assets(&self, changes: &mut Changes) { self.named.assets().for_each(|asset| _ = changes.add(asset.address(), Action::Create, asset.dependency())); }

    fn machines(&self, changes: &mut Changes) {
        for (&name, host) in self.hosts {
            let subnets = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Subnet(cidr)] if self.is_member(network, cidr, name)));
            let networks = |of: &Name| self.topology.members().filter(|(_, member)| member.name() == of).map(|(network, _)| network.clone()).collect::<Vec<_>>();
            let admitted = |of: &Name| networks(of).into_iter().map(|network| Address::from(Segment::Network(network)).child(Segment::Ingress)).collect::<Vec<_>>();
            changes.add(machine(name, None), Action::Create, subnets);
            let captured = self.named.assets().filter(|asset| matches!(asset, Asset::Image(_)) && asset.machine() == Some(&host.machine.id)).map(Asset::address);
            changes.follow(&machine(name, None), captured);
            let runtime = machine(name, Some(Segment::Runtime));
            changes.add(runtime.clone(), Action::Update, [machine(name, None)]);
            changes.need(&runtime, admitted(name));
            let jump = host.machine.connection.jump.as_ref().map(Id::name);
            changes.need(&runtime, jump.into_iter().flat_map(|jump| admitted(jump).into_iter().chain([machine(jump, None)])));
        }
        for asset in self.named.assets() {
            let Some(target) = asset.attachment() else { continue };
            let attachment = asset.address().child(Segment::Attachment);
            changes.add(attachment.clone(), Action::Update, [asset.address(), machine(target.name(), None)]);
            if !self.is_moving(asset) {
                changes.need(&machine(target.name(), Some(Segment::Runtime)), [attachment]);
            }
        }
    }

    fn forwarding(&self, changes: &mut Changes) {
        let gateways = self.topology.gateways().collect::<BTreeSet<_>>();
        for &gateway in &gateways {
            let needs = iter::once(machine(gateway, None)).chain(changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway))));
            changes.add(machine(gateway, Some(Segment::Forwarding)), Action::Update, needs);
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
                changes.add(table.clone(), Action::Update, hops.iter().cloned().chain(parts).chain([segment]));
                changes.follow(&table, subnet.machines.iter().map(|member| machine(member.name(), None)));
                let members = subnet.machines.iter().map(|member| machine(member.name(), Some(Segment::Runtime)));
                let is_gateway = |runtime: &Address| hops.iter().any(|hop| hop.parent() == runtime.parent());
                members.filter(|runtime| !is_gateway(runtime)).for_each(|runtime| changes.need(&runtime, [table.clone()]));
            }
        }
        let tables = changes.all(|segments| matches!(segments, [.., Segment::RouteTable]));
        let state = self.claim.state();
        for (_, member) in self.topology.members().filter(|(_, member)| !gateways.contains(member.name()) && state.journal().current(&OperationTarget::Gateway((*member).clone())).is_some()) {
            changes.add(machine(member.name(), Some(Segment::Forwarding)), Action::Remove, tables.iter().cloned().chain([machine(member.name(), None)]));
        }
        for (network, peer) in self.topology.obsolete_peerings(&state) {
            changes.add(Address::from(Segment::Network(network)).child(Segment::Peering(peer)), Action::Remove, tables.clone());
        }
    }

    // --- [WORKLOADS]

    fn services(&self, changes: &mut Changes) {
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
            let peers = callers.get(name).into_iter().flatten().chain(gateway).filter(|peer| *peer != name);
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
            let needs = proxies.chain([instance]).filter(|_| on.is_some()).map(|used| used.address().child(Segment::Runtime)).collect::<Vec<_>>();
            if let Some(on) = on {
                changes.add(address.child(Segment::Runtime), Action::Update, []).part_of = Some(machine(on.name(), Some(Segment::Services)));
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
    }

    fn apps(&self, changes: &mut Changes) {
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
            let shared = needed.chain(sent).filter(|address| changes.0.contains_key(address));
            let common = shared.chain(called).chain([artifacts]).collect::<BTreeSet<_>>();
            let (tasks, continuous): (Vec<&Run>, Vec<&Run>) = runs.iter().partition(|run| run.trigger.is_task());
            let order = state.app.processes().filter_map(|(name, _)| tasks.iter().find(|run| run.process.process == *name)).map(|run| Address::from(&run.process)).collect::<Vec<_>>();
            for (position, task) in order.iter().enumerate() {
                changes.add(task.clone(), Action::Run, common.iter().cloned().chain(position.checked_sub(1).and_then(|earlier| order.get(earlier)).cloned()));
            }
            continuous.into_iter().for_each(|run| _ = changes.add((&run.process).into(), Action::Update, common.iter().chain(&order).cloned()));
        }
    }

    // --- [TRAFFIC]

    fn routes(&self, changes: &mut Changes) -> Result<(), DeploymentError> {
        let owners = routed(self.placement);
        let withdrawn = match self.gateway.as_ref().filter(|_| self.is_complete) {
            Some(gateway) => published(&self.claim.state(), gateway)?.into_iter().filter(|owner| !owners.contains_key(owner)).collect(),
            None => Vec::new(),
        };
        let Some(gateway) = self.gateway.as_ref().map(Id::name).filter(|_| !owners.is_empty() || !withdrawn.is_empty()) else { return Ok(()) };
        let proxy = machine(gateway, Some(Segment::Ingress));
        let opened = changes.all(|segments| matches!(segments, [Segment::Network(network), Segment::Ingress] if self.joins(network, gateway)));
        changes.add(proxy.clone(), Action::Update, iter::once(machine(gateway, Some(Segment::Runtime))).chain(opened));
        let tunnel = proxy.child(Segment::Tunnel);
        let has_tunnel = self.placement.routes.iter().any(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some());
        if has_tunnel {
            changes.add(tunnel.clone(), Action::Update, [proxy.clone()]);
        }
        for (owner, routes) in &owners {
            let publication = owner.child(Segment::Ingress);
            let processes = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] if owner.segments() == segments.get(..1).unwrap_or_default()));
            changes.add(publication.clone(), Action::Update, processes.into_iter().chain([proxy.clone()]));
            for route in routes.iter().filter(|route| route.route.visibility == Visibility::Public) {
                let host = Address::from(Segment::Route(route.address.fqdn.clone()));
                let zone = Address::from(&route.address.zone);
                changes.add(host.clone(), Action::Update, [publication.clone()]).dependencies.insert(publication.clone());
                changes.need(&host, iter::once(zone).chain(route.route.edge.is_some().then(|| tunnel.clone())));
            }
        }
        withdrawn.into_iter().for_each(|owner| _ = changes.add(owner.child(Segment::Ingress), Action::Remove, [proxy.clone()]));
        Ok(())
    }

    fn moves(&self, changes: &mut Changes) {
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

    fn releases(&self, changes: &mut Changes) -> Result<(), DeploymentError> {
        let running = self.running_apps();
        for state in self.apps.values() {
            let (id, release) = (Address::from(&state.app.id), app(state.app, Segment::Release));
            let parts = changes.all(|segments| segments.len() > 1 && id.segments() == segments.get(..1).unwrap_or_default());
            let hosts = routed(self.placement)
                .remove(&id)
                .into_iter()
                .flatten()
                .map(|route| Address::from(Segment::Route(route.address.fqdn.clone())))
                .filter(|host| changes.0.contains_key(host))
                .collect::<Vec<_>>();
            changes.add(release.clone(), Action::Update, []);
            let held = running.get(state.app.id.name()).into_iter().flatten().map(|on| machine(on, Some(Segment::Runtime)));
            changes.follow(&release, parts.into_iter().chain(hosts).chain(held));
        }
        if !self.is_complete {
            return Ok(());
        }
        let retained = retained_backends(&self.claim.state())?;
        for (name, on) in running.iter().filter(|(name, _)| !self.apps.contains_key(*name)) {
            let id = Address::from(Segment::App(name.clone()));
            let withdrawal = Some(id.child(Segment::Ingress)).filter(|withdrawal| changes.0.contains_key(withdrawal));
            let hosts = on.iter().map(|host| machine(host, Some(Segment::Runtime)));
            changes.add(id.child(Segment::Release), Action::Remove, withdrawal.into_iter().chain(hosts));
        }
        let released = changes.all(|segments| matches!(segments, [Segment::App(_), Segment::Release]));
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
        let held = asset.attachment().and_then(|machine| self.claim.state().contents.servers.get(machine.name())?.id.clone());
        matches!(asset, Asset::Address(_)) && planned.is_some_and(|found| found.observed.attachments().iter().any(|attachment| Some(&attachment.machine) != held.as_ref()))
    }

    pub(super) fn running_apps(&self) -> BTreeMap<Name, BTreeSet<Name>> {
        let observed = self.hosts.iter().filter_map(|(&on, host)| Some((on, &host.planned.as_ref()?.engine.as_ref()?.2.listed)));
        let held =
            observed.flat_map(|(on, listed)| listed.iter().filter(|held| self.operator.project.runs_currently(held)).filter_map(move |held| Some((application(held)?.parse().ok()?, [on.clone()]))));
        grouped(held)
    }

    fn holds_unclaimed(&self, instance: &Instance<InstancePlacement>) -> bool {
        matches!(instance.placed.hosting, Hosting::Machine { engine: ServiceEngine::Postgres, .. } | Hosting::Provider(_)) && !crate::hosted::unclaimed(instance, &self.claim.state()).is_empty()
    }
}
