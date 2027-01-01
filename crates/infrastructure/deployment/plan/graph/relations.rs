use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::errors::grouped;
use zirbana::machine::assets::Asset;
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::route::{Addressed, Issuance};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Run;
use zirbana_placement::scheduling;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement};
use zirbana_provisioning::desired::Desired;

use super::Planning;
use crate::continuity::writers;
use crate::machines::storage::attachments::Place;
use crate::network::certificates::answering;
use crate::state::work::filesystems::{FilesystemMount, Unexport};
use crate::state::work::routes::Publication;
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::TaskRun;
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Attachment<'plan> {
    is_moving: bool,
    pub place: Place<'plan>,
}

impl<'plan> Attachment<'plan> {
    fn new(planning: &'plan Planning<'plan>, asset: Asset<'plan>) -> Self {
        let recorded = asset.attachment().and_then(|machine| planning.state.object(&machine.into()));
        let observed = planning.inventory.assets.get(&asset.address()).and_then(Option::as_ref);
        let is_elsewhere = observed.is_some_and(|observed| observed.observed.attachments().iter().any(|attached| recorded.is_none_or(|server| attached.machine != server.identity.id)));
        Self { is_moving: matches!(asset, Asset::Address(_)) && is_elsewhere, place: Place::of(asset, planning.state.into()) }
    }

    fn target(&self) -> Option<&'plan Name> { self.place.on().filter(|_| self.is_moving) }
}

pub(super) struct Relations<'plan> {
    planning: &'plan Planning<'plan>,
    pub attachments: BTreeMap<Segment, Attachment<'plan>>,
    pub started: BTreeMap<Address, Name>,
    callers: BTreeMap<&'plan Name, BTreeSet<&'plan Name>>,
    leaving: &'plan BTreeSet<Name>,
}

impl<'plan> Relations<'plan> {
    pub(super) fn new(planning: &'plan Planning<'plan>, leaving: &'plan BTreeSet<Name>) -> Self {
        let calls = planning.placement.connections().into_keys().map(|[source, target]| (target.name(), [source.name()]));
        let entries = planning.hosts().cartesian_product(&planning.placement.entrances).map(|(host, entry)| (host, [entry.name()]));
        let tasks = planning.state.records.iter().filter(|(address, record)| record.open().is_some() && address.kind() == Kind::Process);
        let tasks = tasks.filter(|(address, _)| address.parent().is_some_and(|app| planning.includes(&app)));
        Self {
            planning,
            attachments: planning.environment.assets().map(|asset| (asset.address().root().clone(), Attachment::new(planning, asset))).collect(),
            started: tasks.filter_map(|(task, record)| Some((task.clone(), TaskRun::latest(record)?.machine()?.name().clone()))).collect(),
            callers: grouped(calls.chain(entries)),
            leaving,
        }
    }

    pub(super) fn ordered(&self, stated: &Desired<Infrastructure>, declared: &BTreeMap<Address, Desired<Infrastructure>>) -> Desired<Infrastructure> {
        let Self { planning, attachments, started, callers, leaving } = self;
        let (address, declared) = (&stated.address, Declared(declared));
        let (topology, placement, state) = (&planning.topology, &planning.placement, planning.state);
        let own = address.root().try_as_volume_ref();
        let volumes = stated.needs.iter().chain(&stated.after).filter_map(|used| used.root().try_as_volume_ref()).filter(|volume| Some(*volume) != own).collect::<BTreeSet<_>>();
        let change = stated.clone().following(declared.staying(|kind| matches!(kind, StepKind::VolumeMount(volume, _) if volumes.contains(volume))));
        let Some(step) = StepKind::of(address) else { return change };
        match step {
            StepKind::Peering(..) if change.is_leaving() => change.needing(declared.steps(|kind| matches!(kind, StepKind::RouteTable(..)))),
            StepKind::Firewall(_) | StepKind::Gateway(..) | StepKind::Peering(..) => change.needing(topology.needed(address)),
            StepKind::FirewallRelease(_) => change
                .needing(address.parent())
                .needing(declared.steps(|kind| matches!(kind, StepKind::ProxyRelease(_) | StepKind::Publication(_) | StepKind::Route(_))))
                .following(declared.leaving(is_meshed)),
            StepKind::Subnet(network, _) => change.needing(address.parent()).following(declared.leaving(|kind| matches!(kind, StepKind::Subnet(of, _) if of == network && !stated.is_leaving()))),
            StepKind::RouteTable(network, range) => {
                let (routers, others): (Vec<_>, Vec<_>) = planning.hosts().partition(|host| topology.routes_through(network, range, host));
                let members = others.into_iter().filter(|host| topology.is_member(network, range, host));
                change.needing(topology.needed(address)).needing(routers.into_iter().map(machine)).following(members.map(machine))
            }

            StepKind::Mesh(mesh) if change.is_leaving() => change.needing(declared.leaving(|kind| matches!(kind, StepKind::Membership(_, of) if of == mesh))),
            StepKind::Mesh(mesh) => change.following(declared.staying(|kind| matches!(kind, StepKind::Membership(_, of) if of == mesh))),
            StepKind::MeshRelease(_) => change.needing(address.parent()).needing(declared.steps(is_caller)),

            StepKind::Attachment(asset) => {
                let Some(attachment) = attachments.get(asset) else { return change };
                let left = attachment.place.left().filter(|_| attachment.is_moving).map(StepKind::Machine);
                let beside = attachments.iter().filter(|(other, near)| matches!(other, Segment::Image(_) | Segment::Address(_)) && attachment.place.meets(&near.place));
                let earlier = self.earlier(asset, attachment).map(StepKind::Attachment).chain(beside.map(|(other, _)| StepKind::Asset(other))).chain(left);
                let change = change.following(earlier.map(Address::from));
                let Some(target) = attachment.target() else { return change };
                let is_entrance = planning.entrances.contains(target);
                let processes = placement.processes.iter().filter(|run| !run.trigger.is_task() && run.on.machines().any(|on| on.name() == target)).map(Run::address);
                let workloads = processes.chain(declared.steps(|kind| is_entrance && matches!(kind, StepKind::Publication(_))));
                change.needing([StepKind::Services(target).into()]).needing(workloads.filter(|workload| !planning.starts_later(workload)))
            }
            StepKind::AttachmentRelease(asset) => {
                let Some(attachment) = attachments.get(asset) else { return change };
                let host = attachment.place.on().filter(|host| attachments.values().all(|other| other.place.left() != Some(*host)));
                let unexports = declared.having(|_, step| matches!(&step.work, Work::Unexport(Unexport { disk, .. }) if asset.try_as_disk_ref() == Some(disk.name())));
                let change = change.needing(host.map(machine)).needing(unexports);
                self.resumable(change.following(self.earlier(asset, attachment).map(StepKind::AttachmentRelease).map(Address::from)))
            }

            StepKind::SharedFilesystem(filesystem) if change.is_leaving() =>
                change.needing(declared.steps(|kind| matches!(kind, StepKind::Mount(of, _) | StepKind::MountRelease(of, _) if of == filesystem))),
            StepKind::SharedFilesystemRelease(_) => {
                let Work::Unexport(Unexport { on, .. }) = &stated.work else { return change };
                let leaving = declared.having(|_, step| matches!(&step.work, Work::Unexport(other) if other.on == *on)).collect_vec();
                let released = declared.steps(|kind| matches!(kind, StepKind::MountRelease(filesystem, _) if leaving.contains(&StepKind::SharedFilesystemRelease(filesystem).into())));
                let (own, others): (Vec<_>, Vec<_>) = released.partition(|mount| matches!(StepKind::of(mount), Some(StepKind::MountRelease(_, host)) if host == on.name()));
                self.resumable(change.needing(own).following(others))
            }
            StepKind::Mount(_, host) if change.is_leaving() => change.following(declared.leaving(|kind| matches!(kind, StepKind::VolumeMount(_, on) if on == host))),
            StepKind::Mount(filesystem, host) => {
                let Work::Mount(FilesystemMount { server, .. }) = &stated.work else { return change };
                let exports =
                    declared.having(|kind, step| kind != StepKind::SharedFilesystem(filesystem) && matches!(&step.work, Work::Export(export) if server.try_as_machine_ref() == Some(&export.on)));
                let needed = [StepKind::SharedFilesystem(filesystem), StepKind::MountRelease(filesystem, host), StepKind::Runtime(host), StepKind::MachineCertificate(host)];
                let reaching = declared.staying(|kind| matches!(kind, StepKind::MountTarget(of, _) if of == filesystem) || matches!(kind, StepKind::Membership(on, _) if on == host));
                change.needing(needed.map(Address::from)).following(exports).following(reaching)
            }

            StepKind::VolumeMount(_, host) if change.is_leaving() =>
                change.following(declared.steps(is_release)).following([StepKind::Services(host), StepKind::MachineRelease(host)].map(Address::from)),

            StepKind::Machine(host) => {
                let left = attachments.iter().filter(|(_, attachment)| attachment.place.left() == Some(host)).map(|(asset, _)| StepKind::AttachmentRelease(asset));
                let assets = attachments.iter().filter(|(asset, attachment)| {
                    let place = if matches!(asset, Segment::Image(_) | Segment::Address(_)) { attachment.place.on() } else { attachment.place.former() };
                    place == Some(host) && declared.0.get(&Address::from(StepKind::Asset(asset))).is_some_and(|step| !step.needs.contains(address))
                });
                change
                    .needing(self.networks(host).map(StepKind::Network).chain(left).map(Address::from))
                    .needing(declared.steps(|kind| matches!(kind, StepKind::Subnet(network, range) if topology.is_member(network, range, host))))
                    .following(assets.map(|(asset, _)| StepKind::Asset(asset).into()))
            }
            StepKind::Forwarding(host) if change.is_leaving() => change.needing([StepKind::Machine(host).into()]).needing(declared.steps(|kind| matches!(kind, StepKind::RouteTable(..)))),
            StepKind::Forwarding(host) => change.needing(planning.way(host).map(StepKind::Machine).chain(self.networks(host).map(StepKind::Firewall)).map(Address::from)),
            StepKind::Membership(_, mesh) if change.is_leaving() =>
                change.needing(declared.steps(is_caller)).following(declared.staying(|kind| matches!(kind, StepKind::Mesh(_)))).following([StepKind::MeshRelease(mesh).into()]),
            StepKind::Runtime(host) | StepKind::Membership(host, _) => {
                let way = planning.way(host).collect_vec();
                let firewalls = way.iter().flat_map(|passed| self.networks(passed)).map(StepKind::Firewall);
                let attached = attachments.iter().filter(|(_, attachment)| attachment.place.on() == Some(host) && !attachment.is_moving).map(|(asset, _)| StepKind::Attachment(asset));
                let is_routed = |kind| matches!(kind, StepKind::RouteTable(network, range) if topology.is_member(network, range, host) && !topology.routes_through(network, range, host));
                change
                    .needing(way.iter().copied().map(StepKind::Machine).chain(firewalls).chain(attached).map(Address::from))
                    .needing(declared.steps(is_routed))
                    .following(declared.staying(|kind| matches!(step, StepKind::Runtime(_)) && is_meshed(kind)))
            }
            StepKind::MachineCertificate(host) | StepKind::MemberCertificate(_, host) | StepKind::MountRelease(_, host) => change.needing([StepKind::Runtime(host).into()]),
            StepKind::Services(host) => {
                let unread = callers.get(host).into_iter().flatten().copied().filter(|caller| *caller != host && !planning.is_known(caller)).map(StepKind::Runtime);
                let runs_here = |server| placement.instance(&StepKind::Server(server).into()).is_some_and(|instance| instance.hosting.runs_on(host));
                let certified = declared.staying(|kind| matches!(kind, StepKind::ServerCertificate(server) | StepKind::MemberCertificate(server, _) if runs_here(server)));
                change.needing(certified).following(unread.map(Address::from))
            }
            StepKind::Daemons(host) => {
                let relays = placement.relays.values().any(|on| on.contains(host));
                let hosted = placement.resources.instances.iter().filter(|instance| planning.inventory.managed.contains_key(instance.name()) && (relays || planning.environment.is_observed()));
                let receivers = callers.iter().filter(|(_, sources)| sources.contains(host)).map(|(target, _)| StepKind::Services(target));
                let daemons = placement.resources.daemons.iter().filter(|daemon| daemon.on.name() == host).map(|daemon| Address::from(&daemon.id)).collect_vec();
                change
                    .needing(daemons.iter().flat_map(|daemon| self.trusted_certificates(daemon)).chain([StepKind::Services(host).into()]))
                    .following(hosted.map(Instance::address).chain(self.replicated()))
                    .following(receivers.chain([StepKind::DataCopy]).map(Address::from))
                    .following(declared.steps(is_queue))
            }
            StepKind::MachineArtifacts(host) => change.needing([StepKind::Runtime(host).into()]).following(declared.steps(is_release)),
            StepKind::Proxy(host) => {
                let earlier = planning.entrances.iter().map(Id::name).take_while(|entrance| *entrance != host).map(StepKind::Proxy);
                change
                    .needing(self.networks(host).map(StepKind::Firewall).chain([StepKind::Runtime(host)]).map(Address::from))
                    .following(leaving.iter().map(StepKind::Runtime).chain(earlier).map(Address::from))
                    .following(declared.staying(|kind| matches!(kind, StepKind::Certificate(_)) || matches!(kind, StepKind::Membership(on, _) if on == host)))
            }
            StepKind::ProxyRelease(host) => change
                .needing([StepKind::Runtime(host).into()])
                .needing(declared.steps(|kind| matches!(kind, StepKind::Proxy(_) | StepKind::Publication(_) | StepKind::Route(_))))
                .following(declared.steps(is_release)),
            StepKind::MachineRelease(host) => {
                let published = declared.steps(|kind| matches!(kind, StepKind::Publication(Segment::Container(_)))).collect_vec();
                let hostnames = published.iter().flat_map(|publication| self.routes(publication.root())).map(|routed| StepKind::Route(&routed.hostname));
                change
                    .needing(hostnames.chain([StepKind::Services(host)]).map(Address::from).chain(published.iter().cloned()))
                    .needing(self.replicated())
                    .needing(declared.steps(is_release))
                    .following(declared.steps(|kind| is_queue(kind) || matches!(kind, StepKind::ProxyRelease(_))))
            }

            StepKind::Cluster(_) => change.following(declared.steps(|kind| matches!(kind, StepKind::Server(_)))),

            StepKind::Server(_) => {
                let instance = placement.instance(address);
                let programs = instance.filter(|instance| instance.hosting.engine() == Some(ServiceEngine::Postgres)).map_or_default(|instance| placement.dependencies.consumers(&instance.address()));
                let pooled = programs.iter().flat_map(|program| placement.on(program).0.into_keys()).filter_map(ComputeTarget::try_as_machine);
                let hosts = pooled.filter(|on| planning.prepared.contains(on.name())).map(|on| Address::from(StepKind::Runtime(on.name())));
                change.needing(instance.filter(|instance| self.is_loading(instance)).map(|_| StepKind::DataCopy.into())).following(hosts)
            }
            StepKind::ServerRuntime(server) => {
                let replicated = placement.instance(address).filter(|instance| state.is_replicated(instance));
                let members = replicated.into_iter().flat_map(|instance| instance.hosting.machines()).map(Id::name).filter(|on| planning.prepared.contains(on)).collect_vec();
                let is_certificate = |kind| matches!(kind, StepKind::ServerCertificate(of) | StepKind::MemberCertificate(of, _) if of == server);
                change
                    .needing(declared.staying(|kind| !members.is_empty() && is_certificate(kind)))
                    .needing(members.iter().flat_map(|on| [StepKind::Runtime(on), StepKind::Services(on)]).map(Address::from))
            }
            StepKind::ServerCertificate(_) => {
                let hosts = placement.instance(address).into_iter().flat_map(|instance| instance.hosting.machines());
                change.needing(hosts.map(|on| StepKind::Runtime(on.name()).into()))
            }
            StepKind::ServerRelease(server) => {
                let users = writers::users(state, placement, &StepKind::Server(server).into());
                let is_user = |kind| matches!(kind, StepKind::Release(app) if users.contains(&Address::from(Segment::App(app.clone()))));
                change.needing(address.parent()).needing(declared.steps(is_user)).following(declared.steps(is_queue))
            }
            StepKind::DataCopy => {
                let loading = placement.resources.instances.iter().filter(|instance| self.is_loading(instance)).collect_vec();
                let servers = loading.iter().filter(|instance| state.is_replicated(instance) || instance.hosting.provider().is_some()).map(|instance| instance.address().child(Segment::Runtime));
                change.needing(servers).needing(loading.iter().flat_map(|instance| instance.hosting.machines()).map(|on| StepKind::Services(on.name()).into()))
            }

            StepKind::Artifacts(app) => {
                let on = placement.on(&Segment::App(app.clone()).into());
                let building = planning.environment.machines.iter().filter(|machine| planning.environment.builds.reserves(machine)).map(|machine| machine.id.name());
                change.needing(on.clusters().map(Address::from)).needing(on.machines().map(Id::name).chain(building).map(|on| StepKind::Runtime(on).into()))
            }
            StepKind::Process(..) => {
                let (on, called) = (placement.on(address), placement.dependencies.called_by(address));
                let calling = on.machines().filter(|on| !placement.fronted(on).is_disjoint(&called));
                change
                    .needing(declared.having(|_, step| step.address.root() == address.root() && step.work.is_reconciled_endpoint()))
                    .needing(self.trusted_certificates(address))
                    .needing(on.clusters().map(Address::from))
                    .needing(calling.map(proxy))
                    .following(started.get(address).map(|on| StepKind::Runtime(on).into()))
            }
            StepKind::Release(app) => {
                let own = declared.0.values().filter(|step| step.address.root() == address.root() && StepKind::of(&step.address).is_some_and(|kind| kind != StepKind::Release(app)));
                let (parts, others): (Vec<_>, Vec<_>) = own.partition(|step| step.part_of.as_ref() == Some(address));
                let called = parts.iter().map(|part| &part.address).collect::<BTreeSet<_>>();
                let ordered = parts.iter().map(|part| self.ordered(part, declared.0)).collect_vec();
                let required = ordered.iter().flat_map(|part| &part.needs).filter(|need| !called.contains(need));
                let mounted = ordered.iter().flat_map(|part| &part.after).filter(|step| matches!(StepKind::of(step), Some(StepKind::VolumeMount(..))));
                let (first, beside): (Vec<_>, Vec<_>) = others.into_iter().partition(|step| matches!(step.address.kind(), Kind::Artifacts | Kind::Process) || step.work.is_reconciled_endpoint());
                let machines = planning.running_apps.get(app).into_iter().flatten().map(|on| StepKind::Runtime(on).into());
                let beside = beside.into_iter().map(|step| step.address.clone()).chain(machines);
                let fronting = planning.environment.machines.iter().map(|machine| &machine.id).filter(|on| !placement.fronted(on).is_disjoint(&called));
                let change = change.needing(required.cloned().chain(first.into_iter().map(|step| step.address.clone())));
                let change = change.following(mounted.cloned().chain(fronting.map(proxy)).chain(self.naming(called.iter().copied(), declared)).chain(self.takers(address, declared)));
                if change.is_leaving() { change.needing(beside) } else { change.following(beside) }
            }
            StepKind::Container(_) => change.needing(self.trusted_certificates(address)).needing(declared.steps(|kind| matches!(kind, StepKind::Proxy(_)) && planning.routes_container(address))),
            StepKind::Publication(owner) => {
                let is_process = |kind| matches!(kind, StepKind::Process(app, _) if owner.try_as_app_ref() == Some(app));
                let is_container = |kind| matches!(kind, StepKind::Container(container) if owner.try_as_container_ref() == Some(container));
                let targets = self.routes(owner).filter_map(|routed| routed.route.target.declared()).flat_map(|target| placement.on(target).0.into_keys());
                let serving = targets.filter_map(ComputeTarget::try_as_machine).chain(planning.entrances.iter().cloned());
                change
                    .needing(declared.steps(|kind| is_process(kind) || is_container(kind) || matches!(kind, StepKind::Proxy(_))))
                    .needing(serving.map(|on| StepKind::Daemons(on.name()).into()))
                    .following(self.routes(owner).filter_map(|routed| self.certificate(&routed.hostname)))
                    .following(self.naming([&Address::from(owner.clone())], declared))
                    .following(self.takers(address, declared))
            }

            StepKind::Connector(_) => change.needing(address.parent()).needing(declared.steps(|kind| matches!(kind, StepKind::Proxy(_)))),
            StepKind::Route(host) => {
                let moving = attachments.iter().filter(|(_, attachment)| attachment.target().is_some_and(|target| planning.entrances.contains(target)));
                let change = change.needing(moving.map(|(asset, _)| StepKind::Attachment(asset).into()));
                match planning.issuance(host) {
                    Some(Issuance::Http(_)) => {
                        let issued = state.issued_for(host).map(|(subject, _)| subject).collect_vec();
                        change.following(self.certificate(host)).following(declared.leaving(|kind| matches!(kind, StepKind::Certificate(subject) if issued.contains(&subject))))
                    }
                    Some(Issuance::Dns(..) | Issuance::Private) | None => change.needing(self.certificate(host)),
                }
            }
            StepKind::Certificate(subject) if change.is_leaving() => {
                let hostnames = placement.routes.iter().map(|routed| &routed.hostname);
                let issued = hostnames.filter(|host| matches!(planning.issuance(host), Some(Issuance::Dns(..) | Issuance::Private)));
                let served = issued.filter(|host| state.certified(host).is_some_and(|(former, _)| former == subject));
                change
                    .needing(declared.steps(|kind| matches!(kind, StepKind::Proxy(_))))
                    .needing(served.filter_map(|host| self.certificate(host)))
                    .following(declared.steps(|kind| matches!(kind, StepKind::Publication(_))))
            }
            StepKind::Certificate(_) => change.following(declared.steps(|kind| matches!(kind, StepKind::Account | StepKind::Zone(_)))),

            StepKind::Account
            | StepKind::Network(_)
            | StepKind::Asset(_)
            | StepKind::Filesystem(_)
            | StepKind::Volume(_)
            | StepKind::VolumeMount(..)
            | StepKind::SharedFilesystem(_)
            | StepKind::MountTarget(..)
            | StepKind::Duty(..)
            | StepKind::ClusterRelease(_)
            | StepKind::ServerBackup(_)
            | StepKind::Member(..)
            | StepKind::Share(_)
            | StepKind::Queue(_)
            | StepKind::Daemon(_)
            | StepKind::Zone(_)
            | StepKind::Tunnel(_) => change,
        }
    }

    fn networks(&self, host: &Name) -> impl Iterator<Item = &'plan Name> { self.planning.topology.joined(host) }
    fn is_loading(&self, instance: &Instance<Hosting>) -> bool { instance.shares.iter().any(|share| self.planning.is_loading(&share.owner)) }
    fn routes(&self, owner: &Segment) -> impl Iterator<Item = &'plan Addressed> { self.planning.routes.get(&Address::from(owner.clone())).into_iter().flatten().copied() }
    fn certificate(&self, host: &Hostname) -> Option<Address> { answering(&self.planning.certificates, host).cloned() }

    fn resumable(&self, change: Desired<Infrastructure>) -> Desired<Infrastructure> {
        let is_begun = self.planning.state.record(&change.address).is_some_and(|record| record.open().is_some());
        if is_begun { Desired { needs: BTreeSet::new(), after: change.needs.into_iter().chain(change.after).collect(), ..change } } else { change }
    }

    fn earlier<'held>(&'held self, asset: &'held Segment, attachment: &'held Attachment<'plan>) -> impl Iterator<Item = &'held Segment> {
        let turn = |asset, attachment: &Attachment<'_>| (attachment.is_moving, attachment.place.left().is_none(), asset);
        self.attachments.iter().filter(move |(other, earlier)| turn(*other, earlier) < turn(asset, attachment) && attachment.place.meets(&earlier.place)).map(|(other, _)| other)
    }

    fn replicated(&self) -> impl Iterator<Item = Address> {
        let instances = self.planning.placement.resources.instances.iter().filter(|instance| self.planning.state.is_replicated(instance));
        instances.map(|instance| instance.address().child(Segment::Runtime))
    }

    fn naming<'named>(&self, workloads: impl IntoIterator<Item = &'named Address>, declared: Declared<'_>) -> BTreeSet<Address> {
        let clusters = workloads.into_iter().flat_map(|workload| self.planning.connectivity.names(workload).into_keys()).collect::<BTreeSet<_>>();
        declared.staying(|kind| matches!(kind, StepKind::Cluster(cluster) if clusters.iter().any(|on| on.name() == cluster))).collect()
    }

    fn takers(&self, owner: &Address, declared: Declared<'_>) -> BTreeSet<Address> {
        let gives = |from: &Segment, to: &Segment| {
            let declares = |publication: &Publication| self.routes(to).any(|routed| publication.carries(routed.into()));
            from != to && self.planning.state.published().filter(|(workload, _)| workload.root() == from).any(|(_, publication)| declares(publication))
        };
        let publishing = declared.steps(|kind| matches!(kind, StepKind::Release(_) | StepKind::Publication(Segment::Container(_))));
        let taking = publishing.filter(|step| gives(owner.root(), step.root()));
        taking.filter(|step| self.planning.routes.keys().all(|other| !gives(step.root(), other.root()))).collect()
    }

    fn trusted_certificates(&self, program: &Address) -> impl Iterator<Item = Address> {
        let read = self.planning.connectivity.read_routes(program);
        read.filter(|routed| matches!(self.planning.issuance(&routed.hostname), Some(Issuance::Private))).filter_map(|routed| self.certificate(&routed.hostname))
    }
}

#[derive(Clone, Copy)]
struct Declared<'graph>(&'graph BTreeMap<Address, Desired<Infrastructure>>);

impl<'graph> Declared<'graph> {
    fn having(self, is_chosen: impl Fn(StepKind<'graph>, &'graph Desired<Infrastructure>) -> bool) -> impl Iterator<Item = Address> {
        self.0.iter().filter(move |&(address, step)| StepKind::of(address).is_some_and(|kind| is_chosen(kind, step))).map(|(address, _)| address.clone())
    }

    fn steps(self, is_chosen: impl Fn(StepKind<'graph>) -> bool) -> impl Iterator<Item = Address> { self.having(move |kind, _| is_chosen(kind)) }
    fn staying(self, is_chosen: impl Fn(StepKind<'graph>) -> bool) -> impl Iterator<Item = Address> { self.having(move |kind, step| !step.is_leaving() && is_chosen(kind)) }
    fn leaving(self, is_chosen: impl Fn(StepKind<'graph>) -> bool) -> impl Iterator<Item = Address> { self.having(move |kind, step| step.is_leaving() && is_chosen(kind)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn is_caller(kind: StepKind<'_>) -> bool { matches!(kind, StepKind::Release(_) | StepKind::Publication(_) | StepKind::Container(_) | StepKind::Services(_) | StepKind::Daemons(_)) }
const fn is_meshed(kind: StepKind<'_>) -> bool { matches!(kind, StepKind::Mesh(_) | StepKind::Membership(..)) }
const fn is_queue(kind: StepKind<'_>) -> bool { matches!(kind, StepKind::Queue(_)) }
const fn is_release(kind: StepKind<'_>) -> bool { matches!(kind, StepKind::Release(_)) }

fn machine(host: &Name) -> Address { StepKind::Machine(host).into() }
fn proxy(on: &Id<{ Kind::Machine }>) -> Address { scheduling::proxy(on).child(Segment::Runtime) }
