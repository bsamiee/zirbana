use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::View;
use zirbana::environment::Environment;
use zirbana::machine::assets::Asset;
use zirbana::network::{Subnet, Vpc};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::route::Route;
use zirbana_provisioning::desired::{Desired, Management, ObservedState};
use zirbana_provisioning::graph::{Action, Change, DataEffect, Graph, Interruption, Reason};
use zirbana_provisioning::record::{Record, Request};
use zirbana_reachability::rules::INTERNET;

use self::observation::ResourceObservation;
use crate::DeploymentError;
use crate::state::release::without_apps;
use crate::state::work::databases::Message;
use crate::state::work::observed::QueueMove;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Snapshot, is_released};

// --- [MODULES] -------------------------------------------------------------------------

mod effects;
pub(crate) mod execution;
pub(crate) mod objects;
pub mod observation;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Reconciliation<'run> {
    pub state: &'run Snapshot,
    pub observations: &'run BTreeMap<Address, ResourceObservation> = const { &BTreeMap::new() },
    pub protections: Protections,
    pub refusals: Refusals = Refusals(BTreeMap::new()),
    pub order: Option<&'run dyn Fn(&Desired<Infrastructure>, &BTreeMap<Address, Desired<Infrastructure>>) -> Desired<Infrastructure>> = None,
    pub stays: Option<&'run dyn Fn(&Address) -> bool> = None,
}

impl Reconciliation<'_> {
    pub(crate) fn graph(
        &self,
        stated: impl IntoIterator<Item = Desired<Infrastructure>>,
        describe: impl Fn(Change<Infrastructure>) -> Change<Infrastructure>,
    ) -> Result<Graph<Infrastructure>, DeploymentError> {
        let moving = self.state.open_works::<Message>().filter(|(_, request, _)| request.receipt.is_some()).map(|(queue, request, _)| Desired::placed(queue.clone(), request.work.clone()));
        let stated = moving.chain(stated).map(|stated| (stated.address.clone(), stated)).collect::<BTreeMap<_, _>>();
        let refused = self.refusals.observations().map(|(subject, unread)| {
            let region = subject.ancestors().find(|above| stated.keys().any(|address| above.contains(address)));
            (subject, (region.unwrap_or_else(|| subject.clone()), unread))
        });
        let refused = refused.collect::<BTreeMap<_, _>>();
        let observation = |address: &Address| refused.get(address).map(|(_, unread)| unread).or_else(|| self.observations.get(address));
        let withheld = refused.keys().map(|&subject| (subject.clone(), Desired::step(subject.clone(), Action::Run)));
        let desired = withheld.chain(stated).collect::<BTreeMap<_, _>>();
        let decided = desired.values().map(|stated| {
            let (address, observation) = (&stated.address, observation(&stated.address));
            let moving = observation.and_then(|observation| observation.observed.as_ref()?.try_as_queue_ref());
            let participants = moving.into_iter().flat_map(QueueMove::participants).map(|database| self.state.services.address(&database.instance));
            let ordered = self.order.map_or_else(|| stated.clone(), |order| order(stated, &desired)).following(participants);
            let ordered = if refused.contains_key(address) { Desired { recorded: false, management: Management::Performed(Action::Run, Reason::Requested), ..ordered } } else { ordered };
            let is_independent = |on: &Address| on != address && desired.contains_key(on) && !refused.get(address).is_some_and(|(region, _)| region.contains(on));
            let refusing = refused.iter().filter(|(_, (region, _))| region.contains(address)).map(|(&subject, _)| subject);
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
        let (record, stays) = (self.state.record(&change.address), self.stays.is_some_and(|stays| stays(&change.address)));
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

#[derive(Debug, Default, derive_more::Deref, derive_more::IntoIterator)]
pub(crate) struct Refusals(pub BTreeMap<Address, DeploymentError>);

impl Refusals {
    pub(crate) fn observations(&self) -> impl Iterator<Item = (&Address, ResourceObservation)> {
        self.iter().map(|(address, refusal)| (address, ResourceObservation::unread(refusal.reason_at(address).to_string())))
    }
}

impl FromIterator<(Address, DeploymentError)> for Refusals {
    fn from_iter<Refused: IntoIterator<Item = (Address, DeploymentError)>>(refused: Refused) -> Self {
        Self(refused.into_iter().into_grouping_map().reduce(|held, _, next| held.beside(next)).into_iter().collect())
    }
}

pub(crate) struct Protections(BTreeMap<Address, bool>);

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

impl From<&View<'_>> for Protections {
    fn from(view: &View<'_>) -> Self {
        let declared = view.declarations().into_iter().map(|declaration| (declaration.address.clone(), declaration.options.protect));
        Self(declared.into_grouping_map().max().into_iter().collect())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn writes(graph: &Graph<Infrastructure>) -> impl Iterator<Item = &Change<Infrastructure>> {
    graph.iter().filter(|change| change.action.is_change() || change.action == Action::Check && (change.recorded || is_released(&change.address)))
}

pub(crate) const fn acquisition_action(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt { .. } => Action::Adopt,
    }
}

impl Snapshot {
    pub(crate) fn guard(&mut self, stated: &Protections, is_written: impl Fn(&Address) -> bool) {
        let written = self.records.iter_mut().filter(|(address, _)| address.kind() != Kind::Backup && is_written(address));
        written.filter_map(|(address, record)| Some((stated.of(address)?, record))).for_each(|(is_protected, record)| record.protect(is_protected));
    }

    pub(crate) fn declaration(&self, current: &Environment) -> Environment {
        let unrecorded = Environment { id: current.id.clone(), .. };
        let prior = self.declared.as_deref().unwrap_or(&unrecorded);
        let live = |address: &Address| !self.is_vacant(address);
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<BTreeSet<_>>();
        let stated = current.assets().map(Asset::address).collect::<BTreeSet<_>>();
        let left = prior.assets().filter(|asset| !stated.contains(&asset.address()) && (live(&asset.address()) || sources.contains(&asset.address())));
        let used = left.filter_map(Asset::machine).chain(self.hosts.keys()).map(Address::from).chain(sources.iter().cloned()).collect::<BTreeSet<_>>();
        let is_needed = |address: &Address| !matches!(address.kind(), Kind::Instance | Kind::MachinePool | Kind::Container | Kind::Daemon) && (live(address) || used.contains(address));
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
        let is_published = self.occupied().any(|address| matches!(StepKind::of(address), Some(StepKind::Route(_) | StepKind::Tunnel(_))));
        let routes = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        let left = prior.routes.iter().filter(|route| is_published && routes.iter().all(|stated| (&stated.zone, stated.tunnel()) != (&route.zone, route.tunnel())));
        Environment {
            routes: routes.iter().chain(left).cloned().collect(),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            preview: false,
            preview_routes: BTreeMap::new(),
            ..Environment { networks: continued.collect(), ..without_apps(current, |_| true) }.retaining(prior, is_needed)
        }
    }
}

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
