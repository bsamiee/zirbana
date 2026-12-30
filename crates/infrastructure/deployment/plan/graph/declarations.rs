use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use uuid::Uuid;
use zirbana::app::process::Trigger;
use zirbana::daemon::HostDuty;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana::route::{Addressed, Visibility};
use zirbana_docker::projects::Storage;
use zirbana_machine::facts::Fact;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, Share};
use zirbana_provisioning::graph::Action;

use super::Planning;
use crate::DeploymentError;
use crate::application::task::data_shares;
use crate::changes::observation::ObservedState;
use crate::changes::{DesiredAction, DesiredChange, acquisition_action, apps, contents, daemons, machine_address, services};
use crate::containers::volumes;
use crate::machines::hosts::{self, Facts, Provision};
use crate::machines::{configuration, filesystems, storage};
use crate::network::certificates::{account_address, answering};
use crate::network::ingress::{dns, edge};
use crate::network::meshes::DeclaredMesh;
use crate::plan::Review;
use crate::services::external::ExternalRequest;
use crate::services::hosted::unclaimed;
use crate::state::claimed;
use crate::state::work::Work;
use crate::state::work::certificates::{CertificateRequest, Issuer};
use crate::state::work::clusters::Cluster;
use crate::state::work::continuity::Copying;
use crate::state::work::machines::{Engine, HostKey, HostUpkeep, MachineOrder, Runtime};
use crate::state::work::meshes::{MembershipRequest, MeshConfiguration};
use crate::state::work::routes::{Announcement, Proxy, Routes, Tunnel};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Obsolete<'plan> {
    pub entrances: BTreeSet<Name>,
    pub hostnames: BTreeSet<&'plan Hostname>,
    pub containers: BTreeMap<&'plan Name, BTreeMap<&'plan str, Storage<'plan>>>,
    publications: BTreeSet<Address>,
}

impl<'plan> Obsolete<'plan> {
    pub(super) fn of(planning: &'plan Planning<'plan>) -> Self {
        let published = planning.state.published().filter(|(_, publication)| publication.is_routed());
        let withdrawn = published.map(|(workload, _)| claimed(&workload)).filter(|owner| !(planning.routes.contains_key(owner) || planning.is_kept(owner)));
        let is_closing = planning.named.public_ingress(&planning.placement.routes).is_none();
        let answered = planning.state.answered_directly().filter(|_| is_closing);
        Self {
            entrances: planning.leaving(),
            hostnames: dns::former(planning.placement.routes.iter(), planning.state).into_iter().chain(answered).collect(),
            containers: planning.hosts().map(|name| (name, planning.unclaimed(name))).filter(|(_, containers)| !containers.is_empty()).collect(),
            publications: withdrawn.filter(|_| planning.is_complete()).collect(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Planning<'plan> {
    // --- [INFRASTRUCTURE]

    pub(super) fn infrastructure(&self) -> Result<Vec<DesiredChange>, DeploymentError> {
        let zones = dns::followed(self.named, self.state).map(|(address, zone, origin)| {
            let first = if matches!(origin, Origin::Adopt(_)) { Action::Adopt } else { Action::Read };
            DesiredChange::new(address, DesiredAction::Supplied(first), Work::Zone(zone.clone()))
        });
        let networks = self.topology.parts.iter().map(|(address, part)| {
            let first = if address.kind() == Kind::Peering { Action::Create } else { part.origin.map_or(Action::Update, acquisition_action) };
            DesiredChange::new(address.clone(), DesiredAction::Supplied(first), Work::Network(part.work.clone()))
        });
        let assets = self.named.assets().map(|asset| storage::changes(asset, self.named, self.state)).collect::<Result<Vec<_>, _>>()?;
        let is_reviewed = |address: &Address| !matches!(address.segments(), [Segment::Network(name), Segment::Subnet(_), ..] if !self.inventory.connectivity.contains_key(name));
        let left = self.topology.obsolete(self.state).into_iter().filter(is_reviewed).map(|address| DesiredChange::new(address, DesiredAction::Withdrawn, Work::None));
        let hosted = filesystems::hosted::changes(&self.connectivity, &self.inventory.hosted);
        let shared = [hosted, filesystems::exports::changes(&self.connectivity), filesystems::mounts::changes(&self.connectivity)].into_iter().flatten();
        Ok(zones.chain(networks).chain(assets.into_iter().flatten()).chain(shared).chain(left).collect())
    }

    pub(super) fn machines(&self) -> Vec<DesiredChange> {
        let machines = self.named.machines.iter().flat_map(|host| {
            let address = Address::from(&host.id);
            let machine = match host.capacity {
                Capacity::Ssh(_) => DesiredChange::new(address, DesiredAction::Step(Action::Check), Work::Login(HostKey { key: self.presented(host.id.name()) })),
                _ => DesiredChange::new(address, DesiredAction::Supplied(acquisition_action(&host.origin)), Work::Machine(MachineOrder::from(host))),
            };
            [machine, self.preparation(host)]
        });
        machines.collect()
    }

    fn preparation(&self, host: &Machine) -> DesiredChange {
        let name = host.id.name();
        let address = machine_address(name, Some(Segment::Runtime));
        let facts = self.inventory.machines.get(name).filter(|seen| seen.provision != Some(Provision::Allocate)).and_then(|seen| seen.host.as_ref());
        let (action, engine) = match facts.map(|facts| &facts.docker) {
            Some(hosts::Runtime::Answering(docker))
                if let Fact(Ok(missing)) = &docker.missing_registries
                    && !missing.is_empty() =>
                (Action::Update, Engine::Running { id: docker.id.clone(), registries: missing.clone() }),
            Some(hosts::Runtime::Answering(docker)) => (Action::Check, Engine::Running { id: docker.id.clone(), registries: BTreeSet::new() }),
            Some(hosts::Runtime::Unread { .. } | hosts::Runtime::Unused) => (Action::Check, Engine::Running { id: None, registries: BTreeSet::new() }),
            None if self.inventory.is_silent(name) => (Action::Check, Engine::Unread),
            Some(hosts::Runtime::Absent { .. }) | None => (Action::Create, Engine::Missing { release: zirbana_machine::docker::RELEASE.to_string() }),
        };
        let (declared, prior) = (&host.upkeep, configuration::managed(self.state, name));
        let is_managed = !declared.is_empty() || prior.profile || self.named.maintenance.is_some();
        let upkeep = is_managed.then(|| HostUpkeep::new(declared, self.named.maintenance.clone()));
        let policy = self.machines.get(name).zip(facts).and_then(|(reached, facts)| configuration::policy(host, &self.connectivity, facts.ssh_port(reached.connection.port())));
        let opens = policy.as_ref().is_some_and(|policy| prior.applied.as_ref().is_none_or(|applied| !applied.contains(policy)));
        let installed = prior.applied.as_ref().map_or(0, BTreeSet::len).max(usize::from(prior.firewall));
        let closes = installed > usize::from(declared.firewall || policy.is_some()) && self.is_complete();
        let former = self.state.work(&address).and_then(|work| if let Work::Runtime(runtime) = work { runtime.upkeep.as_ref() } else { None });
        let prepared = self.state.record(&address).filter(|record| record.open().is_none()).and_then(|record| record.outputs()?.values.engine());
        let is_unchanged = prepared.is_some() && prepared == facts.and_then(Facts::engine) && (!declared.firewall || policy.is_some());
        let intent = match action {
            Action::Check if !self.inventory.is_silent(name) && (opens || closes || former != upkeep.as_ref()) => DesiredAction::Prepare(Action::Update),
            Action::Check if !self.is_whole() && self.is_known(name) && is_unchanged => DesiredAction::Step(Action::Check),
            _ => DesiredAction::Prepare(action),
        };
        DesiredChange::new(address, intent, Work::Runtime(Runtime { engine, upkeep }))
    }

    // --- [CLUSTERS]

    pub(super) fn clusters(&self) -> Vec<DesiredChange> {
        let clusters = self.named.clusters.iter().map(|cluster| {
            let address = Address::from(&cluster.id);
            let members = cluster.members().map(|member| machine_address(member.name(), Some(Segment::Runtime))).filter(|runtime| self.prepares(runtime));
            let is_installed = self.state.outputs::<Cluster>(&address).is_some();
            let change = DesiredChange::new(address, DesiredAction::Recorded, Work::Cluster(Cluster::from(cluster).reserving(&self.placement.reserved).saving(self.named.backup.as_ref())));
            if is_installed { change.following(members) } else { change.needing(members) }
        });
        clusters.collect()
    }

    // --- [MESHES]

    pub(super) fn meshes(&self) -> Vec<DesiredChange> {
        let mesh = self.inventory.mesh.as_ref();
        let membership = |machine: &Name, id: Uuid, intent: DesiredAction, request: &MembershipRequest| {
            DesiredChange::new(machine_address(machine, Some(Segment::Mesh(id))), intent, Work::Membership(request.clone()))
        };
        let connected = |id: Uuid, intent: DesiredAction, configuration: &MeshConfiguration| DesiredChange::new(Segment::Mesh(id).into(), intent, Work::Mesh(configuration.clone()));
        let joining = mesh.into_iter().flat_map(|mesh| mesh.requests.iter().map(move |(machine, request)| (machine.name(), mesh.id, request))).filter(|(machine, ..)| !self.state.is_down(machine));
        let joined = joining.map(|(machine, id, request)| membership(machine, id, DesiredAction::Workload, request));
        let declared = joined.chain(mesh.map(|mesh| connected(mesh.id, DesiredAction::Workload, &mesh.configuration)));
        if !self.is_complete() {
            return declared.collect();
        }
        let left = self.state.left_memberships(self.named, mesh).map(|(machine, id, request)| membership(machine, id, DesiredAction::Withdrawn, request));
        let former = self.state.left_meshes(mesh).map(|(id, configuration)| connected(id, DesiredAction::Withdrawn, configuration));
        let has_former = |mesh: &DeclaredMesh, (machine, request): (&Id<{ Kind::Machine }>, &MembershipRequest)| {
            let joined = self.state.membership(machine.name(), mesh.id).filter(|_| !self.state.is_down(machine.name()));
            joined.is_some_and(|joined| request.addresses(&joined.membership).len() < joined.membership.addresses.len().get())
        };
        let narrowing = mesh.filter(|mesh| mesh.requests.iter().any(|request| has_former(mesh, request)));
        let narrowing = narrowing.map(|mesh| DesiredChange::step(Address::from(Segment::Mesh(mesh.id)).child(Segment::Release), Action::Check));
        declared.chain(left).chain(former).chain(narrowing).collect()
    }

    // --- [CERTIFICATES]

    pub(super) fn certificates(&self) -> Vec<DesiredChange> {
        let routed = self.routes.iter().filter(|(owner, _)| self.includes(owner)).flat_map(|(_, routes)| routes);
        let selected = routed.filter_map(|routed| answering(&self.certificates, &routed.hostname)).collect::<BTreeSet<_>>();
        let declared = self.certificates.iter().filter(|(address, _)| self.covers(address) || selected.contains(address));
        let declared = declared.map(|(address, entity)| DesiredChange::new(address.clone(), DesiredAction::Recorded, Work::Certificate(CertificateRequest { issuer: entity.issuer.clone() })));
        let recorded = self.state.records.iter().filter(|(address, record)| address.kind() == Kind::Certificate && record.current.is_some());
        let is_public = self.certificates.values().any(|entity| matches!(entity.issuer, Issuer::Public { .. }));
        let account = self.named.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()).filter(|_| is_public);
        let account = account.map(|account| DesiredChange::new(account_address(), DesiredAction::Recorded, Work::Account(account.into())));
        let is_declared = |address: &Address| self.certificates.contains_key(address) || is_public && *address == account_address();
        let left = recorded.filter(|(address, _)| self.is_complete() && !is_declared(address));
        let left = left.map(|(address, _)| DesiredChange::new(address.clone(), DesiredAction::Withdrawn, Work::None));
        declared.chain(left).chain(account).collect()
    }

    // --- [WORKLOADS]

    pub(super) fn workloads(&self) -> Vec<DesiredChange> {
        let (resources, dependencies, recorded) = (&self.placement.resources, &self.placement.dependencies, &self.state.services);
        let restores = matches!(self.review, Review::Recovery(_));
        let includes = |address: &Address| self.includes(address);
        let installs = |address: &Address| (!restores || address.kind() == Kind::Container) && includes(address);
        let hosted = self.hosts().flat_map(|name| {
            let here = resources.instances.iter().filter(|instance| instance.hosting.runs_on(name)).collect::<Vec<_>>();
            let whole = machine_address(name, Some(Segment::Daemons));
            let serves = self.serves(&self.placement, name);
            let is_needed = |duty: &Name| serves || matches!(HostDuty::try_from(duty), Ok(HostDuty::Monitor | HostDuty::Supervisor));
            let duties = self.works.iter().filter(|(address, _)| matches!(address.segments(), [Segment::Machine(on), Segment::Daemon(duty)] if on == name && is_needed(duty)));
            let duties = duties.map(|(address, work)| DesiredChange::part(address.clone(), &whole, work.clone()));
            let left = self.inventory.leaving.iter().filter(|(address, on)| *on == name && self.leaves(address));
            let left = left.map(|(address, _)| DesiredChange { part_of: Some(whole.clone()), ..DesiredChange::new(address.clone(), DesiredAction::Withdrawn, Work::None) });
            let containers = resources.containers.iter().filter(|container| container.on.name() == name);
            let services = services(name, &here, containers, (dependencies, &self.works), recorded, &installs);
            let is_member = |address: &Address| address.kind() == Kind::Runtime && here.iter().any(|instance| instance.address().contains(address) && self.state.is_replicated(instance));
            let services = services.into_iter().filter(|change| !is_member(&change.address)).collect_vec();
            let restored = here.iter().filter(|_| restores).flat_map(|instance| {
                let sources = instance.shares.iter().flat_map(Share::sources).unique();
                sources.map(|owner| DesiredChange::step(owner.clone(), Action::Keep).needing([instance.address()])).collect_vec()
            });
            let supervised = daemons(name, resources.daemons.iter().filter(|daemon| daemon.on.name() == name && includes(&(&daemon.id).into())), (dependencies, &self.works));
            services.into_iter().chain(restored).chain(supervised).chain(duties).chain(left).collect_vec()
        });
        let managed = resources.instances.iter().filter(|instance| !matches!(instance.hosting, Hosting::Machines { .. })).flat_map(|instance| {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_open = self.includes(&address) || self.state.work(&runtime).is_none();
            let server = match self.inventory.managed.get(instance.name()).filter(|_| is_open) {
                Some(managed) => DesiredChange::new(runtime, DesiredAction::Supplied(acquisition_action(&managed.configuration.origin)), Work::HostedServer(managed.configuration.clone()))
                    .needing(managed.configuration.machines(self.named).filter(|machine| self.state.availability(machine).retains_work()).map(|machine| Address::from(&machine.id))),
                None => DesiredChange::step(runtime, Action::Check),
            };
            contents(instance, &[], &self.works, recorded, &includes).into_iter().chain([server])
        });
        let replicated = resources.instances.iter().filter(|instance| self.state.is_replicated(instance)).flat_map(|instance| self.members(instance));
        let creating = self.created_databases();
        let refused = ExternalRequest::declared(self.planner.values().view()).flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect_vec()).collect::<BTreeSet<_>>();
        let deployed = apps((dependencies, &self.works), self.deployed(), &self.placement.processes, |run| !refused.contains(&Address::from(&run.process)) && self.is_due(run, &creating));
        let deployed = deployed.into_iter().filter(|change| !restores || !matches!(change.intent, DesiredAction::Task { .. })).map(|change| match change.address.segments() {
            [app @ Segment::App(_), Segment::Process(_)] if change.intent == DesiredAction::Workload => DesiredChange { part_of: Some(Address::from(app.clone()).child(Segment::Release)), ..change },
            _ => change,
        });
        let volumes = resources.volumes.iter().filter_map(|volume| {
            let volume = &*volumes::standing(&self.state.volumes, volume);
            let on = volume.on.iter().filter_map(ComputeTarget::try_as_machine_ref);
            let machines = on.clone().map(|on| machine_address(on.name(), Some(Segment::Runtime))).filter(|runtime| self.prepares(runtime));
            let mut runtimes = machines.chain(volume.on.iter().filter_map(ComputeTarget::try_as_cluster_ref).map(Address::from));
            let first = runtimes.next()?;
            Some(match volume.shared_filesystem() {
                _ if restores => vec![DesiredChange::step(Address::from(&volume.id), Action::Keep).needing([first]).needing(runtimes)],
                Some(filesystem) => {
                    let mounts = on.map(|on| Address::from(filesystem).child(Segment::Machine(on.name().clone())));
                    volumes::shared::changes(volume).into_iter().chain([volumes::change(volume, first).needing([Address::from(filesystem)]).following(mounts)]).collect()
                }
                None => vec![volumes::change(volume, first).needing(runtimes)],
            })
        });
        let volumes = volumes.flatten().collect_vec();
        let is_silent = |change: &DesiredChange| matches!(change.address.segments(), [_, Segment::Machine(on)] if self.inventory.is_silent(on));
        let left = if restores { Vec::new() } else { volumes::shared::left(self.named, self.state, &volumes) };
        let volumes = volumes.into_iter().chain(left.into_iter().filter(|change| !is_silent(change)));
        let fetched = self.fetched(&self.placement).filter(|app| !self.waiting.contains_key(&Address::from(&app.id)));
        let fetched = fetched.map(|app| DesiredChange::step(Address::from(&app.id).child(Segment::Artifacts), Action::Check));
        hosted.chain(replicated).chain(managed).chain(deployed).chain(fetched).chain(volumes).chain(self.copying()).collect()
    }

    fn members(&self, instance: &Instance<Hosting>) -> Vec<DesiredChange> {
        let whole = instance.address().child(Segment::Runtime);
        if !self.replicates(&whole) {
            return vec![DesiredChange::step(whole, Action::Check)];
        }
        let members = instance.hosting.machines().map(|on| {
            let address = instance.address().child(Segment::Machine(on.name().clone()));
            let follows = self.state.services.member(instance.name(), Some(on.name())).is_ok_and(|server| server.member.slot.is_some());
            let action = match self.inventory.observations.get(&address).map(|observation| &observation.state) {
                _ if !follows => Action::Create,
                Some(ObservedState::Absent | ObservedState::Differs(_)) => Action::Update,
                Some(ObservedState::Current | ObservedState::Unread(_)) | None => Action::Check,
            };
            let member = DesiredChange::step(address, action);
            DesiredChange { part_of: Some(whole.clone()), ..member }
        });
        let members = members.collect_vec();
        let server = DesiredChange::new(whole.clone(), DesiredAction::Workload, self.works.get(&whole).cloned().unwrap_or(Work::None));
        members.into_iter().chain([server]).collect()
    }

    fn created_databases(&self) -> BTreeSet<&Address> {
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let databases = shares.filter(|share| share.owner.kind() == Kind::Database && share.origin == Origin::Create).map(|share| &share.owner);
        let is_absent = |address: &Address| match self.inventory.observations.get(address).map(|observation| &observation.state) {
            Some(ObservedState::Absent) => true,
            Some(ObservedState::Current | ObservedState::Differs(_)) => false,
            Some(ObservedState::Unread(_)) | None => self.state.work(address).is_none(),
        };
        databases.filter(|address| self.includes(address) && !self.inventory.copies.contains_key(*address) && is_absent(address)).collect()
    }

    fn is_due(&self, run: &Run, creating: &BTreeSet<&Address>) -> bool {
        match &run.trigger {
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => false,
            Trigger::Seed(database) => creating.contains(&Address::from(&run.process.app).child(Segment::Database(database.clone()))),
            Trigger::Release => self.contents.get(run.process.app.name()).is_some_and(|contents| {
                let task = Address::from(&run.process);
                let is_finished = self.state.last_runs.get(&task).is_some_and(|last| last.has_finished(contents.identity));
                let mut shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, &task).into_iter();
                !is_finished || shares.any(|(_, share)| creating.contains(&share.owner) || self.state.work(&share.owner).is_none())
            }),
        }
    }

    pub(super) fn is_loading(&self, owner: &Address) -> bool { self.inventory.copies.contains_key(owner) || self.state.awaited().contains(owner) }

    pub(super) fn copying(&self) -> Option<DesiredChange> {
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let resources = shares.map(|share| &share.owner).filter(|owner| self.is_loading(owner)).cloned().collect::<BTreeSet<_>>();
        let original = self.review.original();
        let copying = Copying { environment: original.map(|original| original.environment.clone().into()), schedules: original.is_some_and(|original| original.schedules), resources };
        (!copying.resources.is_empty()).then(|| DesiredChange::new(Segment::Backup.into(), DesiredAction::Step(Action::Run), Work::Copying(copying)))
    }

    // --- [TRAFFIC]

    pub(super) fn closing(&self, obsolete: &Obsolete<'_>) -> impl Iterator<Item = Address> {
        let staying = self.entrances.iter().filter(|entrance| !obsolete.hostnames.is_empty() && !obsolete.entrances.contains(entrance.name()));
        staying.map(|entrance| machine_address(entrance.name(), Some(Segment::Ingress)).child(Segment::Release))
    }

    fn opening(&self) -> Vec<&'plan Id<{ Kind::Machine }>> {
        let serving = self.named.machines.iter().filter(|machine| self.entrances.contains(&machine.id) && self.state.availability(machine).retains_work()).map(|machine| &machine.id);
        let (recorded, others): (Vec<_>, Vec<_>) = serving.partition(|entrance| self.state.entrance(entrance).is_some());
        if self.is_whole() || recorded.is_empty() { [recorded, others].concat() } else { recorded }
    }

    pub(super) fn traffic(&self, obsolete: &Obsolete<'_>) -> Vec<DesiredChange> {
        let owners = self.routes.iter().filter(|(owner, _)| self.includes(owner)).collect::<BTreeMap<_, _>>();
        let returns = self.review.machine().is_some_and(|cut| self.entrances.contains(cut.machine) && self.state.entrance(cut.machine).is_some());
        let opens = !owners.is_empty() || returns;
        if !opens && obsolete.publications.is_empty() {
            return Vec::new();
        }
        let public = || owners.values().copied().flatten().filter(|route| route.route.visibility == Visibility::Public);
        let is_proxied = |zone: &Address| public().any(|route| route.route.edge.is_some() && Address::from(route.zone.id()) == *zone);
        let tunnels = edge::tunnels(self.named).into_iter().filter(|(tunnel, _)| tunnel.parent().is_some_and(|zone| is_proxied(&zone))).flat_map(|(tunnel, (_, declared))| {
            let runtime = DesiredChange::step(tunnel.child(Segment::Runtime), Action::Check);
            [DesiredChange::new(tunnel, DesiredAction::Supplied(acquisition_action(&declared.origin)), Work::Tunnel(Tunnel { origin: declared.origin.clone() })), runtime]
        });
        let publication = |owner: &Address, routes: Routes| {
            let release = owner.child(Segment::Release);
            let ingress = owner.child(Segment::Ingress);
            match (owner.kind(), routes.is_empty()) {
                (Kind::Container, true) => DesiredChange::new(ingress, DesiredAction::Withdrawn, Work::None),
                (Kind::Container, false) => DesiredChange::new(ingress, DesiredAction::Recorded, Work::Routes(routes)),
                (_, true) => DesiredChange { part_of: Some(release), ..DesiredChange::new(ingress, DesiredAction::Step(Action::Remove), Work::Routes(routes)) },
                (_, false) => DesiredChange::part(ingress, &release, Work::Routes(routes)),
            }
        };
        let published = owners.iter().map(|(owner, routes)| publication(owner, Routes::from(routes.as_slice())));
        let withdrawn = obsolete.publications.iter().map(|owner| publication(owner, Routes::default()));
        let visibilities = Addressed::published(self.routes.values().flatten().copied());
        let announced = owners.iter().flat_map(|(owner, routes)| routes.iter().map(move |route| (owner, route)));
        let announced = announced.filter(|(_, route)| visibilities.get(&route.hostname) == Some(&route.route.visibility));
        let announced = announced.map(|(owner, route)| {
            let zone = Address::from(route.zone.id());
            let tunnel = route.route.edge.is_some().then(|| zone.child(Segment::Tunnel).child(Segment::Runtime));
            let work = Work::Route(Announcement::new(route, self.named.ingress.as_ref()));
            DesiredChange::new(Segment::Route(route.hostname.clone()).into(), DesiredAction::Recorded, work).needing(tunnel).needing([zone, owner.child(Segment::Ingress)])
        });
        let proxies = self.named.ingress.iter().filter(|_| opens).flat_map(|ingress| self.opening().into_iter().map(move |entrance| (entrance, Proxy::new(ingress, entrance))));
        let proxies = proxies.map(|(entrance, proxy)| DesiredChange::new(machine_address(entrance.name(), Some(Segment::Ingress)), DesiredAction::Workload, Work::Ingress(proxy)));
        tunnels.chain(proxies).chain(published).chain(withdrawn).chain(announced).collect()
    }

    // --- [RELEASES]

    pub(super) fn releases(&self, obsolete: &Obsolete<'_>) -> Vec<DesiredChange> {
        let release = |owner: Address| owner.child(Segment::Release);
        let deployed = self.deployed().map(|app| {
            let work = self.contents.get(app.id.name()).map_or(Work::None, |contents| Work::Release(contents.clone()));
            DesiredChange::new(release((&app.id).into()), DesiredAction::Recorded, work)
        });
        let images = self.hosts().map(|name| DesiredChange::step(machine_address(name, Some(Segment::Artifacts)), Action::Check));
        let networks = self.topology.provided().filter(|network| network.origin == Origin::Create);
        let networks = networks.map(|network| DesiredChange::step(release(Address::from(&network.id).child(Segment::Ingress)), Action::Check));
        if !self.is_complete() {
            let unread = self.inventory.unresolved().filter_map(|unresolved| unresolved.address).collect::<BTreeSet<_>>();
            return deployed.chain(images).chain(networks.filter(|step| unread.contains(&step.address))).collect();
        }
        let removed = self.undeclared().into_iter().map(|name| DesiredChange::new(release(Segment::App(name).into()), DesiredAction::Withdrawn, Work::None));
        let retires = |is_obsolete: bool| if is_obsolete { Action::Remove } else { Action::Check };
        let shared = self.placement.resources.instances.iter().filter(|instance| is_shared(instance));
        let shared = shared.map(|instance| DesiredChange::step(release(instance.address()), retires(!unclaimed(instance, self.state).is_empty() || self.state.services.is_passing(instance))));
        let backends = self.state.backends();
        let serving = backends.keys().filter_map(ComputeTarget::try_as_machine_ref).map(Id::name).collect::<BTreeSet<_>>();
        let mut owners = self.routes.keys().filter(|owner| self.includes(owner)).chain(&obsolete.publications);
        let routes_container = owners.any(|owner| owner.kind() == Kind::Container);
        let hosts = self.hosts().map(|name| (name, obsolete.containers.contains_key(name))).filter(|(name, is_obsolete)| *is_obsolete || routes_container || serving.contains(name));
        let hosts = hosts.map(|(name, is_obsolete)| DesiredChange::step(machine_address(name, Some(Segment::Release)), retires(is_obsolete)));
        let entrances = obsolete.entrances.iter().map(|name| release(machine_address(name, Some(Segment::Ingress)))).chain(self.closing(obsolete));
        let entrances = entrances.map(|entrance| DesiredChange::step(entrance, Action::Remove));
        deployed.chain(images).chain(removed).chain(shared).chain(hosts).chain(networks).chain(entrances).collect()
    }
}

const fn is_shared(instance: &Instance<Hosting>) -> bool {
    match &instance.hosting {
        Hosting::Provider { .. } => true,
        Hosting::Machines { engine, .. } => matches!(engine, ServiceEngine::Postgres | ServiceEngine::Valkey | ServiceEngine::Redis | ServiceEngine::Seaweedfs | ServiceEngine::Rustfs),
        Hosting::Unserved(_) => false,
    }
}
