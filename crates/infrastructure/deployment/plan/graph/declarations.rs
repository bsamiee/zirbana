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
use zirbana_firewall::{Change, Policy};
use zirbana_machine::docker::RELEASE;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{Action, Reason};

use super::Planning;
use crate::DeploymentError;
use crate::application::task::data_shares;
use crate::changes::{Workloads, acquisition_action};
use crate::containers::volumes;
use crate::machines::configuration::Rules;
use crate::machines::hosts::{self, Facts, Provision};
use crate::machines::{filesystems, storage};
use crate::network::certificates::answering;
use crate::network::ingress::{dns, edge};
use crate::plan::{Extent, Purpose};
use crate::services::external::ExternalRequest;
use crate::services::hosted::unclaimed;
use crate::state::claimed;
use crate::state::work::certificates::CertificateRequest;
use crate::state::work::clusters::Cluster;
use crate::state::work::continuity::Copying;
use crate::state::work::machines::{Engine, HostKey, HostUpkeep, MachineOrder, Runtime};
use crate::state::work::meshes::MembershipRequest;
use crate::state::work::routes::{Announcement, Proxy, Routes, Tunnel};
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};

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
        let is_closing = planning.environment.public_ingress(&planning.placement.routes).is_none();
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

    pub(super) fn infrastructure(&self) -> Result<Vec<Desired<Infrastructure>>, DeploymentError> {
        let zones = dns::followed(self.environment, self.state).map(|(address, zone, origin)| {
            let first = if matches!(origin, Origin::Adopt { .. }) { Action::Adopt } else { Action::Read };
            Desired::supplied(address, first, zone.clone().into())
        });
        let networks = self.topology.parts.iter().map(|(address, part)| {
            let first = if address.kind() == Kind::Peering { Action::Create } else { part.origin.as_ref().map_or(Action::Update, acquisition_action) };
            Desired::supplied(address.clone(), first, part.clone().into())
        });
        let assets = self.environment.assets().map(|asset| storage::changes(asset, self.environment, self.state)).collect::<Result<Vec<_>, _>>()?;
        let is_unread = |address: &Address| match StepKind::of(address) {
            Some(StepKind::Subnet(network, _) | StepKind::Gateway(network, _) | StepKind::RouteTable(network, _)) => !self.inventory.connectivity.contains_key(network),
            _ => false,
        };
        let left = self.topology.obsolete().into_iter().filter(|address| !is_unread(address)).map(Desired::withdrawn);
        let hosted = filesystems::hosted::changes(&self.connectivity, &self.inventory.hosted);
        let shared = [hosted, filesystems::exports::changes(&self.connectivity), filesystems::mounts::changes(&self.connectivity)];
        Ok(zones.chain(networks).chain(assets.into_iter().chain(shared).flatten()).chain(left).collect())
    }

    pub(super) fn machines(&self) -> Vec<Desired<Infrastructure>> {
        let machines = self.environment.machines.iter().flat_map(|host| {
            let address = Address::from(&host.id);
            let machine = match host.capacity {
                Capacity::Ssh(_) => Desired { work: HostKey { key: self.presented(host.id.name()) }.into(), ..Desired::<Infrastructure>::step(address, Action::Check) },
                _ => Desired::supplied(address, acquisition_action(&host.origin), MachineOrder::from(host).into()),
            };
            [machine, self.preparation(host)]
        });
        machines.collect()
    }

    pub(crate) fn has_lost(&self, rules: Rules<'_>, machine: &Name) -> bool {
        let settings = self.inventory.machines.get(machine).and_then(|seen| seen.settings.as_ref());
        settings.is_some_and(|settings| settings.has_lost(&self.project, self.state, rules, machine))
    }

    fn preparation(&self, host: &Machine) -> Desired<Infrastructure> {
        let name = host.id.name();
        let address = Address::from(StepKind::Runtime(name));
        let facts = self.inventory.machines.get(name).filter(|seen| seen.provision != Some(Provision::Allocate)).and_then(|seen| seen.host.as_ref());
        let is_silent = self.inventory.is_silent(name);
        let (action, engine) = match facts.map(|facts| &facts.docker) {
            Some(hosts::Runtime::Answering(docker)) => {
                let registries = docker.missing_registries.0.as_ref().ok().cloned().unwrap_or_default();
                (if registries.is_empty() { Action::Check } else { Action::Update }, Engine::Running { id: docker.id.clone(), registries })
            }
            Some(hosts::Runtime::Unread { .. } | hosts::Runtime::Unused) => (Action::Check, Engine::Running { id: None, registries: BTreeSet::new() }),
            None if is_silent => (Action::Check, Engine::Unread),
            Some(hosts::Runtime::Absent { .. }) | None => (Action::Create, Engine::Missing { release: RELEASE.to_string() }),
        };
        let (declared, prior) = (&host.upkeep, self.state.managed(name));
        let is_managed = !declared.is_empty() || prior.profile || self.environment.maintenance.is_some();
        let upkeep = is_managed.then(|| HostUpkeep::new(declared, self.environment.maintenance.clone()));
        let policy = self.machines.get(name).zip(facts).map(|(reached, facts)| self.connectivity.host_policy(host, facts.ssh_port(reached.connection.config().port)));
        let policy = policy.filter(|policy| *policy != Policy::NONE);
        let opens = policy.as_ref().is_some_and(|policy| prior.applied.is_none_or(|applied| Change::Open.apply(applied, policy) != *applied));
        let closes = self.is_complete() && prior.applied.map_or(prior.firewall && !declared.firewall, |applied| applied != policy.as_ref().unwrap_or(const { &Policy::NONE }));
        let is_lost = policy.is_some() && self.has_lost(Rules::Host, name) || self.is_complete() && self.state.copy_rules(name).any(|(process, _)| self.has_lost(Rules::Copies(process), name));
        let former = self.state.work_of::<Runtime>(&address);
        let is_redeclared = former.and_then(|runtime| runtime.upkeep.as_ref()) != upkeep.as_ref();
        let prepared = self.state.record(&address).filter(|record| record.open().is_none()).and_then(|record| record.outputs_of::<Runtime>()?.engine.as_deref());
        let is_unchanged = prepared.is_some() && prepared == facts.and_then(Facts::engine) && (!declared.firewall || policy.is_some());
        let is_changing = action == Action::Check && !is_silent && (opens || closes || is_lost || is_redeclared);
        let is_known = action == Action::Check && !is_changing && !self.is_whole() && self.is_known(name) && is_unchanged;
        let action = if is_changing { Action::Update } else { action };
        let drifted =
            self.inventory.observations.get(&address).filter(|_| is_lost).map(|seen| seen.fields.values().flatten().filter(|field| field.is_drifted()).map(|field| field.name.clone()).collect());
        let redeclared = (former.is_some() && is_redeclared).then(|| BTreeSet::from(["upkeep".to_owned()]));
        let step = Desired::<Infrastructure> { work: Runtime { engine, upkeep }.into(), recorded: !is_known, ..Desired::<Infrastructure>::step(address, action) };
        let reason = drifted.map(Reason::Drifted).or_else(|| redeclared.map(Reason::Declared)).filter(|_| action == Action::Update);
        Desired { management: reason.map_or(step.management, |reason| Management::Performed(action, reason)), ..step }
    }

    // --- [CLUSTERS]

    pub(super) fn clusters(&self) -> Vec<Desired<Infrastructure>> {
        let clusters = self.environment.clusters.iter().map(|cluster| {
            let address = Address::from(&cluster.id);
            let members = cluster.members().map(|member| Address::from(StepKind::Runtime(member.name()))).filter(|runtime| self.prepares(runtime));
            let is_installed = self.state.outputs::<Cluster>(&address).is_some();
            let work = Cluster::from(cluster).reserving(&self.placement.reserved).saving(self.environment.backup.as_ref());
            let management = Management::Placed(if work.is_read() { Action::Read } else { Action::Create });
            let change = Desired { management, ..Desired::<Infrastructure>::recorded(address, work.into()) };
            if is_installed { change.following(members) } else { change.needing(members) }
        });
        clusters.collect()
    }

    // --- [MESHES]

    pub(crate) fn leaves_mesh(&self, mesh: Uuid, machine: &Name) -> bool { !(self.inventory.mesh.as_ref().is_some_and(|declared| declared.id == mesh) && self.find::<Machine>(machine).is_some()) }

    pub(super) fn meshes(&self) -> Vec<Desired<Infrastructure>> {
        let mesh = self.inventory.mesh.as_ref();
        let requests = || {
            let members = mesh.into_iter().flat_map(|mesh| mesh.members.iter().filter_map(move |machine| Some((mesh.id, machine.name(), mesh.request(machine)?))));
            members.filter(|(_, machine, _)| !self.state.is_down(machine))
        };
        let joining = requests().map(|(id, machine, request)| Desired::placed(StepKind::Membership(machine, &id).into(), request.into()));
        let connected = mesh.map(|mesh| Desired::placed(StepKind::Mesh(&mesh.id).into(), mesh.configuration.clone().into()));
        let declared = joining.chain(connected);
        if !self.is_complete() {
            return declared.collect();
        }
        let memberships = self.state.membership_requests().unique_by(|&(machine, id, _)| (machine, id)).filter(|&(machine, id, _)| self.leaves_mesh(id, machine));
        let memberships = memberships.map(|(machine, id, request)| Desired { work: request.clone().into(), ..Desired::<Infrastructure>::withdrawn(StepKind::Membership(machine, &id).into()) });
        let left = self.state.left_meshes(mesh).map(|(id, configuration)| Desired { work: configuration.clone().into(), ..Desired::<Infrastructure>::withdrawn(StepKind::Mesh(&id).into()) });
        let has_former = |(id, machine, request): (_, &Name, MembershipRequest)| {
            let joined = self.state.mesh(id).member(machine);
            joined.is_some_and(|joined| request.addresses(&joined.membership).len() < joined.membership.addresses.len().get())
        };
        let narrowing = mesh.filter(|_| requests().any(has_former)).map(|mesh| Desired::step(StepKind::MeshRelease(&mesh.id).into(), Action::Check));
        declared.chain(memberships).chain(left).chain(narrowing).collect()
    }

    // --- [CERTIFICATES]

    pub(super) fn certificates(&self) -> Vec<Desired<Infrastructure>> {
        let routed = self.routes.iter().filter(|(owner, _)| self.includes(owner)).flat_map(|(_, routes)| routes);
        let selected = routed.filter_map(|routed| answering(&self.certificates, &routed.hostname)).collect::<BTreeSet<_>>();
        let declared = self.certificates.iter().filter(|(address, _)| self.covers(address) || selected.contains(address));
        let declared = declared.map(|(address, entity)| Desired::recorded(address.clone(), CertificateRequest { issuer: entity.issuer.clone() }.into()));
        let is_public = self.certificates.values().any(|entity| entity.issuer.is_public());
        let account = self.environment.ingress.as_ref().and_then(|ingress| ingress.certificates.as_ref()).filter(|_| is_public);
        let account = account.map(|account| Desired::recorded(StepKind::Account.into(), Work::Account(account.into())));
        let is_declared = |address: &Address| self.certificates.contains_key(address) || is_public && StepKind::of(address) == Some(StepKind::Account);
        let recorded = self.state.records.iter().filter(|(address, record)| address.kind() == Kind::Certificate && record.current.is_some());
        let left = recorded.filter(|(address, _)| self.is_complete() && !is_declared(address)).map(|(address, _)| Desired::withdrawn(address.clone()));
        declared.chain(left).chain(account).collect()
    }

    // --- [WORKLOADS]

    pub(super) fn workloads(&self) -> Vec<Desired<Infrastructure>> {
        let resources = &self.placement.resources;
        let workloads = Workloads { dependencies: &self.placement.dependencies, works: &self.works, services: &self.state.services };
        let restores = matches!((&self.review.extent, &self.review.purpose), (Extent::Workloads(_), Purpose::Restore(_)));
        let includes = |address: &Address| self.includes(address);
        let installs = |address: &Address| (!restores || address.kind() == Kind::Container) && includes(address);
        let hosted = self.hosts().flat_map(|name| {
            let here = resources.instances.iter().filter(|instance| instance.hosting.runs_on(name)).collect::<Vec<_>>();
            let whole = Address::from(StepKind::Daemons(name));
            let serves = self.serves(&self.placement, name);
            let is_needed = |duty: &Name| serves || matches!(HostDuty::try_from(duty), Ok(HostDuty::Monitor | HostDuty::Supervisor));
            let duties = self.works.iter().filter(|(address, _)| matches!(StepKind::of(address), Some(StepKind::Duty(on, duty)) if on == name && is_needed(duty)));
            let duties = duties.map(|(address, work)| Desired::placed(address.clone(), work.clone()).within(&whole));
            let left = self.inventory.leaving.iter().filter(|(address, on)| *on == name && self.leaves(address));
            let left = left.map(|(address, _)| Desired::withdrawn(address.clone()).within(&whole));
            let containers = resources.containers.iter().filter(|container| container.on.name() == name);
            let is_member = |address: &Address| address.kind() == Kind::Runtime && here.iter().any(|instance| instance.address().contains(address) && self.state.is_replicated(instance));
            let services = workloads.servers(name, &here, containers, &installs).into_iter().filter(|change| !is_member(&change.address)).collect_vec();
            let restored = here.iter().filter(|_| restores).flat_map(|instance| {
                let sources = instance.shares.iter().flat_map(Share::sources).unique();
                sources.map(|owner| Desired::step(owner.clone(), Action::Keep).needing([instance.address()])).collect_vec()
            });
            let supervised = workloads.daemons(name, resources.daemons.iter().filter(|daemon| daemon.on.name() == name && includes(&(&daemon.id).into())));
            services.into_iter().chain(restored).chain(supervised).chain(duties).chain(left).collect_vec()
        });
        let managed = resources.instances.iter().filter(|instance| !matches!(instance.hosting, Hosting::Machines { .. })).flat_map(|instance| {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_open = self.includes(&address) || self.state.work(&runtime).is_none();
            let server = match self.inventory.managed.get(instance.name()).filter(|_| is_open) {
                Some(managed) => {
                    let users = managed.configuration.machines(self.environment).filter(|machine| self.state.availability(machine).retains_work());
                    let first = acquisition_action(&managed.configuration.origin);
                    Desired::supplied(runtime, first, managed.configuration.clone().into()).needing(users.map(|machine| Address::from(&machine.id)))
                }
                None => Desired::step(runtime, Action::Check),
            };
            workloads.shares(instance, &[], &includes).into_iter().chain([server])
        });
        let replicated = resources.instances.iter().filter(|instance| self.state.is_replicated(instance)).flat_map(|instance| self.members(instance));
        let creating = self.created_databases();
        let refused = ExternalRequest::declared(self.values().view()).flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect_vec()).collect::<BTreeSet<_>>();
        let deployed = self.deployed().flat_map(|app| {
            let [artifacts, release] = [StepKind::Artifacts(app.id.name()), StepKind::Release(app.id.name())].map(Address::from);
            let processes = workloads.processes(app, &self.placement.processes, |run| !refused.contains(&run.address()) && self.is_due(run, &creating));
            let processes = processes.map(|change| change.needing([artifacts.clone()])).filter_map(|change| match change.management {
                Management::Placed(_) => Some(change.within(&release)),
                _ => (!restores).then_some(change),
            });
            processes.collect_vec().into_iter().chain([workloads.change(artifacts)])
        });
        let volumes = resources.volumes.iter().filter_map(|volume| {
            let volume = &*volumes::in_place(&self.state.volumes, volume);
            let machines = volume.on.machines().map(Id::name);
            let clusters = volume.on.clusters().map(Address::from).collect_vec();
            let runtimes = machines.clone().map(|on| Address::from(StepKind::Runtime(on))).filter(|runtime| self.prepares(runtime));
            let runtimes = runtimes.chain(clusters.iter().cloned()).collect_vec();
            (!runtimes.is_empty()).then(|| match volume.shared_filesystem() {
                _ if restores => vec![Desired::step(Address::from(&volume.id), Action::Keep).needing(runtimes)],
                Some(filesystem) => {
                    let mounts = machines.map(|on| StepKind::Mount(filesystem.name(), on).into());
                    let whole = volumes::change(volume).needing(clusters).needing([Address::from(filesystem)]).following(mounts);
                    volumes::shared::changes(volume).into_iter().chain([whole]).collect()
                }
                None => vec![volumes::change(volume).needing(runtimes)],
            })
        });
        let volumes = volumes.flatten().collect_vec();
        let is_silent = |change: &Desired<Infrastructure>| matches!(StepKind::of(&change.address), Some(StepKind::VolumeMount(_, on)) if self.inventory.is_silent(on));
        let left = if restores { Vec::new() } else { self.state.withdrawn_mounts(&self.environment.machines, &volumes) };
        let volumes = volumes.into_iter().chain(left.into_iter().filter(|change| !is_silent(change)));
        let fetched = self.fetched(&self.placement).filter(|app| !self.waiting.contains_key(&Address::from(&app.id)));
        let fetched = fetched.map(|app| Desired::step(StepKind::Artifacts(app.id.name()).into(), Action::Check));
        hosted.chain(replicated).chain(managed).chain(deployed).chain(fetched).chain(volumes).chain(self.copying()).collect()
    }

    fn members(&self, instance: &Instance<Hosting>) -> Vec<Desired<Infrastructure>> {
        let whole = instance.address().child(Segment::Runtime);
        if !self.replicates(&whole) {
            return vec![Desired::step(whole, Action::Check)];
        }
        let members = instance.hosting.machines().map(|on| {
            let address = instance.address().child(Segment::Machine(on.name().clone()));
            let follows = self.state.services.has_data(instance.name(), on.name());
            let (action, reason) = match self.inventory.observations.get(&address).map(|observation| &observation.state) {
                _ if !follows => (Action::Create, Reason::Missing),
                Some(ObservedState::Absent) => (Action::Update, Reason::Requested),
                Some(ObservedState::Differs(fields)) => (Action::Update, Reason::Drifted(fields.iter().cloned().collect())),
                Some(ObservedState::Current | ObservedState::Unread(_)) | None => (Action::Check, Reason::Standing),
            };
            Desired { management: Management::Performed(action, reason), ..Desired::<Infrastructure>::step(address, action) }.within(&whole)
        });
        let server = Desired::placed(whole.clone(), self.works.get(&whole).cloned().unwrap_or_default());
        members.chain([server]).collect()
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
                let task = run.address();
                let is_finished = self.state.last_runs.get(&task).is_some_and(|last| last.has_finished(contents.identity));
                let mut shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, &task).into_iter();
                !is_finished || shares.any(|(_, share)| creating.contains(&share.owner) || self.state.work(&share.owner).is_none())
            }),
        }
    }

    pub(super) fn is_loading(&self, owner: &Address) -> bool { self.inventory.copies.contains_key(owner) || self.state.awaited().contains(owner) }

    pub(super) fn copying(&self) -> Option<Desired<Infrastructure>> {
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let resources = shares.map(|share| &share.owner).filter(|owner| self.is_loading(owner)).cloned().collect::<BTreeSet<_>>();
        let original = self.review.original;
        let copying = Copying { environment: original.map(|original| original.environment.clone().into()), schedules: original.is_some_and(|original| original.schedules), resources };
        (!copying.resources.is_empty()).then(|| Desired { work: copying.into(), ..Desired::<Infrastructure>::step(StepKind::DataCopy.into(), Action::Run) })
    }

    // --- [TRAFFIC]

    pub(super) fn closing(&self, obsolete: &Obsolete<'_>) -> impl Iterator<Item = Address> {
        let staying = self.entrances.iter().map(Id::name).filter(|entrance| !obsolete.hostnames.is_empty() && !obsolete.entrances.contains(*entrance));
        staying.map(|entrance| StepKind::ProxyRelease(entrance).into())
    }

    fn opening(&self) -> Vec<&'plan Id<{ Kind::Machine }>> {
        let serving = self.environment.machines.iter().filter(|machine| self.entrances.contains(&machine.id) && self.state.availability(machine).retains_work()).map(|machine| &machine.id);
        let (recorded, others): (Vec<_>, Vec<_>) = serving.partition(|entrance| self.state.entrance(entrance).is_some());
        if self.is_whole() || recorded.is_empty() { [recorded, others].concat() } else { recorded }
    }

    pub(super) fn traffic(&self, obsolete: &Obsolete<'_>) -> Vec<Desired<Infrastructure>> {
        let owners = self.routes.iter().filter(|(owner, _)| self.includes(owner)).collect::<BTreeMap<_, _>>();
        let returns = matches!(&self.review.extent, Extent::Machine(cut) if self.entrances.contains(cut.machine) && self.state.entrance(cut.machine).is_some());
        let opens = !owners.is_empty() || returns;
        if !opens && obsolete.publications.is_empty() {
            return Vec::new();
        }
        let proxied = owners.values().copied().flatten().filter(|route| route.route.visibility == Visibility::Public && route.route.edge.is_some());
        let proxied = proxied.map(|route| Address::from(route.zone.id())).collect::<BTreeSet<_>>();
        let tunnels = edge::tunnels(self.environment).into_iter().filter(|(tunnel, _)| tunnel.parent().is_some_and(|zone| proxied.contains(&zone))).flat_map(|(tunnel, (_, declared))| {
            let connector = Desired::step(tunnel.child(Segment::Runtime), Action::Check);
            [Desired::supplied(tunnel, acquisition_action(&declared.origin), Tunnel { origin: declared.origin.clone() }.into()), connector]
        });
        let publication = |owner: &Address, routes: Routes| {
            let (release, ingress) = (owner.child(Segment::Release), owner.child(Segment::Ingress));
            match (owner.kind(), routes.is_empty()) {
                (Kind::Container, true) => Desired::withdrawn(ingress),
                (Kind::Container, false) => Desired::recorded(ingress, routes.into()),
                (_, true) => Desired { work: routes.into(), ..Desired::<Infrastructure>::step(ingress, Action::Remove) }.within(&release),
                (_, false) => Desired::placed(ingress, routes.into()).within(&release),
            }
        };
        let published = owners.iter().map(|(owner, routes)| publication(owner, Routes::from(routes.as_slice())));
        let withdrawn = obsolete.publications.iter().map(|owner| publication(owner, Routes::default()));
        let visibilities = Addressed::published(self.routes.values().flatten().copied());
        let announced = owners.iter().flat_map(|(owner, routes)| routes.iter().map(move |route| (owner, route)));
        let announced = announced.filter(|(_, route)| visibilities.get(&route.hostname) == Some(&route.route.visibility)).map(|(owner, route)| {
            let zone = route.zone.id();
            let connector = route.route.edge.as_ref().map(|_| StepKind::Connector(zone.domain()).into());
            let work = Announcement::new(route, self.environment.ingress.as_ref());
            Desired::recorded(StepKind::Route(&route.hostname).into(), work.into()).needing(connector).needing([zone.into(), owner.child(Segment::Ingress)])
        });
        let proxies = self.environment.ingress.iter().filter(|_| opens).flat_map(|ingress| self.opening().into_iter().map(move |entrance| (entrance, Proxy::new(ingress, entrance))));
        let proxies = proxies.map(|(entrance, proxy)| Desired::placed(StepKind::Proxy(entrance.name()).into(), proxy.into()));
        tunnels.chain(proxies).chain(published).chain(withdrawn).chain(announced).collect()
    }

    // --- [RELEASES]

    pub(super) fn releases(&self, obsolete: &Obsolete<'_>) -> Vec<Desired<Infrastructure>> {
        let deployed = self.deployed().map(|app| app.id.name()).map(|app| {
            let work = self.contents.get(app).cloned().map_or_default(Work::Release);
            Desired::recorded(StepKind::Release(app).into(), work)
        });
        let images = self.hosts().map(|name| Desired::step(StepKind::MachineArtifacts(name).into(), Action::Check));
        let networks = self.provided_networks().filter(|network| network.origin == Origin::Create);
        let networks = networks.map(|network| Desired::step(StepKind::FirewallRelease(network.id.name()).into(), Action::Check));
        if !self.is_complete() {
            let unread = self.inventory.unresolved().filter_map(|unresolved| unresolved.address().cloned()).collect::<BTreeSet<_>>();
            return deployed.chain(images).chain(networks.filter(|step| unread.contains(&step.address))).collect();
        }
        let removed = self.undeclared().into_iter().map(|app| Desired::withdrawn(StepKind::Release(&app).into()));
        let retires = |is_obsolete: bool| if is_obsolete { Action::Remove } else { Action::Check };
        let has_logins = |instance: &&Instance<Hosting>| instance.hosting.engine().is_none_or(|engine| engine.secrets().is_some_and(|generated| !generated.is_empty()));
        let shared = self.placement.resources.instances.iter().filter(has_logins).map(|instance| {
            let is_obsolete = !unclaimed(instance, self.state).is_empty() || self.state.services.is_passing(instance);
            Desired::step(instance.address().child(Segment::Release), retires(is_obsolete))
        });
        let backends = self.state.backends();
        let serving = backends.keys().filter_map(ComputeTarget::try_as_machine_ref).map(Id::name).collect::<BTreeSet<_>>();
        let mut owners = self.routes.keys().filter(|owner| self.includes(owner)).chain(&obsolete.publications);
        let routes_container = owners.any(|owner| owner.kind() == Kind::Container);
        let hosts = self.hosts().map(|name| (name, obsolete.containers.contains_key(name))).filter(|(name, is_obsolete)| *is_obsolete || routes_container || serving.contains(name));
        let hosts = hosts.map(|(name, is_obsolete)| Desired::step(StepKind::MachineRelease(name).into(), retires(is_obsolete)));
        let entrances = obsolete.entrances.iter().map(|name| StepKind::ProxyRelease(name).into()).chain(self.closing(obsolete));
        let entrances = entrances.map(|entrance| Desired::step(entrance, Action::Remove));
        deployed.chain(images).chain(removed).chain(shared).chain(hosts).chain(networks).chain(entrances).collect()
    }
}
