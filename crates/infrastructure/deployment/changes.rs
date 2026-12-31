use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::declaration::{Listed, Lookup};
use zirbana::machine::assets::Asset;
use zirbana::network::{INTERNET, Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Route;
use zirbana::values::View;
use zirbana::{environment::Environment, hosting::ServiceKind, names::Name};
use zirbana_placement::catalog::interface;
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::resources::Run;
use zirbana_placement::services::{Instance, Share, ShareKind};
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{Action, Change, Conflict, DataEffect, Graph, Interruption, Reason};
use zirbana_provisioning::record::{Record, Request};

use self::observation::ResourceObservation;
use crate::DeploymentError;
use crate::services::postgres::queues::exchange::uses_messaging;
use crate::state::release::without_apps;
use crate::state::work::databases::MoveStage;
use crate::state::work::observed::QueueMove;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Snapshot, is_released, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod comparison;
mod effects;
pub(crate) mod execution;
pub(crate) mod objects;
pub(crate) mod observation;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [RECONCILIATION]

pub(crate) struct Reconciliation<'run> {
    pub state: &'run Snapshot,
    pub observations: &'run BTreeMap<Address, ResourceObservation> = const { &BTreeMap::new() },
    pub protections: Protections,
    pub refusals: Refusals = Refusals(BTreeMap::new()),
    pub order: &'run dyn Fn(&Desired<Infrastructure>, &BTreeMap<Address, Desired<Infrastructure>>) -> Desired<Infrastructure> = &|stated, _| stated.clone(),
    pub stays: &'run dyn Fn(&Address) -> bool = &|_| false,
}

impl Reconciliation<'_> {
    pub(crate) fn graph(
        &self,
        stated: impl IntoIterator<Item = Desired<Infrastructure>>,
        describe: impl Fn(Change<Infrastructure>) -> Change<Infrastructure>,
    ) -> Result<Graph<Infrastructure>, DeploymentError> {
        let moving = self.state.moving_queues().map(|(queue, work)| Desired::placed(queue.clone(), work.clone()));
        let stated = moving.chain(stated).map(|stated| (stated.address.clone(), stated)).collect::<BTreeMap<_, _>>();
        let is_stated = |above: &Address| stated.keys().any(|address| above.contains(address));
        let regions = self.refusals.keys().filter_map(|subject| Some((subject, subject.ancestors().find(is_stated)?))).collect::<BTreeMap<_, _>>();
        let refused = self.refusals.observations().collect::<BTreeMap<_, _>>();
        let observation = |address: &Address| refused.get(address).or_else(|| self.observations.get(address));
        let withheld = refused.keys().map(|&subject| (subject.clone(), Desired::step(subject.clone(), Action::Run)));
        let desired = withheld.chain(stated).collect::<BTreeMap<_, _>>();
        let decided = desired.values().map(|stated| {
            let (address, observation) = (&stated.address, observation(&stated.address));
            let moving = observation.and_then(|observation| observation.observed.as_ref()?.try_as_queue_ref());
            let participants = moving.into_iter().flat_map(QueueMove::participants).map(|database| self.state.services.address(&database.instance));
            let ordered = (self.order)(stated, &desired).following(participants);
            let ordered = if refused.contains_key(address) { Desired { recorded: false, management: Management::Performed(Action::Run, Reason::Requested), ..ordered } } else { ordered };
            let is_independent = |on: &Address| on != address && desired.contains_key(on) && !regions.get(address).is_some_and(|region| region.contains(on));
            let refusing = regions.iter().filter(|(_, region)| region.contains(address)).map(|(&subject, _)| subject);
            let needs = ordered.needs.iter().chain(refusing).filter(|on| is_independent(on)).cloned().collect::<BTreeSet<_>>();
            let after = ordered.after.iter().filter(|on| is_independent(on) && !needs.contains(*on)).cloned().collect();
            let machine = address.root().try_as_machine_ref().filter(|_| matches!(ordered.management, Management::Performed(..)));
            let ordered = Desired { needs, after, protected: self.protections.covers(address), scope: machine.map(|machine| StepKind::Machine(machine).into()), ..ordered };
            let change = ordered.change(self.state.record(address), observation.map(|observation| &observation.state));
            let reason = match change.reason {
                Reason::Drifted(fields) if moving.is_some() => Reason::Declared(fields),
                reason => reason,
            };
            (address, Change { observed: observation.and_then(ResourceObservation::reviewed), reason, ..change })
        });
        let decided = decided.collect::<BTreeMap<_, _>>();
        let changes = decided.iter().map(|(&address, change)| {
            let is_compared = desired.get(address).is_some_and(|desired| matches!(desired.management, Management::Supplied(_) | Management::Placed(_)));
            let inputs = change.dependencies.keys().filter(|on| takes_object(address, on) && decided.get(on).is_some_and(supplies)).cloned().collect();
            let change = Change { inputs, ..change.clone() };
            let change = if is_compared && !refused.contains_key(address) { self.settled(&decided, change) } else { change };
            let effects = Work::effects(&change, self.state.work(address), observation(address));
            let (interruption, data) = effects.unwrap_or((Interruption::None, DataEffect::None));
            describe(Change { observed: change.observed.filter(|_| change.action.is_change()), interruption, data, cost: effects.is_none().then(Vec::new), ..change })
        });
        let is_apart = |address: &Address| match StepKind::of(address) {
            Some(StepKind::Firewall(_) | StepKind::Runtime(_)) => true,
            Some(StepKind::Route(_)) => !decided.contains_key(address),
            Some(StepKind::Process(app, _)) => !decided.contains_key(address) && decided.get(&Address::from(StepKind::Release(app))).is_some_and(|release| release.action.is_change()),
            _ => false,
        };
        Ok(Graph::new(changes, self.state.records.iter().filter(|(address, _)| !is_apart(address)))?)
    }

    fn settled(&self, decided: &BTreeMap<&Address, Change<Infrastructure>>, change: Change<Infrastructure>) -> Change<Infrastructure> {
        let (record, stays) = (self.state.record(&change.address), (self.stays)(&change.address));
        let is_made = |request: &Request<Infrastructure>| request.outputs().is_some_and(|outputs| !supplies(&change) || outputs.values.object().is_some());
        let stands = record.and_then(|record| record.current.as_ref()).map(|request| is_made(request) && self.has_edges_of(request, &change));
        let renewal = self.renewal(decided, &change).filter(|_| !stays).map(|by| Reason::Required(by.address.to_string()));
        match (change.action, renewal.or_else(|| (stands == Some(false)).then_some(Reason::Standing))) {
            (Action::Check | Action::Keep, Some(reason)) => Change { action: Action::Update, reason, recorded: true, basis: record.and_then(Record::basis), ..change },
            (Action::Update, _) if change.recorded && stays && stands == Some(true) => Change { action: Action::Keep, reason: Reason::Standing, ..change },
            _ => change,
        }
    }

    fn has_edges_of(&self, request: &Request<Infrastructure>, change: &Change<Infrastructure>) -> bool {
        let is_there = |needed: &&Address| match needed.segments() {
            [Segment::Machine(on), ..] | [Segment::Instance(_) | Segment::SharedFilesystem(_) | Segment::Volume(_), Segment::Machine(on), ..] => !self.state.target(on).has_missed(request.at),
            _ => true,
        };
        request.references == change.references && request.dependencies.iter().filter(is_there).eq(change.needs().into_iter().filter(is_there))
    }

    fn renewal<'decided>(&self, decided: &'decided BTreeMap<&Address, Change<Infrastructure>>, change: &Change<Infrastructure>) -> Option<&'decided Change<Infrastructure>> {
        let address = &change.address;
        let mut changes = decided.values();
        let is_restarted = |change: &Change<Infrastructure>| matches!(change.address.kind(), Kind::Container | Kind::Process | Kind::Runtime) && self.state.work(&change.address).is_some();
        let is_created = |change: &&Change<Infrastructure>| change.action == Action::Create && change.address.kind() != Kind::Artifacts && !is_restarted(change);
        let created = |of: &Change<Infrastructure>| of.dependencies.keys().filter_map(|on| decided.get(on)).find(is_created);
        let is_unread = || self.observations.get(address).is_some_and(|observation| matches!(observation.state, ObservedState::Unread(_)));
        match StepKind::of(address)? {
            StepKind::Release(_) => changes.find(|part| part.part_of.as_ref() == Some(address) && (part.action.is_change() || self.renewal(decided, part).is_some())),
            StepKind::Process(..) => created(change),
            StepKind::Publication(owner) => {
                let mut own = change.dependencies.keys().filter(|needed| needed.root() == owner).filter_map(|on| decided.get(on));
                own.find(|needed| needed.action.is_change() || created(needed).is_some())
            }
            StepKind::Share(_) | StepKind::Duty(..) if matches!(address.kind(), Kind::Database | Kind::Daemon) && is_unread() => {
                let used = &decided.get(change.part_of.as_ref()?)?.dependencies;
                changes.find(|other| other.action.is_change() && iter::once(&other.address).chain(&other.part_of).any(|part| used.contains_key(part)))
            }
            StepKind::Proxy(_) | StepKind::SharedFilesystem(_) | StepKind::Mount(..) => {
                let mut certificates = change.dependencies.keys().chain(&change.after).filter(|earlier| earlier.kind() == Kind::Certificate).filter_map(|on| decided.get(on));
                certificates.find(|certificate| certificate.action.is_change())
            }
            StepKind::RouteTable(..) if !matches!(&change.work, Work::Network(part) if part.is_empty_table()) => {
                let is_new = |member: &&Change<Infrastructure>| supplies(member) && self.state.record(&member.address).and_then(Record::outputs).is_none();
                change.after.iter().filter_map(|on| decided.get(on)).find(is_new)
            }
            _ => None,
        }
    }
}

// --- [REFUSALS]

#[derive(Debug, Default, derive_more::Deref, derive_more::IntoIterator)]
pub(crate) struct Refusals(pub BTreeMap<Address, DeploymentError>);

impl FromIterator<(Address, DeploymentError)> for Refusals {
    fn from_iter<Refused: IntoIterator<Item = (Address, DeploymentError)>>(refused: Refused) -> Self {
        Self(refused.into_iter().into_grouping_map().reduce(|held, _, next| held.beside(next)).into_iter().collect())
    }
}

impl Refusals {
    pub(crate) fn observations(&self) -> impl Iterator<Item = (&Address, ResourceObservation)> {
        self.iter().map(|(address, refusal)| (address, ResourceObservation::unread(refusal.reason_at(address).to_string())))
    }
}

// --- [PROTECTIONS]

pub(crate) struct Protections(BTreeMap<Address, bool>);

impl From<&View<'_>> for Protections {
    fn from(view: &View<'_>) -> Self {
        let declared = view.declarations().into_iter().map(|declaration| (declaration.address.clone(), declaration.options.protect));
        Self(declared.into_grouping_map().max().into_iter().collect())
    }
}

impl Protections {
    pub(crate) fn protected(&self) -> impl Iterator<Item = &Address> { self.0.iter().filter(|(_, is_protected)| **is_protected).map(|(address, _)| address) }

    pub(crate) fn covers(&self, address: &Address) -> bool { self.protected().any(|protected| protected.contains(address)) }

    pub(crate) fn of(&self, address: &Address) -> Option<bool> {
        let is_declared_apart = |held: &Address| {
            held.segments().len() == 1
                || matches!(held.kind(), Kind::Database | Kind::Cache | Kind::Kv | Kind::Bucket | Kind::Queue | Kind::Stream | Kind::Identity | Kind::Subnet | Kind::Gateway | Kind::Tunnel)
        };
        if self.covers(address) { Some(true) } else { self.0.get(&address.ancestors().find(is_declared_apart)?).copied() }
    }
}

// --- [WORKLOADS]

#[derive(Clone, Copy)]
pub(crate) struct Workloads<'run> {
    pub dependencies: &'run Dependencies,
    pub works: &'run BTreeMap<Address, Work>,
    pub services: &'run record::Record,
}

impl Workloads<'_> {
    pub(crate) fn installed<P>(self, on: &Name, instances: &[&Instance<P>], includes: &impl Fn(&Address) -> bool) -> Vec<Desired<Infrastructure>> {
        let [machine, runtime, services, daemons] = [StepKind::Machine(on), StepKind::Runtime(on), StepKind::Services(on), StepKind::Daemons(on)].map(Address::from);
        let is_here = |address: &Address, work: &Work| address.on_machine().0.or_else(|| work.machines().next().map(Id::name)).is_none_or(|machine| machine == on);
        let programs = self.works.iter().filter(|(address, work)| is_here(address, work) && includes(address)).filter_map(|(address, _)| match StepKind::of(address)? {
            StepKind::Container(_) => Some(self.program(address.clone()).within(&services)),
            StepKind::Daemon(_) | StepKind::Duty(..) => Some(self.program(address.clone()).within(&daemons)),
            _ => None,
        });
        let programs = programs.collect_vec();
        let servers = instances.iter().flat_map(|instance| {
            let (address, part) = (instance.address(), instance.address().child(Segment::Runtime));
            let server = if includes(&address) {
                self.change(part).within(&services).needing(instance.volume.as_ref().map(Address::from))
            } else {
                Desired::step(part, Action::Check).needing([runtime.clone()])
            };
            self.shares(instance, instances, includes).into_iter().chain([server])
        });
        let installed = servers.chain(programs).collect_vec();
        let stored = installed.iter().filter(|part| part.part_of.as_ref() == Some(&services)).flat_map(|part| &part.needs).filter(|need| need.kind() == Kind::Volume);
        let services = Desired::step(services.clone(), Action::Check).needing([runtime]).following(stored.cloned());
        [services, Desired::step(daemons, Action::Check).needing([machine])].into_iter().chain(installed).collect()
    }

    pub(crate) fn shares<P>(self, instance: &Instance<P>, beside: &[&Instance<P>], includes: &impl Fn(&Address) -> bool) -> Vec<Desired<Infrastructure>> {
        let (address, is_proxied) = (instance.address(), interface(instance.category).is_proxied);
        let messages = uses_messaging(instance, self.services);
        let is_needed = |other: &&&Instance<P>| is_proxied && other.category == ServiceKind::ReverseProxy || messages && uses_messaging(other, self.services);
        let used = beside.iter().filter(is_needed).map(|used| used.address()).chain([address.clone()]).map(|used| used.child(Segment::Runtime));
        let shares = instance.shares.iter().filter(|share| includes(&share.owner)).flat_map(|share| {
            let stored = share.sources().filter(|source| **source != share.owner).map(|source| self.change(source.clone()).needing([share.owner.clone()]));
            stored.chain([self.share(instance.name(), share).within(&address)])
        });
        shares.chain([Desired::step(address.clone(), Action::Check).needing(used)]).collect()
    }

    pub(crate) fn processes<On>(self, app: &App, runs: &[Run<On>], is_due: impl Fn(&Run<On>) -> bool) -> impl Iterator<Item = Desired<Infrastructure>> {
        runs.iter().filter(move |run| run.process.app == app.id).map(move |run| {
            let program = self.program((&run.process).into());
            let (action, reason) = match run.trigger {
                Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => return program,
                Trigger::Release | Trigger::Seed(_) if is_due(run) => (Action::Run, Reason::Required(Address::from(&app.id).to_string())),
                Trigger::Release | Trigger::Seed(_) => (Action::Check, Reason::Standing),
            };
            Desired { management: Management::Performed(action, reason), recorded: true, conflict: Conflict::Supersede, ..program }
        })
    }

    pub(crate) fn change(self, address: Address) -> Desired<Infrastructure> {
        let work = self.works.get(&address).cloned().unwrap_or_default();
        Desired::placed(address, work)
    }

    fn share(self, server: &Name, Share { owner, origin, kind, native_name: login, .. }: &Share) -> Desired<Infrastructure> {
        let desired = self.change(owner.clone());
        let renewal = match (origin, kind) {
            (Origin::Adopt { .. }, ShareKind::Database { .. }) => "a new password, so clients that hold the present one can no longer connect",
            (Origin::Adopt { .. }, ShareKind::Bucket(_)) => "a new access key and ends all others, so clients that hold one can no longer connect",
            (Origin::Adopt { .. }, ShareKind::Prefix | ShareKind::Identity(_)) | (Origin::Create | Origin::Existing(_), _) => return desired,
        };
        let is_known = self.services.instances.get(server).is_some_and(|instance| instance.logins.contains_key(login));
        let adopted = Reason::Adopted(format!("gives login `{login}` {renewal}"));
        let management = if is_known { Management::Placed(Action::Adopt) } else { Management::Performed(Action::Adopt, adopted) };
        Desired { management, recorded: !is_known, ..desired }
    }

    fn program(self, address: Address) -> Desired<Infrastructure> {
        let awaited = self.dependencies.awaited(&address).map(|producer| match StepKind::of(producer) {
            Some(StepKind::Machine(machine)) => StepKind::Runtime(machine).into(),
            _ => producer.clone(),
        });
        let (awaited, references) = (awaited.collect_vec(), self.dependencies.references(&address).cloned().collect());
        Desired { references, ..self.change(address) }.needing(awaited)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

pub(crate) fn writes(graph: &Graph<Infrastructure>) -> impl Iterator<Item = &Change<Infrastructure>> {
    graph.iter().filter(|change| change.action.is_change() || change.action == Action::Check && (change.recorded || is_released(&change.address)))
}

// --- [OBJECTS]

fn supplies(change: &Change<Infrastructure>) -> bool { change.action != Action::Remove && change.work.has_object() }

fn takes_object(address: &Address, from: &Address) -> bool {
    use StepKind::{Asset, Attachment, AttachmentRelease, Connector, Filesystem, Forwarding, Machine, Membership, Mesh, MountTarget, RouteTable, Runtime, Server, ServerRuntime, SharedFilesystem};
    matches!(
        (StepKind::of(address), from.kind()),
        (Some(Asset(Segment::Disk(_) | Segment::Snapshot(_)) | Attachment(_) | Filesystem(_)), _)
            | (Some(Machine(_)), Kind::Network | Kind::Subnet)
            | (Some(SharedFilesystem(_)), Kind::Network)
            | (Some(MountTarget(..)), Kind::SharedFilesystem | Kind::Subnet | Kind::Ingress)
            | (Some(Runtime(_) | ServerRuntime(_) | Forwarding(_) | RouteTable(..) | Mesh(_) | Membership(..)), Kind::Machine)
            | (Some(Connector(_)), Kind::Tunnel)
            | (Some(Server(_)), Kind::Runtime)
            | (Some(AttachmentRelease(Segment::Disk(_))), Kind::Disk | Kind::Machine)
    )
}

// --- [RETENTION]

impl Snapshot {
    pub(crate) fn moving_queues(&self) -> impl Iterator<Item = (&Address, &Work)> {
        self.records.iter().filter(|(_, record)| record.stage::<MoveStage>().is_some()).filter_map(|(queue, record)| Some((queue, &record.open()?.work)))
    }

    pub(crate) fn declaration(&self, current: &Environment) -> Environment {
        let unrecorded = Environment { id: current.id.clone(), .. };
        let prior = self.declared.as_deref().unwrap_or(&unrecorded);
        let live = |address: &Address| !self.is_vacant(address);
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<BTreeSet<_>>();
        let stated = current.assets().map(Asset::address).collect::<BTreeSet<_>>();
        let left = prior.assets().filter(|asset| !stated.contains(&asset.address()) && (live(&asset.address()) || sources.contains(&asset.address())));
        let used = left.filter_map(Asset::machine).chain(self.hosts.keys()).map(Address::from).chain(sources.iter().cloned()).collect::<BTreeSet<_>>();
        let is_needed = |address: &Address| live(address) || used.contains(address);
        let continued = current.networks.iter().map(|network| {
            let segment = |cidr| Address::from(&network.id).child(Segment::Subnet(cidr));
            let earlier = prior.networks.iter().filter(|before| before.id == network.id).flat_map(|before| &before.subnets).collect::<Vec<_>>();
            let kept = network.subnets.iter().map(|subnet| {
                let is_free = subnet.routes.iter().all(|route| route.to != INTERNET[0]) && live(&segment(subnet.cidr).child(Segment::Gateway));
                let gateway = earlier.iter().find(|before| is_free && before.cidr == subnet.cidr).and_then(|before| before.nat.clone());
                Subnet { nat: subnet.nat.clone().or(gateway), ..subnet.clone() }
            });
            let left = earlier.iter().filter(|before| live(&segment(before.cidr)) && network.subnets.iter().all(|subnet| subnet.cidr != before.cidr));
            let left = left.map(|before| Subnet { machines: BTreeSet::new(), routes: Vec::new(), ..Subnet::clone(before) });
            Vpc { subnets: kept.chain(left).collect(), ..network.clone() }
        });
        let networks = continued.collect::<Vec<_>>();
        let is_published = self.occupied().any(|address| matches!(StepKind::of(address), Some(StepKind::Route(_) | StepKind::Tunnel(_))));
        let routes = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        let left = prior.routes.iter().filter(|route| is_published && routes.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge)));
        Environment {
            networks: retained(&networks, &prior.networks, is_needed),
            machines: retained(&current.machines, &prior.machines, is_needed),
            clusters: retained(&current.clusters, &prior.clusters, is_needed),
            disks: retained(&current.disks, &prior.disks, is_needed),
            volumes: retained(&current.volumes, &prior.volumes, is_needed),
            shared_filesystems: retained(&current.shared_filesystems, &prior.shared_filesystems, is_needed),
            snapshots: retained(&current.snapshots, &prior.snapshots, is_needed),
            addresses: retained(&current.addresses, &prior.addresses, is_needed),
            images: retained(&current.images, &prior.images, is_needed),
            routes: routes.iter().chain(left).cloned().collect(),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            preview: false,
            preview_routes: BTreeMap::new(),
            ..without_apps(current, |_| true)
        }
    }
}

fn retained<T: Listed + Clone>(current: &[T], prior: &[T], is_needed: impl Fn(&Address) -> bool) -> Vec<T> {
    let left = prior.iter().filter(|before| is_needed(&before.own_address()) && current.find(before.name()).is_none());
    current.iter().chain(left).cloned().collect()
}

// --- [REQUESTS]

pub(crate) const fn acquisition_action(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt { .. } => Action::Adopt,
    }
}
