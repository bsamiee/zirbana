use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::builds::Builder;
use zirbana::errors::grouped;
use zirbana::machine::assets::Asset;
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance};
use zirbana_placement::candidates::Assignment;
use zirbana_placement::scheduling;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};

use super::Planning;
use crate::changes::{DesiredChange, machine_address};
use crate::continuity::replacement;
use crate::machines::storage::attachments::Place;
use crate::network::certificates::{account_address, answering, issuances};
use crate::network::connectivity::private_routes::read_by;
use crate::network::ingress::served;
use crate::state::work::Work;
use crate::state::work::filesystems::{DiskExport, FilesystemMount, Unexport};
use crate::state::work::routes::Publication;
use crate::state::work::workloads::TaskRun;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ATTACHMENTS]

pub(super) struct Attachment<'plan> {
    is_moving: bool,
    pub place: Place<'plan>,
}

impl<'plan> Attachment<'plan> {
    fn new(planning: &'plan Planning<'plan>, asset: Asset<'plan>) -> Self {
        let recorded = asset.attachment().and_then(|machine| planning.state.object(&machine.into()));
        let observed = planning.inventory.assets.iter().find(|(address, _)| *address == asset.address()).and_then(|(_, found)| found.as_ref());
        let is_elsewhere = observed.is_some_and(|found| found.observed.attachments().iter().any(|attached| recorded.is_none_or(|server| attached.machine != server.identity.id)));
        Self { is_moving: matches!(asset, Asset::Address(_)) && is_elsewhere, place: Place::of(asset, planning.state.into()) }
    }

    fn target(&self) -> Option<&'plan Name> { self.place.on().filter(|_| self.is_moving) }

    fn turn(&self) -> (bool, bool) { (self.is_moving, self.place.left().is_none()) }
}

// --- [CHANGES]

#[derive(Clone, Copy)]
struct Declared<'graph>(&'graph BTreeMap<Address, DesiredChange>);

impl<'graph> Declared<'graph> {
    fn addresses(self, is_chosen: impl Fn(&[Segment]) -> bool) -> impl Iterator<Item = Address> { self.0.keys().filter(move |address| is_chosen(address.segments())).cloned() }

    fn subnets(self, network: &Segment, is_leaving: bool) -> impl Iterator<Item = Address> {
        self.0.values().filter(move |change| change.is_leaving() == is_leaving && matches!(change.address.segments(), [of, Segment::Subnet(_)] if of == network)).map(|change| change.address.clone())
    }

    fn route_tables(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [.., Segment::RouteTable])) }

    fn proxies(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [Segment::Machine(_), Segment::Ingress])) }

    fn former_proxies(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [Segment::Machine(_), Segment::Ingress, Segment::Release])) }

    fn publications(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [Segment::App(_) | Segment::Container(_), Segment::Ingress])) }

    fn hostnames(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [Segment::Route(_)])) }

    fn certificates(self) -> impl Iterator<Item = Address> {
        self.0.values().filter(|change| !change.is_leaving() && matches!(change.address.segments(), [Segment::Route(_), Segment::Certificate])).map(|change| change.address.clone())
    }

    fn releases(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [Segment::App(_), Segment::Release])) }

    fn queues(self) -> impl Iterator<Item = Address> { self.addresses(|address| matches!(address, [.., Segment::Queue(_) | Segment::Stream(_)])) }

    fn meshes(self, is_leaving: bool) -> impl Iterator<Item = Address> {
        self.0
            .values()
            .filter(move |change| change.is_leaving() == is_leaving && matches!(change.address.segments(), [Segment::Mesh(_)] | [Segment::Machine(_), Segment::Mesh(_)]))
            .map(|change| change.address.clone())
    }

    fn exports(self, on: &Name) -> impl Iterator<Item = (&'graph Address, &'graph DiskExport)> {
        self.0.values().filter_map(move |change| match &change.work {
            Work::Export(export) if export.on.name() == on => Some((&change.address, export)),
            _ => None,
        })
    }

    fn callers(self) -> impl Iterator<Item = Address> {
        self.addresses(|address| {
            matches!(
                address,
                [Segment::App(_), Segment::Release]
                    | [Segment::App(_) | Segment::Container(_), Segment::Ingress]
                    | [Segment::Container(_)]
                    | [Segment::Machine(_), Segment::Services | Segment::Daemons]
            )
        })
    }
}

// --- [RELATIONS]

pub(super) struct Relations<'plan> {
    planning: &'plan Planning<'plan>,
    pub attachments: BTreeMap<Segment, Attachment<'plan>>,
    pub started: BTreeMap<Address, Name>,
    callers: BTreeMap<&'plan Name, BTreeSet<&'plan Name>>,
    leaving: &'plan BTreeSet<Name>,
    issuances: BTreeMap<&'plan Hostname, Issuance<'plan>>,
}

impl<'plan> Relations<'plan> {
    pub(super) fn new(planning: &'plan Planning<'plan>, leaving: &'plan BTreeSet<Name>) -> Self {
        let calls = planning.placement.connections().into_keys().map(|[source, target]| (target.name(), [source.name()]));
        let entries = planning.hosts().cartesian_product(&planning.placement.entrances).map(|(host, entry)| (host, [entry.name()]));
        let tasks = planning.state.records.iter().filter(|(address, record)| record.open().is_some() && address.kind() == Kind::Process);
        let tasks = tasks.filter(|(address, _)| address.parent().is_some_and(|app| planning.includes(&app)));
        Self {
            planning,
            attachments: planning.named.assets().map(|asset| (asset.address().root().clone(), Attachment::new(planning, asset))).collect(),
            started: tasks.filter_map(|(task, record)| Some((task.clone(), TaskRun::latest(record)?.machine()?.name().clone()))).collect(),
            callers: grouped(calls.chain(entries)),
            leaving,
            issuances: issuances(planning.named, &planning.placement.routes),
        }
    }

    pub(super) fn ordered(&self, change: &DesiredChange, declared: &BTreeMap<Address, DesiredChange>) -> DesiredChange {
        let (address, declared) = (&change.address, Declared(declared));
        let volumes = change.needs.iter().chain(&change.after).map(Address::root).filter(|used| matches!(used, Segment::Volume(_)) && *used != address.root()).collect::<BTreeSet<_>>();
        let placed = declared.0.values().filter(|placed| !placed.is_leaving() && matches!(placed.address.segments(), [volume, Segment::Machine(_)] if volumes.contains(volume)));
        let change = change.clone().following(placed.map(|placed| placed.address.clone()));
        match address.root() {
            Segment::Network(_) => self.networks(address, change, declared),
            Segment::Disk(_) | Segment::Snapshot(_) | Segment::Address(_) | Segment::Image(_) => self.assets(address, change, declared),
            Segment::Machine(_) => self.machines(address, change, declared),
            Segment::Instance(_) | Segment::Backup => self.servers(address, change, declared),
            Segment::App(_) | Segment::Container(_) => self.workloads(address, change, declared),
            Segment::Zone(_) | Segment::Route(_) => self.names(address, change, declared),
            Segment::Mesh(_) => Self::meshes(address, change, declared),
            Segment::SharedFilesystem(_) => self.filesystems(address, change, declared),
            Segment::Cluster(_) => Self::clusters(change, declared),
            Segment::Volume(_) => self.volumes(address, change, declared),
            _ => change,
        }
    }

    // --- [NETWORKS]

    fn networks(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let topology = &self.planning.topology;
        match address.segments() {
            [network, Segment::Ingress] => change.needing(address.parent()).needing(declared.subnets(network, false)),
            [_, Segment::Ingress, Segment::Release] =>
                change.needing(address.parent()).needing(declared.former_proxies()).needing(declared.publications()).needing(declared.hostnames()).following(declared.meshes(true)),
            [_, Segment::Subnet(_)] if change.is_leaving() => change.needing(address.parent()),
            [network, Segment::Subnet(_)] => change.needing(address.parent()).following(declared.subnets(network, true)),
            [_, Segment::Subnet(_), ..] if change.is_leaving() => change,
            [network @ Segment::Network(name), Segment::Subnet(cidr), Segment::Gateway] => {
                let uplink = topology.uplink(name, cidr).map(|uplink| Address::from(network.clone()).child(Segment::Subnet(uplink)));
                let exit = uplink.as_ref().map(|uplink| uplink.child(Segment::RouteTable));
                change.needing(address.parent()).needing([firewall(network)]).needing(uplink).needing(exit)
            }
            [network @ Segment::Network(name), Segment::Subnet(cidr), Segment::RouteTable] => {
                let gateway = address.parent().map(|subnet| subnet.child(Segment::Gateway));
                let peerings = declared.0.values().filter(|peering| !peering.is_leaving()).map(|peering| &peering.address);
                let peerings = peerings.filter(|peering| matches!(peering.segments(), [Segment::Network(local), Segment::Peering(peer)] if [local, peer].contains(&name)));
                let (routers, others): (Vec<_>, Vec<_>) = self.planning.hosts().partition(|host| topology.routes_through(name, cidr, host));
                let routers = routers.into_iter().flat_map(|host| [None, Some(Segment::Forwarding)].map(|part| machine_address(host, part)));
                let members = others.into_iter().filter(|host| topology.is_member(name, cidr, host)).map(machine);
                change.needing(address.parent()).needing([firewall(network)]).needing(gateway).needing(peerings.cloned()).needing(routers).following(members)
            }
            [_, Segment::Peering(_)] if change.is_leaving() => change.needing(declared.route_tables()),
            [local, Segment::Peering(peer)] => change.needing([local.clone(), Segment::Network(peer.clone())].map(Address::from)),
            _ => change,
        }
    }

    fn firewalls(&self, host: &Name) -> impl Iterator<Item = Address> {
        let topology = &self.planning.topology;
        topology.provided().map(|network| &network.id).filter(move |network| topology.joins(network.name(), host)).map(|network| Address::from(network).child(Segment::Ingress))
    }

    // --- [MESHES]

    fn meshes(address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let members = |mesh: &Segment, is_leaving: bool| declared.meshes(is_leaving).filter(|member| matches!(member.segments(), [Segment::Machine(_), of] if of == mesh)).collect_vec();
        match address.segments() {
            [mesh] if change.is_leaving() => change.needing(members(mesh, true)),
            [mesh] => change.following(members(mesh, false)),
            [_, Segment::Release] => change.needing(address.parent()).needing(declared.callers()),
            _ => change,
        }
    }

    // --- [ASSETS]

    fn assets(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let (asset, Self { planning, attachments, .. }) = (address.root(), self);
        let Some(attachment) = attachments.get(asset) else { return change };
        match address.segments() {
            [_, Segment::Attachment] => {
                let left = attachment.place.left().filter(|_| attachment.is_moving).map(machine);
                let beside = attachments.iter().filter(|(other, _)| matches!(other, Segment::Image(_) | Segment::Address(_))).filter(|(_, other)| attachment.place.meets(&other.place));
                let change = change.following(self.earlier(asset, attachment)).following(beside.map(|(other, _)| other.clone().into())).following(left);
                let Some(target) = attachment.target() else { return change };
                let processes = planning.placement.processes.iter().filter(|run| !run.trigger.is_task() && run.on.hosts().any(|on| on.name() == target));
                let is_entrance = planning.entrances.contains(target);
                let workloads = processes.map(|run| Address::from(&run.process)).chain(declared.publications().filter(|_| is_entrance));
                change.needing([services(target)]).needing(workloads.filter(|workload| !planning.starts_later(workload)))
            }
            [_, Segment::Attachment, Segment::Release] => {
                let host = attachment.place.on().filter(|host| attachments.values().all(|other| other.place.left() != Some(*host)));
                let unexports =
                    declared.0.values().filter(|change| matches!(&change.work, Work::Unexport(Unexport { disk, .. }) if Address::from(disk).root() == asset)).map(|change| change.address.clone());
                self.resumable(change.needing(host.map(machine)).needing(unexports).following(self.earlier(asset, attachment).map(|earlier| earlier.child(Segment::Release))))
            }
            _ => change,
        }
    }

    fn resumable(&self, change: DesiredChange) -> DesiredChange {
        let is_begun = self.planning.state.record(&change.address).is_some_and(|record| record.open().is_some());
        if is_begun { DesiredChange { needs: BTreeSet::new(), after: change.needs.into_iter().chain(change.after).collect(), ..change } } else { change }
    }

    fn earlier(&self, asset: &Segment, attachment: &Attachment<'_>) -> impl Iterator<Item = Address> {
        let turn = (attachment.turn(), asset);
        self.attachments.iter().filter(move |(other, earlier)| (earlier.turn(), *other) < turn && attachment.place.meets(&earlier.place)).map(|(other, _)| attached(other))
    }

    // --- [SHARED_FILESYSTEMS]

    fn filesystems(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        match (address.segments(), change.work.clone()) {
            ([filesystem], _) if change.is_leaving() => {
                let mounts = declared.addresses(|address| matches!(address, [mounted, Segment::Machine(_), ..] if mounted == filesystem));
                change.needing(mounts)
            }
            ([_, Segment::Release], Work::Unexport(Unexport { from, .. })) => {
                let leaving = declared.0.values().filter(|other| matches!(&other.work, Work::Unexport(other) if other.from == from)).map(|other| other.address.root()).collect_vec();
                let released = declared.addresses(|address| matches!(address, [filesystem, Segment::Machine(_), Segment::Release] if leaving.contains(&filesystem)));
                let (own, others) = released.partition::<Vec<_>, _>(|released| matches!(released.segments(), [_, Segment::Machine(host), ..] if host == from.name()));
                self.resumable(change.needing(own).following(others))
            }
            ([_, Segment::Machine(host)], _) if change.is_leaving() => {
                let volumes = declared.0.values().filter(|volume| volume.is_leaving() && matches!(volume.address.segments(), [Segment::Volume(_), Segment::Machine(on)] if on == host));
                change.following(volumes.map(|volume| volume.address.clone()))
            }
            ([filesystem, Segment::Machine(host)], Work::Mount(FilesystemMount { server, .. })) => {
                let exports = server.try_as_machine_ref().into_iter().flat_map(|server| declared.exports(server.name())).map(|(export, _)| export.clone()).filter(|export| export.root() != filesystem);
                let memberships = declared.meshes(false).filter(|member| matches!(member.segments(), [Segment::Machine(on), Segment::Mesh(_)] if on == host));
                let needed = [Address::from(filesystem.clone()), address.child(Segment::Release), runtime(host), machine_address(host, Some(Segment::Certificate))];
                change.needing(needed).following(declared.subnets(filesystem, false)).following(exports).following(memberships)
            }
            ([_, Segment::Machine(host), Segment::Release], _) => change.needing([runtime(host)]),
            _ => change,
        }
    }

    // --- [VOLUMES]

    fn volumes(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        match address.segments() {
            [_, Segment::Machine(host)] if change.is_leaving() => change.following(declared.releases()).following([Segment::Services, Segment::Release].map(|part| machine_address(host, Some(part)))),
            _ => {
                let volume = self.planning.placement.resources.volumes.iter().find(|volume| Address::from(&volume.id) == *address);
                change.needing(volume.into_iter().flat_map(|volume| &volume.on).filter_map(ComputeTarget::try_as_cluster_ref).map(Address::from))
            }
        }
    }

    // --- [MACHINES]

    fn machines(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let Self { planning, attachments, callers, leaving, .. } = self;
        let topology = &planning.topology;
        match address.segments() {
            [Segment::Machine(host)] => {
                let networks = topology.provided().map(|network| &network.id).filter(|network| topology.joins(network.name(), host)).map(Address::from);
                let subnets = declared.addresses(|address| matches!(address, [Segment::Network(network), Segment::Subnet(cidr)] if topology.is_member(network, cidr, host)));
                let detached = attachments.iter().filter(|(_, attachment)| attachment.place.left() == Some(host)).map(|(asset, _)| attached(asset).child(Segment::Release));
                let assets = attachments.iter().filter(|(asset, attachment)| match asset {
                    Segment::Image(_) | Segment::Address(_) => attachment.place.on() == Some(host),
                    _ => attachment.place.former() == Some(host) && declared.0.get(&Address::from((*asset).clone())).is_some_and(|disk| !disk.needs.contains(address)),
                });
                change.needing(networks).needing(subnets).needing(detached).following(assets.map(|(asset, _)| asset.clone().into()))
            }
            [Segment::Machine(host), Segment::Forwarding] if change.is_leaving() => change.needing([machine(host)]).needing(declared.route_tables()),
            [Segment::Machine(host), Segment::Forwarding] => change.needing(planning.way(host).map(machine)).needing(self.firewalls(host)),
            [Segment::Machine(_), Segment::Mesh(mesh)] if change.is_leaving() => {
                let staying = declared.meshes(false).filter(|staying| matches!(staying.segments(), [Segment::Mesh(_)]));
                change.needing(declared.callers()).following(staying).following([Address::from(Segment::Mesh(*mesh)).child(Segment::Release)])
            }
            [Segment::Machine(host), part @ (Segment::Runtime | Segment::Mesh(_))] => {
                let firewalls = planning.way(host).flat_map(|step| self.firewalls(step)).collect_vec();
                let route_tables = declared.addresses(|address| match address {
                    [Segment::Network(network), Segment::Subnet(cidr), Segment::RouteTable] => topology.is_member(network, cidr, host) && !topology.routes_through(network, cidr, host),
                    _ => false,
                });
                let attachments = attachments.iter().filter(|(_, attachment)| attachment.place.on() == Some(host) && !attachment.is_moving).map(|(asset, _)| attached(asset));
                let meshes = declared.meshes(false).filter(|_| *part == Segment::Runtime);
                change.needing(planning.way(host).map(machine)).needing(firewalls).needing(route_tables).needing(attachments).following(meshes)
            }
            [Segment::Machine(host), Segment::Services] => {
                let unread = callers.get(host).into_iter().flatten().filter(|caller| **caller != host && !planning.is_known(caller));
                let certified = declared.0.values().filter(|change| !change.is_leaving() && matches!(change.address.segments(), [Segment::Instance(_), .., Segment::Certificate]));
                let certified = certified.filter(|change| planning.placement.instance(&change.address).is_some_and(|instance| instance.hosting.runs_on(host)));
                change.needing(certified.map(|change| change.address.clone())).following(unread.map(|caller| runtime(caller)))
            }
            [Segment::Machine(host), Segment::Certificate] => change.needing([runtime(host)]),
            [Segment::Machine(host), Segment::Daemons] => {
                let relays = planning.placement.relays.values().any(|on| on.iter().any(|on| on.name() == host));
                let hosted = planning.inventory.managed.keys().filter(|_| relays || planning.named.is_observed()).map(|instance| Segment::Instance(instance.clone()).into());
                let receivers = callers.iter().filter(|(_, sources)| sources.contains(host)).map(|(target, _)| services(target));
                let daemons = planning.placement.resources.daemons.iter().filter(|daemon| daemon.on.name() == host);
                let trusted = daemons.flat_map(|daemon| self.trusted_certificates(&Address::from(&daemon.id)).collect_vec());
                change.needing([services(host)]).needing(trusted).following(self.replicated()).following(receivers).following(hosted).following([Segment::Backup.into()]).following(declared.queues())
            }
            [Segment::Machine(host), Segment::Artifacts] => change.needing([runtime(host)]).following(declared.releases()),
            [Segment::Machine(host), Segment::Ingress] => {
                let earlier = planning.entrances.iter().map(Id::name).take_while(|entrance| *entrance != host).map(|entrance| machine_address(entrance, Some(Segment::Ingress)));
                let certificates = declared.certificates();
                let joining = declared.meshes(false).filter(|member| matches!(member.segments(), [Segment::Machine(on), Segment::Mesh(_)] if on == host));
                change.needing(self.firewalls(host)).needing([runtime(host)]).following(joining).following(leaving.iter().map(runtime)).following(earlier).following(certificates)
            }
            [Segment::Machine(host), Segment::Ingress, Segment::Release] =>
                change.needing([runtime(host)]).needing(declared.proxies()).needing(declared.publications()).needing(declared.hostnames()).following(declared.releases()),
            [Segment::Machine(host), Segment::Release] => {
                let containers = declared.publications().filter(|publication| matches!(publication.root(), Segment::Container(_))).collect_vec();
                let routes = containers.iter().filter_map(Address::parent).filter_map(|owner| planning.routes.get(&owner)).flatten();
                let hostnames = routes.map(|route| Segment::Route(route.hostname.clone()).into()).collect_vec();
                change
                    .needing([services(host)])
                    .needing(self.replicated())
                    .needing(containers)
                    .needing(hostnames)
                    .needing(declared.releases())
                    .following(declared.former_proxies())
                    .following(declared.queues())
            }
            _ => change,
        }
    }

    // --- [CLUSTERS]

    fn clusters(change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        if change.is_leaving() {
            change.needing(declared.releases()).needing(declared.addresses(|address| matches!(address, [Segment::Volume(_)])))
        } else {
            change.following(declared.addresses(|address| matches!(address, [Segment::Instance(_)])))
        }
    }

    // --- [SERVICES]

    fn replicated(&self) -> impl Iterator<Item = Address> {
        let instances = self.planning.placement.resources.instances.iter().filter(|instance| self.planning.state.is_replicated(instance));
        instances.map(|instance| instance.address().child(Segment::Runtime))
    }

    fn servers(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let placement = &self.planning.placement;
        let is_loading = |instance: &&Instance<Hosting>| instance.shares.iter().any(|share| self.planning.is_loading(&share.owner));
        match address.segments() {
            [Segment::Instance(_)] => {
                let instance = placement.instance(address);
                let is_routed = instance.is_some_and(|instance| self.planning.state.is_routed(instance));
                let hosts = self.planning.prepared.iter().filter(|_| is_routed).map(|on| runtime(on));
                change.needing(instance.filter(is_loading).map(|_| Segment::Backup.into())).following(hosts)
            }
            [Segment::Instance(_), Segment::Release] => {
                let users = address.parent().map_or_default(|server| replacement::users(self.planning.state, placement, &server));
                change.needing(address.parent()).needing(declared.releases().filter(|release| users.iter().any(|user| user.contains(release)))).following(declared.queues())
            }
            [Segment::Instance(_), Segment::Machine(on), Segment::Certificate] => change.needing([runtime(on)]),
            [Segment::Instance(_), Segment::Certificate] => change.needing(placement.instance(address).into_iter().flat_map(|instance| instance.hosting.machines()).map(|on| runtime(on.name()))),
            [instance @ Segment::Instance(_), Segment::Runtime] => {
                let certificates = declared.0.values().filter(|step| !step.is_leaving() && matches!(step.address.segments(), [of, .., Segment::Certificate] if of == instance));
                let certificates = certificates.map(|step| step.address.clone());
                let on = placement.instance(address).filter(|instance| self.planning.state.is_replicated(instance)).into_iter().flat_map(|instance| instance.hosting.machines());
                let on = on.map(Id::name).filter(|on| self.planning.prepared.contains(on)).collect_vec();
                if on.is_empty() { change } else { change.needing(certificates).needing(on.iter().flat_map(|on| [runtime(on), services(on)])) }
            }
            [Segment::Backup] => {
                let loading = placement.resources.instances.iter().filter(is_loading).collect_vec();
                let replicated = loading.iter().filter(|instance| self.planning.state.is_replicated(instance)).map(|instance| instance.address().child(Segment::Runtime));
                let hosted = loading.iter().filter(|instance| instance.hosting.provider().is_some()).map(|instance| instance.address().child(Segment::Runtime));
                change.needing(replicated).needing(hosted).needing(loading.iter().flat_map(|instance| instance.hosting.machines()).map(|on| services(on.name())))
            }
            _ => change,
        }
    }

    // --- [WORKLOADS]

    fn workloads(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        let Self { planning, started, .. } = self;
        let endpoints = declared.0.values().filter(|step| address.kind() == Kind::Process && step.address.root() == address.root() && step.work.is_reconciled_endpoint());
        let change = change.needing(endpoints.map(|step| step.address.clone())).needing(self.trusted_certificates(address));
        match address.segments() {
            [Segment::App(app), Segment::Artifacts] => {
                let runs = planning.placement.processes.iter().filter(|run| run.process.app.name() == app);
                let builders = planning.operator.document.builders(planning.named).iter().filter_map(|builder| if let Builder::Machine(reference) = builder { Some(reference) } else { None });
                let building = planning.named.machines.iter().filter(|machine| builders.clone().any(|reference| reference.includes(machine)));
                change
                    .needing(runs.clone().filter_map(|run| clustered(&run.on)))
                    .needing(runs.flat_map(|run| run.on.hosts()).map(|on| runtime(on.name())))
                    .needing(building.map(|machine| runtime(machine.id.name())))
            }
            [Segment::App(_), Segment::Process(_)] => {
                let runs = planning.placement.processes.iter().filter(|run| Address::from(&run.process) == *address);
                let called = planning.placement.dependencies.calls().filter(|(_, caller)| *caller == address).map(|(called, _)| called).collect::<BTreeSet<_>>();
                let calling = runs.clone().flat_map(|run| run.on.hosts()).filter(|on| !planning.placement.fronted(on).is_disjoint(&called));
                change.needing(runs.filter_map(|run| clustered(&run.on))).needing(calling.map(proxy)).following(started.get(address).map(runtime))
            }
            [Segment::App(app), Segment::Release] => {
                let steps = declared.0.values().filter(|step| step.address != *address && step.address.root() == address.root() && step.address.segments().len() == 2);
                let (parts, others): (Vec<_>, Vec<_>) = steps.partition(|step| step.part_of.as_ref() == Some(address));
                let ordered = parts.iter().map(|part| self.ordered(part, declared.0)).collect_vec();
                let required = ordered.iter().flat_map(|part| &part.needs).filter(|need| parts.iter().all(|part| part.address != **need)).cloned();
                let mounted = ordered.iter().flat_map(|part| &part.after).filter(|step| matches!(step.segments(), [Segment::Volume(_), Segment::Machine(_)])).cloned();
                let is_first = |step: &&DesiredChange| change.is_leaving() || matches!(step.address.kind(), Kind::Artifacts | Kind::Process) || step.work.is_reconciled_endpoint();
                let split: (Vec<_>, Vec<_>) = others.into_iter().partition(is_first);
                let [first, last] = <[Vec<_>; 2]>::from(split).map(|steps| steps.into_iter().map(|step| step.address.clone()).collect_vec());
                let machines = planning.running_apps().get(app).into_iter().flatten().map(runtime);
                let called = parts.iter().map(|part| &part.address).collect::<BTreeSet<_>>();
                let fronting = planning.named.machines.iter().map(|machine| &machine.id).filter(|on| !planning.placement.fronted(on).is_disjoint(&called));
                let change = change.needing(required).needing(first).following(mounted).following(last).following(fronting.map(proxy)).following(self.takers(address, declared));
                if change.is_leaving() { change.needing(machines) } else { change.following(machines) }
            }
            [Segment::Container(_)] => change.needing(declared.proxies().filter(|_| planning.routes_container(address))),
            [owner, Segment::Ingress] => {
                let targets = declared.addresses(|address| match address {
                    [app, Segment::Process(_)] | [app @ Segment::Container(_)] => app == owner,
                    _ => false,
                });
                let routed = address.parent().and_then(|owner| planning.routes.get(&owner)).into_iter().flatten().copied();
                change.needing(targets).needing(self.supervisors(address)).needing(declared.proxies()).following(self.route_certificates(routed)).following(self.takers(address, declared))
            }
            _ => change,
        }
    }

    fn takers(&self, owner: &Address, declared: Declared<'_>) -> BTreeSet<Address> {
        let Self { planning, .. } = self;
        let gives = |from: &Segment, to: &Segment| {
            let declares =
                |publication: &Publication| planning.routes.iter().filter(|(taker, _)| taker.root() == to).flat_map(|(_, routes)| routes).any(|routed| publication.carries((*routed).into()));
            from != to && planning.state.published().filter(|(workload, _)| workload.root() == from).any(|(_, publication)| declares(publication))
        };
        let publishing = declared.releases().chain(declared.publications().filter(|publication| matches!(publication.root(), Segment::Container(_))));
        let taking = publishing.filter(|step| gives(owner.root(), step.root()));
        taking.filter(|step| planning.routes.keys().all(|other| !gives(step.root(), other.root()))).collect()
    }

    fn supervisors(&self, publication: &Address) -> Vec<Address> {
        let planning = self.planning;
        let targets = publication.parent().and_then(|owner| planning.routes.get(&owner)).into_iter().flatten().filter_map(|route| route.route.target.declared());
        let serving = targets.filter_map(|target| served(&planning.placement, target)).flat_map(|(on, _)| on).chain(&planning.entrances).map(Id::name);
        serving.map(|host| machine_address(host, Some(Segment::Daemons))).collect()
    }

    // --- [NAMES]

    fn names(&self, address: &Address, change: DesiredChange, declared: Declared<'_>) -> DesiredChange {
        match address.segments() {
            [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => change.needing(address.parent()).needing(declared.proxies()),
            [Segment::Route(host)] => {
                let addresses = self.attachments.iter().filter(|(_, attachment)| attachment.target().is_some_and(|target| self.planning.entrances.contains(target)));
                let change = change.needing(addresses.map(|(asset, _)| attached(asset)));
                match self.issuances.get(host) {
                    Some(Issuance::Http(_)) => {
                        let issued = self.planning.state.issued_for(host).map(|(subject, _)| Address::from(Segment::Route(subject.clone())).child(Segment::Certificate));
                        change.following(self.certificate(host)).following(issued.filter(|former| declared.0.get(former).is_some_and(DesiredChange::is_leaving)))
                    }
                    Some(Issuance::Dns(..) | Issuance::Private) | None => change.needing(self.certificate(host)),
                }
            }
            [Segment::Route(subject), Segment::Certificate] if change.is_leaving() => {
                let issued = self.issuances.iter().filter(|(_, issuance)| !matches!(issuance, Issuance::Http(_))).map(|(host, _)| *host);
                let served = issued.filter(|host| self.planning.state.certified(host).is_some_and(|(former, _)| former == subject));
                change.needing(declared.proxies()).needing(served.filter_map(|host| self.certificate(host))).following(declared.publications())
            }
            [Segment::Route(_), Segment::Certificate] => change.following([account_address()]).following(declared.addresses(|address| matches!(address, [Segment::Zone(_)]))),
            _ => change,
        }
    }

    fn route_certificates(&self, routes: impl Iterator<Item = &'plan Addressed>) -> impl Iterator<Item = Address> { routes.filter_map(|routed| self.certificate(&routed.hostname)) }

    fn trusted_certificates(&self, program: &Address) -> impl Iterator<Item = Address> {
        let read = read_by(self.planning.named, &self.planning.placement, program);
        self.route_certificates(read.filter(move |routed| matches!(self.issuances.get(&routed.hostname), Some(Issuance::Private))))
    }

    fn certificate(&self, host: &Hostname) -> Option<Address> { answering(&self.planning.certificates, host).cloned() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn machine(name: &Name) -> Address { machine_address(name, None) }

fn runtime(name: &Name) -> Address { machine_address(name, Some(Segment::Runtime)) }

fn services(name: &Name) -> Address { machine_address(name, Some(Segment::Services)) }

fn proxy(on: &Id<{ Kind::Machine }>) -> Address { scheduling::proxy(on).child(Segment::Runtime) }

fn clustered(on: &Assignment) -> Option<Address> { if let Assignment::Cluster { cluster, .. } = on { Some(cluster.into()) } else { None } }

fn firewall(network: &Segment) -> Address { Address::from(network.clone()).child(Segment::Ingress) }

fn attached(asset: &Segment) -> Address { Address::from(asset.clone()).child(Segment::Attachment) }
