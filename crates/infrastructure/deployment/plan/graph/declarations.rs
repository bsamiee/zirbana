use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use uuid::Uuid;
use zirbana::app::process::Trigger;
use zirbana::daemon::HostDuty;
use zirbana::machine::{Capacity, Machine};
use zirbana::names::{Hostname, Name};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Origin, Segment};
use zirbana::route::Addressed;
use zirbana_docker::installation::RELEASE;
use zirbana_firewall::{Change, Policy};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Hosting, Instance, ServicePlacement, Share};
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption, Reason};

use super::Planning;
use crate::DeploymentError;
use crate::application::task::data_shares;
use crate::changes::acquisition_action;
use crate::changes::observation::ResourceObservation;
use crate::containers::volumes;
use crate::filesystems;
use crate::machines::hosts;
use crate::machines::storage;
use crate::network::certificates::answering;
use crate::network::ingress::{dns, edge};
use crate::plan::resources::Workloads;
use crate::services::external::ExternalRequest;
use crate::services::unclaimed;
use crate::state::claimed;
use crate::state::work::certificates::CertificateRequest;
use crate::state::work::clusters::Cluster;
use crate::state::work::continuity::Copying;
use crate::state::work::machines::{Engine, HostKey, HostUpkeep, MachineOrder, Runtime};
use crate::state::work::meshes::MembershipRequest;
use crate::state::work::observed::Observed;
use crate::state::work::routes::{Announcement, Proxy, Routes, Tunnel};
use crate::state::work::steps::StepKind;
use crate::state::work::workloads::Purpose;
use crate::state::work::{Infrastructure, Work};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Obsolete {
    pub entrances: BTreeSet<Name>,
    pub observations: BTreeMap<Address, ResourceObservation>,
    publications: BTreeSet<Address>,
}

impl Obsolete {
    pub(super) fn of(planning: &Planning<'_>) -> Self {
        let published = planning.state.published().filter(|(_, publication)| publication.is_routed());
        let withdrawn = published.map(|(workload, _)| claimed(&workload)).filter(|owner| !(planning.routes.contains_key(owner) || planning.is_kept(owner)));
        let is_closing = planning.public_ingress().is_none();
        let answered = planning.state.answered_directly().filter(|_| is_closing);
        let hostnames = dns::former(planning.placement.routes.iter(), planning.state).into_iter().chain(answered).cloned().collect::<BTreeSet<Hostname>>();
        let entrances = planning.leaving();
        let staying = planning.entrances.iter().map(Id::name).filter(|entrance| !hostnames.is_empty() && !entrances.contains(*entrance));
        let closing = staying.map(|entrance| (StepKind::ProxyRelease(entrance).into(), (Interruption::None, DataEffect::None), Observed::Entrance { hostnames: hostnames.clone() }));
        let unclaimed = planning.hosts().map(|name| (name, planning.unclaimed(name))).filter(|(_, containers)| !containers.is_empty());
        let removing = unclaimed.map(|(name, containers)| {
            let data = if containers.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
            (StepKind::MachineRelease(name).into(), (Interruption::Service, data), Observed::Undeclared(containers))
        });
        let observations =
            removing.chain(closing).map(|(address, effects, observed)| (address, ResourceObservation { effects: Some(effects), observed: Some(observed), ..ObservedState::Current.into() })).collect();
        Self { entrances, observations, publications: withdrawn.filter(|_| planning.is_complete()).collect() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'plan> Planning<'plan> {
    pub(crate) fn changed_rules(&self, machine: &Name, policy: &Policy) -> BTreeSet<Address> {
        let settings = self.inventory.host(machine).and_then(|facts| facts.settings.as_ref());
        let mut changed = settings.map_or_default(|settings| settings.changed_rules(self.state, &self.project, machine));
        let runtime = Address::from(StepKind::Runtime(machine));
        changed.retain(|address| self.is_complete() || *address == runtime && *policy != Policy::NONE);
        changed
    }

    pub(crate) fn leaves_mesh(&self, mesh: Uuid, machine: &Name) -> bool { !(self.inventory.mesh.as_ref().is_some_and(|declared| declared.id == mesh) && self.find::<Machine>(machine).is_some()) }

    pub(super) fn is_loading(&self, owner: &Address) -> bool { self.inventory.copies.contains_key(owner) || self.state.awaited.contains(owner) }

    pub(super) fn infrastructure(&self) -> Result<Vec<Desired<Infrastructure>>, DeploymentError> {
        let zones = dns::declared(self.environment).into_iter().filter_map(|(address, (zone, origin))| {
            let first = match origin {
                Origin::Adopt { .. } => Action::Adopt,
                Origin::Create | Origin::Existing(_) if self.state.is_vacant(&address) => return None,
                Origin::Create | Origin::Existing(_) => Action::Read,
            };
            Some(Desired::supplied(address, first, zone.clone().into()))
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

    pub(super) fn clusters(&self) -> Vec<Desired<Infrastructure>> {
        let clusters = self.environment.clusters.iter().map(|cluster| {
            let address = Address::from(&cluster.id);
            let members = cluster.members().map(|member| Address::from(StepKind::Runtime(member.name()))).filter(|runtime| self.prepares(runtime));
            let is_installed = self.state.outputs::<Cluster>(&address).is_some();
            let work = Cluster::new(cluster, &self.placement.reserved, self.environment.backup.as_ref());
            let management = Management::Placed(if cluster.k3s().is_none() && cluster.namespace.is_some() { Action::Read } else { Action::Create });
            let change = Desired { management, ..Desired::<Infrastructure>::recorded(address, work.into()) };
            if is_installed { change.following(members) } else { change.needing(members) }
        });
        clusters.collect()
    }

    pub(super) fn meshes(&self) -> Vec<Desired<Infrastructure>> {
        let mesh = self.inventory.mesh.as_ref();
        let requests = || {
            let members = mesh.into_iter().flat_map(|mesh| mesh.members.iter().filter_map(move |machine| Some((mesh.id, machine.name(), mesh.request(machine)?))));
            members.filter(|(_, machine, _)| !self.state.target(*machine).is_down())
        };
        let joining = requests().map(|(id, machine, request)| Desired::placed(StepKind::Membership(machine, &id).into(), request.into()));
        let connected = mesh.map(|mesh| Desired::placed(StepKind::Mesh(&mesh.id).into(), mesh.configuration.clone().into()));
        let declared = joining.chain(connected);
        if !self.is_complete() {
            return declared.collect();
        }
        let memberships = self.state.membership_requests().unique_by(|&(machine, id, _)| (machine, id)).filter(|&(machine, id, _)| self.leaves_mesh(id, machine));
        let memberships = memberships.map(|(machine, id, request)| Desired { work: request.clone().into(), ..Desired::<Infrastructure>::withdrawn(StepKind::Membership(machine, &id).into()) });
        let left = self.state.connected_meshes().filter(|(id, _)| mesh.is_none_or(|declared| declared.id != *id));
        let left = left.map(|(id, configuration)| Desired { work: configuration.clone().into(), ..Desired::<Infrastructure>::withdrawn(StepKind::Mesh(&id).into()) });
        let has_former = |(id, machine, request): (_, &Name, MembershipRequest)| {
            let joined = self.state.mesh(id).member(machine);
            joined.is_some_and(|joined| request.addresses(&joined.membership).len() < joined.membership.addresses.len().get())
        };
        let is_heard = |mesh: Uuid, range| self.state.mesh(mesh).behind(range).next().is_none();
        let narrowing = mesh.filter(|mesh| requests().any(has_former) && is_heard(mesh.id, mesh.range())).map(|mesh| Desired::step(StepKind::MeshRelease(&mesh.id).into(), Action::Check));
        declared.chain(memberships).chain(left).chain(narrowing).collect()
    }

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

    pub(super) fn workloads(&self) -> Vec<Desired<Infrastructure>> {
        let resources = &self.placement.resources;
        let workloads = Workloads { dependencies: &self.placement.dependencies, works: &self.works, services: &self.state.services };
        let restores = self.review.is_recovery();
        let includes = |address: &Address| self.includes(address);
        let installs = |address: &Address| match StepKind::of(address) {
            Some(StepKind::Duty(machine, duty)) => matches!(HostDuty::try_from(duty), Ok(HostDuty::Monitor | HostDuty::Supervisor)) || self.serves(&self.placement, machine),
            Some(StepKind::Container(_) | StepKind::Daemon(_)) => includes(address),
            _ => !restores && includes(address),
        };
        let hosted = self.hosts().flat_map(|name| {
            let here = self.placement.servers_on(name).collect::<Vec<_>>();
            let left = self.inventory.leaving.iter().filter(|(address, on)| *on == name && self.leaves(address));
            let left = left.map(|(address, _)| Desired::withdrawn(address.clone()).within(&StepKind::Daemons(name).into()));
            let restored = here.iter().filter(|_| restores).flat_map(|instance| {
                let sources = instance.shares.iter().flat_map(Share::sources).unique();
                sources.map(|owner| Desired::step(owner.clone(), Action::Keep).needing([instance.address()])).collect_vec()
            });
            workloads.installed(name, &here, &installs).into_iter().chain(restored).chain(left).collect_vec()
        });
        let managed = resources.instances.iter().filter(|instance| !matches!(instance.hosting, Hosting::Machines { .. })).flat_map(|instance| {
            let (address, runtime) = (instance.address(), instance.address().child(Segment::Runtime));
            let is_open = self.includes(&address) || self.state.work(&runtime).is_none();
            let server = match self.inventory.managed.get(instance.name()).filter(|_| is_open) {
                Some(managed) => {
                    let users = managed.configuration.machines(self.environment).filter(|machine| self.state.target(*machine).retains_work());
                    let first = acquisition_action(&managed.configuration.origin);
                    Desired::supplied(runtime, first, managed.configuration.clone().into()).needing(users.map(|machine| Address::from(&machine.id)))
                }
                None => Desired::step(runtime, Action::Check),
            };
            workloads.shares(instance, &[], &includes).into_iter().chain([server])
        });
        let replicated = resources.instances.iter().filter(|instance| self.state.is_replicated(instance)).flat_map(|instance| self.members(instance));
        let creating = self.created_databases();
        let refused = ExternalRequest::declared(self.values().view).flat_map(|bound| bound.refused_tasks().map(|(task, _)| task).collect_vec()).collect::<BTreeSet<_>>();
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
            let volume = &*self.state.volumes.in_place(volume);
            let machines = volume.on.machines().map(Id::name);
            let clusters = volume.on.clusters().map(Address::from).collect_vec();
            let runtimes = machines.clone().map(|on| Address::from(StepKind::Runtime(on))).filter(|runtime| self.prepares(runtime));
            let runtimes = runtimes.chain(clusters.iter().cloned()).collect_vec();
            (!runtimes.is_empty()).then(|| match volume.shared_filesystem() {
                _ if restores => vec![Desired::step(Address::from(&volume.id), Action::Keep).needing(runtimes)],
                Some(filesystem) => {
                    let mounts = machines.map(|on| StepKind::Mount(filesystem.name(), on).into());
                    let whole = volumes::change(volume).needing(clusters).needing([Address::from(filesystem)]).following(mounts);
                    volumes::shared::changes(volume, filesystem).into_iter().chain([whole]).collect()
                }
                None => vec![volumes::change(volume).needing(runtimes)],
            })
        });
        let is_reached = |on: &Name| self.find::<Machine>(on).is_some() && self.state.target(on).retains_work() && !self.inventory.is_silent(on);
        let mounted = self.state.occupied().filter(|address| matches!(StepKind::of(address), Some(StepKind::VolumeMount(_, on)) if !restores && is_reached(on)));
        let withdrawn = mounted.map(|address| Desired::withdrawn(address.clone()));
        let fetched = self.fetched(&self.placement).filter(|app| !self.waiting.contains_key(&Address::from(&app.id)));
        let fetched = fetched.map(|app| Desired::step(StepKind::Artifacts(app.id.name()).into(), Action::Check));
        hosted.chain(replicated).chain(managed).chain(deployed).chain(fetched).chain(withdrawn).chain(volumes.flatten()).chain(self.copying()).collect()
    }

    pub(super) fn copying(&self) -> Option<Desired<Infrastructure>> {
        let shares = self.placement.resources.instances.iter().flat_map(|instance| &instance.shares);
        let resources = shares.map(|share| &share.owner).filter(|owner| self.is_loading(owner)).cloned().collect::<BTreeSet<_>>();
        let original = self.review.original;
        let copying = Copying { environment: original.map(|original| original.environment.clone().into()), schedules: original.is_some_and(|original| original.schedules), resources };
        (!copying.resources.is_empty()).then(|| Desired { work: copying.into(), ..Desired::<Infrastructure>::step(StepKind::DataCopy.into(), Action::Run) })
    }

    pub(super) fn traffic(&self, obsolete: &Obsolete) -> Vec<Desired<Infrastructure>> {
        let owners = self.routes.iter().filter(|(owner, _)| self.includes(owner)).collect::<BTreeMap<_, _>>();
        let returns = self.review.machine().is_some_and(|cut| self.entrances.contains(cut.machine) && self.state.entrance(cut.machine).is_some());
        let opens = !owners.is_empty() || returns;
        let proxied = owners.values().copied().flatten().filter(|route| route.route.tunnel().is_some());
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
        let announced = Addressed::published(self.routes.values().flatten().copied()).filter_map(|route| Some((claimed(route.route.target.declared()?), route)));
        let announced = announced.filter(|(owner, _)| self.includes(owner)).map(|(owner, route)| {
            let zone = route.zone.id();
            let connector = route.route.tunnel().map(|_| StepKind::Connector(zone.domain()).into());
            let work = Announcement::new(route, self.environment.ingress.as_ref());
            Desired::recorded(StepKind::Route(&route.hostname).into(), work.into()).needing(connector).needing([zone.into(), owner.child(Segment::Ingress)])
        });
        let proxies = self.environment.ingress.iter().filter(|_| opens).flat_map(|ingress| self.opening().into_iter().map(move |entrance| (entrance, Proxy::new(ingress, entrance))));
        let proxies = proxies.map(|(entrance, proxy)| Desired::placed(StepKind::Proxy(entrance.name()).into(), proxy.into()));
        tunnels.chain(proxies).chain(published).chain(withdrawn).chain(announced).collect()
    }

    pub(super) fn releases(&self, obsolete: &Obsolete) -> Vec<Desired<Infrastructure>> {
        let deployed = self.deployed().map(|app| app.id.name()).map(|app| {
            let work = self.contents.get(app).cloned().map_or_default(Work::Release);
            Desired::recorded(StepKind::Release(app).into(), work)
        });
        let images = self.hosts().map(|name| Desired::step(StepKind::MachineArtifacts(name).into(), Action::Check));
        let networks = self.provided_networks().filter(|network| network.origin == Origin::Create);
        let networks = networks.map(|network| Desired::step(StepKind::FirewallRelease(network.id.name()).into(), Action::Check));
        if !self.is_complete() {
            let unread = self.inventory.unresolved().filter_map(|cause| cause.part()).collect::<BTreeSet<_>>();
            return deployed.chain(images).chain(networks.filter(|step| unread.contains(&step.address))).collect();
        }
        let removed = self.undeclared().into_iter().map(|app| Desired::withdrawn(StepKind::Release(&app).into()));
        let has_logins = |instance: &&Instance<Hosting>| instance.hosting.engine().is_none_or(|engine| !matches!(engine, ServiceEngine::Traefik | ServiceEngine::Zitadel));
        let shared = self.placement.resources.instances.iter().filter(has_logins).map(|instance| {
            let is_obsolete = !unclaimed(instance, self.state).is_empty() || self.state.services.is_passing(instance);
            Desired::step(instance.address().child(Segment::Release), if is_obsolete { Action::Remove } else { Action::Check })
        });
        let backends = self.state.backends();
        let serving = backends.keys().filter_map(ComputeTarget::try_as_machine_ref).map(Id::name).collect::<BTreeSet<_>>();
        let mut owners = self.routes.keys().filter(|owner| self.includes(owner)).chain(&obsolete.publications);
        let routes_container = owners.any(|owner| owner.kind() == Kind::Container);
        let hosts = self.hosts().filter(|name| routes_container || serving.contains(name)).map(|name| Desired::step(StepKind::MachineRelease(name).into(), Action::Check));
        let leaving = obsolete.entrances.iter().map(|name| StepKind::ProxyRelease(name).into()).chain(obsolete.observations.keys().cloned());
        let leaving = leaving.map(|address| Desired::step(address, Action::Remove));
        deployed.chain(images).chain(removed).chain(shared).chain(hosts).chain(networks).chain(leaving).collect()
    }

    fn preparation(&self, host: &Machine) -> Desired<Infrastructure> {
        let name = host.id.name();
        let address = Address::from(StepKind::Runtime(name));
        let (reached, is_silent) = (self.inventory.host(name), self.inventory.is_silent(name));
        let (action, engine) = match reached.map(|reached| &reached.docker) {
            Some(hosts::Runtime::Answering(docker)) => {
                let registries = docker.missing_registries.0.as_ref().ok().cloned().unwrap_or_default();
                (if registries.is_empty() { Action::Check } else { Action::Update }, Engine::Running { id: docker.id.clone(), registries })
            }
            Some(hosts::Runtime::Unread { .. } | hosts::Runtime::Unused) => (Action::Check, Engine::Running { id: None, registries: BTreeSet::new() }),
            None if is_silent => (Action::Check, Engine::Unread),
            Some(hosts::Runtime::Absent { .. }) | None => (Action::Create, Engine::Missing { release: RELEASE.to_string() }),
        };
        let declared = &host.upkeep;
        let has_profile = reached.and_then(|facts| facts.settings.as_ref()?.profile.as_ref()).is_some() || self.state.has_profile(name);
        let is_managed = !declared.is_empty() || has_profile || self.environment.maintenance.is_some();
        let upkeep = is_managed.then(|| HostUpkeep { declared: declared.clone(), maintenance: self.environment.maintenance.clone() });
        let policy = reached.map_or(Policy::NONE, |reached| self.connectivity.host_policy(host, reached));
        let is_ruled = self.state.holds(&address, name, if self.is_complete() { Change::Set } else { Change::Open }, &policy);
        let is_lost = !self.changed_rules(name, &policy).is_empty();
        let former = self.state.work_of::<Runtime>(&address);
        let is_redeclared = former.and_then(|runtime| runtime.upkeep.as_ref()) != upkeep.as_ref();
        let prepared = self.state.record(&address).filter(|record| record.open().is_none()).and_then(|record| record.outputs_of::<Runtime>()?.as_deref());
        let is_unchanged = prepared.is_some() && prepared == reached.and_then(|reached| reached.engine_id());
        let is_changing = action == Action::Check && !is_silent && (!is_ruled || is_lost || is_redeclared);
        let is_known = action == Action::Check && !is_changing && !self.is_whole() && self.is_known(name) && is_unchanged;
        let action = if is_changing { Action::Update } else { action };
        let drifted = self.inventory.observations.get(&address).filter(|_| is_lost).map(|seen| seen.fields.iter().filter(|field| field.is_drifted()).map(|field| field.name.clone()).collect());
        let redeclared = (former.is_some() && is_redeclared).then(|| BTreeSet::from(["upkeep".to_owned()]));
        let step = Desired::<Infrastructure> { work: Runtime { engine, upkeep }.into(), recorded: !is_known, ..Desired::<Infrastructure>::step(address, action) };
        let reason = drifted.map(Reason::Drifted).or_else(|| redeclared.map(Reason::Declared)).filter(|_| action == Action::Update);
        Desired { management: reason.map_or(step.management, |reason| Management::Performed(action, reason)), ..step }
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
                let is_current = |purpose: &Purpose| matches!(purpose, Purpose::Release { contents: held, .. } if *held == contents.identity);
                let is_finished = self.state.last_runs.get(&task).is_some_and(|last| last.has_succeeded() && is_current(&last.purpose));
                let mut shares = data_shares(&self.placement.dependencies, &self.placement.resources.instances, &task).into_iter();
                !is_finished || shares.any(|(_, share)| creating.contains(&share.owner) || self.state.work(&share.owner).is_none())
            }),
        }
    }

    fn opening(&self) -> Vec<&'plan Id<{ Kind::Machine }>> {
        let is_opened = self.review.machine().is_none_or(|cut| cut.opens_entrance);
        let serving = self.environment.machines.iter().filter(|machine| is_opened && self.entrances.contains(&machine.id) && self.state.target(*machine).retains_work()).map(|machine| &machine.id);
        let (recorded, others): (Vec<_>, Vec<_>) = serving.partition(|entrance| self.state.entrance(entrance).is_some());
        if self.is_whole() || recorded.is_empty() { [recorded, others].concat() } else { recorded }
    }
}
