use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Trigger};
use zirbana::container::Container;
use zirbana::daemon::{Daemon, Supervision};
use zirbana::machine::assets::Asset;
use zirbana::network::{INTERNET, Subnet, Vpc};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::route::Route;
use zirbana::{environment::Environment, hosting::ServiceKind, names::Name, project::Document};
use zirbana_costs::prices::{self, Estimate, Measure};
use zirbana_costs::rates::Period;
use zirbana_placement::catalog::interface;
use zirbana_placement::dependencies::Dependencies;
use zirbana_placement::resources::Run;
use zirbana_placement::services::Instance;
use zirbana_provisioning::graph::{Action, Change, Charge, Graph, Reason};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use self::observation::{ObservedState, ResourceObservation};
use crate::DeploymentError;
use crate::services::postgres::queues::exchange::uses_messaging;
use crate::state::release::without_apps;
use crate::state::work::databases::MoveStage;
use crate::state::work::observed::QueueMove;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Snapshot, is_released, record};

// --- [MODULES] -------------------------------------------------------------------------

pub mod comparison;
mod effects;
pub(crate) mod execution;
pub(crate) mod observation;

// --- [VALUES] --------------------------------------------------------------------------

const PROTECT: &str = "protect";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesiredAction {
    Step(Action),
    Prepare(Action),
    Supplied(Action),
    Workload,
    Recorded,
    Task { is_due: bool },
    Withdrawn,
}

#[derive(Debug, Clone)]
pub(crate) struct DesiredChange {
    pub address: Address,
    pub intent: DesiredAction,
    pub work: Work = Work::None,
    pub part_of: Option<Address> = None,
    pub needs: BTreeSet<Address> = BTreeSet::new(),
    pub after: BTreeSet<Address> = BTreeSet::new(),
    pub references: BTreeSet<Address> = BTreeSet::new(),
}

impl DesiredChange {
    pub(crate) const fn new(address: Address, intent: DesiredAction, work: Work) -> Self { Self { address, intent, work, .. } }

    pub(crate) const fn step(address: Address, action: Action) -> Self { Self { address, intent: DesiredAction::Step(action), .. } }

    pub(crate) fn part(address: Address, whole: &Address, work: Work) -> Self { Self { part_of: Some(whole.clone()), ..Self::new(address, DesiredAction::Workload, work) } }

    pub(crate) fn needing(mut self, needs: impl IntoIterator<Item = Address>) -> Self {
        self.needs.extend(needs);
        self
    }

    pub(crate) fn following(mut self, earlier: impl IntoIterator<Item = Address>) -> Self {
        self.after.extend(earlier);
        self
    }

    fn using(self, dependencies: &Dependencies) -> Self {
        let awaited = dependencies.awaited(&self.address).map(|producer| match producer.kind() {
            Kind::Machine => producer.child(Segment::Runtime),
            _ => producer.clone(),
        });
        let (awaited, references) = (awaited.collect_vec(), dependencies.references(&self.address).cloned().collect());
        Self { references, ..self }.needing(awaited)
    }

    pub(crate) const fn is_leaving(&self) -> bool { matches!(self.intent, DesiredAction::Withdrawn | DesiredAction::Step(Action::Remove)) }

    fn supplies(&self, action: Action) -> bool {
        let has_object = !matches!(self.address.kind(), Kind::Ingress | Kind::RouteTable | Kind::Peering | Kind::Forwarding | Kind::Attachment) && !self.work.stands_on_machines();
        matches!(self.intent, DesiredAction::Supplied(_)) && action != Action::Remove && has_object
    }
}

// --- [RECONCILIATION]

pub(crate) struct Reconciliation<'run> {
    pub state: &'run Snapshot,
    pub observations: &'run BTreeMap<Address, ResourceObservation> = const { &BTreeMap::new() },
    pub protected: BTreeSet<Address>,
    pub refusals: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Reconciliation<'_> {
    pub(crate) fn graph<'price>(
        &self,
        target: &Name,
        stated: impl IntoIterator<Item = DesiredChange>,
        order: impl Fn(&DesiredChange, &BTreeMap<Address, DesiredChange>) -> DesiredChange,
        stays: impl Fn(&Address) -> bool,
        priced: impl Fn(&Address) -> Vec<Option<&'price Estimate>>,
        describe: impl Fn(Change<Infrastructure>) -> Change<Infrastructure>,
    ) -> Result<Graph<Infrastructure>, DeploymentError> {
        let moving = self.state.records.iter().filter(|(_, record)| record.stage::<MoveStage>().is_some()).filter_map(|(address, record)| {
            let work = record.open()?.work.clone();
            Some((address.clone(), DesiredChange::new(address.clone(), DesiredAction::Workload, work)))
        });
        let stated = moving.chain(stated.into_iter().map(|stated| (stated.address.clone(), stated))).collect::<BTreeMap<_, _>>();
        let is_stated = |above: &Address| stated.keys().any(|address| above.contains(address));
        let regions = self.refusals.keys().filter_map(|subject| Some((subject, subject.ancestors().find(is_stated)?))).collect::<BTreeMap<_, _>>();
        let refused = self.refusals.iter().map(|(subject, reason)| (subject, ResourceObservation::unread(reason.clone()))).collect::<BTreeMap<_, _>>();
        let observation = |address: &Address| refused.get(address).or_else(|| self.observations.get(address));
        let withheld = self.refusals.keys().map(|subject| (subject.clone(), DesiredChange::step(subject.clone(), Action::Run)));
        let desired = withheld.chain(stated).collect::<BTreeMap<_, _>>();
        let desired = desired.values().map(|change| (&change.address, self.after_participants(order(change, &desired)))).collect::<BTreeMap<_, _>>();
        let related = |of: &DesiredChange| {
            let is_independent = |on: &Address| *on != of.address && desired.contains_key(on) && !regions.get(&of.address).is_some_and(|region| region.contains(on));
            let refused = regions.iter().filter(|(_, region)| region.contains(&of.address)).map(|(&subject, _)| subject);
            let dependencies = of.needs.iter().chain(refused).filter(|on| is_independent(on)).map(|on| (on.clone(), BTreeSet::new())).collect::<BTreeMap<_, _>>();
            let after = of.after.iter().filter(|on| is_independent(on) && !dependencies.contains_key(*on)).cloned().collect::<BTreeSet<_>>();
            (dependencies, after)
        };
        let decided = desired.iter().map(|(&address, desired)| {
            let (dependencies, after) = related(desired);
            let change = Change { dependencies, after, references: desired.references.clone(), observed: observation(address).and_then(ResourceObservation::reviewed), ..self.decided(desired) };
            (address, if refused.contains_key(address) { Change { action: Action::Run, recorded: false, basis: None, ..change } } else { change })
        });
        let decided = decided.collect::<BTreeMap<_, _>>();
        let supplies = |address: &Address| desired.get(address).zip(decided.get(address)).is_some_and(|(desired, change)| desired.supplies(change.action));
        let changes = decided.iter().map(|(&address, change)| {
            let intent = desired.get(address).map(|desired| desired.intent);
            let inputs = change.dependencies.keys().filter(|on| takes_object(address, on) && supplies(on)).cloned().collect();
            let is_reconciled = matches!(intent, Some(DesiredAction::Workload | DesiredAction::Recorded | DesiredAction::Supplied(_)));
            let renewal = self.renewal(&decided, &supplies, address).filter(|_| !stays(address));
            let change = self.settled(Change { inputs, ..change.clone() }, renewal, (is_reconciled, stays(address), supplies(address)));
            let cost = match priced(address).as_slice() {
                [] if matches!(intent, Some(DesiredAction::Supplied(_))) && !is_free(address) && !change.work.stands_on_machines() => None,
                estimates => estimates.iter().copied().map(charges).collect::<Option<Vec<_>>>().map(|parts| parts.concat()),
            };
            let (interruption, data, cost) = change.work.effects(&change, self.state.work(address), observation(address), cost);
            Change { observed: change.observed.filter(|_| change.action.is_change()), interruption, data, cost, ..change }
        });
        let is_apart = |address: &Address| match address.segments() {
            [Segment::Network(_), Segment::Ingress] | [Segment::Machine(_), Segment::Runtime] => true,
            [Segment::Route(_)] => !decided.contains_key(address),
            [app @ Segment::App(_), Segment::Process(_)] if !decided.contains_key(address) =>
                decided.get(&Address::from(app.clone()).child(Segment::Release)).is_some_and(|release| release.action.is_change()),
            _ => false,
        };
        let records = self.state.records.iter().filter(|(address, _)| !is_apart(address));
        Graph::new(changes.map(describe), records).map_err(|invalid| DeploymentError::Unsupported { target: target.clone(), reason: invalid.to_string() })
    }

    fn moving(&self, address: &Address) -> Option<&QueueMove> { self.observations.get(address)?.observed.as_ref()?.queue() }

    fn after_participants(&self, change: DesiredChange) -> DesiredChange {
        let servers = self.moving(&change.address).into_iter().flat_map(QueueMove::participants).map(|database| self.state.services.address(&database.instance)).collect_vec();
        change.following(servers)
    }

    fn decided(&self, desired: &DesiredChange) -> Change<Infrastructure> {
        let DesiredChange { address, intent, work, part_of, .. } = desired;
        let (record, protected) = (self.state.record(address), self.protected.iter().any(|held| held.contains(address)));
        let (current, open) = (record.and_then(|record| record.current.as_ref()), record.and_then(Record::open));
        let protection = current.filter(|request| request.protected != protected).map(|_| PROTECT.to_owned());
        let (action, reason) = match *intent {
            DesiredAction::Step(Action::Check) if address.kind() == Kind::Release && protection.is_some() => (Action::Update, Reason::Declared(protection.into_iter().collect())),
            DesiredAction::Step(Action::Check) | DesiredAction::Prepare(Action::Check) | DesiredAction::Task { is_due: false } => (Action::Check, Reason::Standing),
            DesiredAction::Step(Action::Create) | DesiredAction::Prepare(Action::Create) => (Action::Create, Reason::Missing),
            DesiredAction::Step(Action::Update)
                if address.kind() == Kind::Machine
                    && let Some(ObservedState::Differs(fields)) = self.observations.get(address).map(|observation| &observation.state) =>
                (Action::Update, Reason::Drifted(fields.iter().cloned().collect())),
            DesiredAction::Withdrawn | DesiredAction::Step(Action::Remove) => (Action::Remove, Reason::Undeclared),
            DesiredAction::Prepare(Action::Update)
                if let (Work::Runtime(next), Some(Work::Runtime(former))) = (work, current.map(|request| &request.work))
                    && next.upkeep != former.upkeep =>
                (Action::Update, Reason::Declared(BTreeSet::from(["upkeep".to_owned()]))),
            DesiredAction::Step(action) | DesiredAction::Prepare(action) => (action, Reason::Requested),
            DesiredAction::Task { is_due: true } => (Action::Run, Reason::Required(address.parent().as_ref().unwrap_or(address).to_string())),
            DesiredAction::Workload if let Some(login) = self.renewed(part_of.as_ref(), work) => (Action::Adopt, Reason::Adopted(login)),
            DesiredAction::Supplied(_) | DesiredAction::Workload | DesiredAction::Recorded => {
                let first = match *intent {
                    DesiredAction::Supplied(first) => first,
                    _ if work.adopted_login().is_some() => Action::Adopt,
                    _ if matches!(work, Work::Cluster(cluster) if cluster.is_read()) => Action::Read,
                    _ => Action::Create,
                };
                let revision = if first == Action::Read { Action::Read } else { Action::Update };
                let changed = current.map(|request| work.differences(&request.work).into_iter().chain(protection).collect::<BTreeSet<_>>());
                let is_supplied = matches!(intent, DesiredAction::Supplied(_));
                match (changed, self.observations.get(address).map(|observation| &observation.state)) {
                    (None, Some(ObservedState::Current | ObservedState::Differs(_))) if !is_supplied && first != Action::Read => (Action::Update, Reason::Unrecorded),
                    (None, _) => (first, if matches!(first, Action::Read | Action::Adopt) { Reason::Unrecorded } else { Reason::Missing }),
                    (Some(_), Some(ObservedState::Absent)) => (Action::Create, Reason::Missing),
                    (Some(changed), _) if !changed.is_empty() => (revision, Reason::Declared(changed)),
                    (Some(_), Some(ObservedState::Differs(fields))) if self.moving(address).is_some() => (revision, Reason::Declared(fields.iter().cloned().collect())),
                    (Some(_), Some(ObservedState::Differs(fields))) => (revision, Reason::Drifted(fields.iter().cloned().collect())),
                    (Some(_), Some(ObservedState::Current)) if is_supplied => (Action::Keep, Reason::Standing),
                    (Some(_), Some(ObservedState::Unread(_)) | None) if is_supplied => (revision, Reason::Drifted(BTreeSet::from([address.to_string()]))),
                    (Some(_), Some(ObservedState::Current | ObservedState::Unread(_)) | None) => (Action::Check, Reason::Standing),
                }
            }
        };
        let is_step = matches!(intent, DesiredAction::Step(_) | DesiredAction::Prepare(_));
        let is_recorded = matches!(intent, DesiredAction::Prepare(_) | DesiredAction::Withdrawn | DesiredAction::Recorded | DesiredAction::Task { .. });
        let sent = open.filter(|_| is_recorded && *intent != DesiredAction::Withdrawn && !matches!(work, Work::Release(_) | Work::Endpoint(_))).map(|open| &open.work);
        let planned = change(self.state, address.clone(), action, sent.unwrap_or(work).clone());
        let recorded = is_recorded || !is_step && planned.action != Action::Check;
        Change {
            reason: if open.is_some() && !is_step { Reason::Unfinished } else { reason },
            recorded,
            basis: planned.basis.filter(|_| recorded),
            protected: protected && !is_step && *intent != DesiredAction::Withdrawn,
            scope: address.root().try_as_machine_ref().filter(|_| is_step).map(|machine| machine_address(machine, None)),
            part_of: part_of.clone(),
            supersedes: planned.supersedes || matches!(intent, DesiredAction::Task { .. }),
            ..planned
        }
    }

    fn renewed(&self, server: Option<&Address>, work: &Work) -> Option<String> {
        let (login, renewal) = work.adopted_login()?;
        let is_known = self.state.services.instances.iter().any(|(name, held)| Some(&held.address(name)) == server && held.shares.contains_key(login));
        (!is_known).then(|| format!("gives login `{login}` {renewal}"))
    }

    fn settled(&self, change: Change<Infrastructure>, renewal: Option<&Address>, (is_reconciled, stays, supplies): (bool, bool, bool)) -> Change<Infrastructure> {
        let record = self.state.record(&change.address);
        let is_made = |request: &Request<Infrastructure>| request.outputs().is_some_and(|outputs| !supplies || outputs.values.object().is_some());
        let stands = record.and_then(|record| record.current.as_ref()).map(|request| is_made(request) && self.has_edges_of(request, &change));
        let required = renewal.map(|by| Reason::Required(by.to_string()));
        match (change.action, required.or_else(|| (stands == Some(false)).then_some(Reason::Standing))) {
            (Action::Check | Action::Keep, Some(reason)) if is_reconciled => Change { action: Action::Update, reason, recorded: true, basis: record.and_then(Record::basis), ..change },
            (Action::Update, _) if is_reconciled && change.recorded && stays && stands == Some(true) => Change { action: Action::Keep, reason: Reason::Standing, ..change },
            _ => change,
        }
    }

    fn has_edges_of(&self, request: &Request<Infrastructure>, change: &Change<Infrastructure>) -> bool {
        let is_there = |needed: &&Address| match needed.segments() {
            [Segment::Machine(on), ..] | [Segment::Instance(_) | Segment::SharedFilesystem(_) | Segment::Volume(_), Segment::Machine(on), ..] =>
                !self.state.is_down(on) && !self.state.was_down(on, request.at),
            _ => true,
        };
        request.references == change.references && request.dependencies.iter().filter(is_there).eq(change.needs().into_iter().filter(is_there))
    }

    fn renewal<'decided>(&self, decided: &'decided BTreeMap<&Address, Change<Infrastructure>>, supplies: &impl Fn(&Address) -> bool, address: &Address) -> Option<&'decided Address> {
        let needed = |of: &Address| decided.get(of).into_iter().flat_map(|change| change.dependencies.keys()).filter_map(|needed| decided.get(needed));
        let is_restarted = |change: &Change<Infrastructure>| matches!(change.address.kind(), Kind::Container | Kind::Process | Kind::Runtime) && self.state.work(&change.address).is_some();
        let created = |of: &Address| needed(of).find(|change| change.action == Action::Create && change.address.kind() != Kind::Artifacts && !is_restarted(change));
        let is_new = |change: &&Change<Infrastructure>| supplies(&change.address) && self.state.record(&change.address).and_then(Record::outputs).is_none();
        let is_unread = |of: &Address| self.observations.get(of).is_some_and(|observation| matches!(observation.state, ObservedState::Unread(_)));
        let renewing = match address.segments() {
            [Segment::App(_), Segment::Release] => {
                let mut parts = decided.values().filter(|change| change.part_of.as_ref() == Some(address));
                parts.find(|part| part.action.is_change() || self.renewal(decided, supplies, &part.address).is_some())
            }
            [Segment::App(_), Segment::Process(_)] => created(address),
            [owner @ (Segment::App(_) | Segment::Container(_)), Segment::Ingress] =>
                needed(address).find(|change| change.address.root() == owner && (change.action.is_change() || created(&change.address).is_some())),
            [.., Segment::Database(_)] | [Segment::Machine(_), Segment::Daemon(_)] if is_unread(address) => {
                let used = &decided.get(decided.get(address)?.part_of.as_ref()?)?.dependencies;
                decided.values().find(|change| change.action.is_change() && [Some(&change.address), change.part_of.as_ref()].into_iter().flatten().any(|part| used.contains_key(part)))
            }
            [Segment::Machine(_), Segment::Ingress] => {
                let mut earlier = decided.get(address)?.after.iter().filter_map(|earlier| decided.get(earlier));
                earlier.find(|change| change.address.kind() == Kind::Certificate && change.action.is_change())
            }
            [Segment::SharedFilesystem(_)] | [Segment::SharedFilesystem(_), Segment::Machine(_)] =>
                needed(address).find(|change| change.address.kind() == Kind::Certificate && change.action.is_change()),
            [.., Segment::RouteTable] => decided.get(address).filter(|table| !table.work.is_empty_table())?.after.iter().filter_map(|member| decided.get(member)).find(is_new),
            _ => None,
        };
        renewing.map(|change| &change.address)
    }
}

// --- [PROTECTIONS]

pub(crate) struct Protections(BTreeMap<Address, bool>);

impl Protections {
    pub(crate) fn stated(document: &Document, environment: Option<&Environment>) -> Self {
        let declared = document.declarations(environment).into_iter().map(|declaration| (declaration.address.clone(), declaration.is_protected()));
        Self(declared.into_grouping_map().max().into_iter().collect())
    }

    pub(crate) fn protected(&self) -> impl Iterator<Item = &Address> { self.0.iter().filter(|(_, is_protected)| **is_protected).map(|(address, _)| address) }

    pub(crate) fn of(&self, address: &Address) -> Option<bool> {
        let is_declared_apart = |held: &Address| {
            held.segments().len() == 1
                || matches!(held.kind(), Kind::Database | Kind::Cache | Kind::Kv | Kind::Bucket | Kind::Queue | Kind::Stream | Kind::Identity | Kind::Subnet | Kind::Gateway | Kind::Tunnel)
        };
        let is_protected = self.protected().any(|held| held.contains(address));
        if is_protected { Some(true) } else { self.0.get(&address.ancestors().find(is_declared_apart)?).copied() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

pub(crate) fn writes(graph: &Graph<Infrastructure>) -> impl Iterator<Item = &Change<Infrastructure>> {
    graph.iter().filter(|change| change.action.is_change() || change.action == Action::Check && (change.recorded || is_released(&change.address)))
}

pub(crate) fn change(state: &Snapshot, address: Address, action: Action, work: Work) -> Change<Infrastructure> {
    let record = state.record(&address);
    let open = record.and_then(Record::open);
    let is_replaced = action == Action::Remove && is_released(&address);
    let is_resumed = |request: &Request<Infrastructure>| request.work == work && (request.action == Action::Remove) == (action == Action::Remove);
    let supersedes = is_replaced || work.supersedes();
    let action = match open {
        Some(request) if supersedes && (is_replaced || !is_resumed(request)) => Some(action).filter(|action| action.is_change()).unwrap_or(Action::Update),
        Some(request) => request.action,
        None => action,
    };
    let within = Some(operation_timeout(&address)).filter(|limit| !limit.is_zero());
    let reason = match (open, action) {
        (Some(_), _) => Reason::Unfinished,
        (None, Action::Remove) => Reason::Undeclared,
        (None, Action::Create) => Reason::Missing,
        (None, _) => Reason::Requested,
    };
    Change { address, action, reason, work, basis: record.and_then(Record::basis), supersedes, within, .. }
}

// --- [PRICES_AND_LIMITS]

pub(crate) fn is_free(address: &Address) -> bool {
    use Kind::{Attachment, Forwarding, Ingress, Mesh, Network, Peering, Route, RouteTable, Subnet, Tunnel};
    !matches!(address.root(), Segment::SharedFilesystem(_)) && matches!(address.kind(), Attachment | Forwarding | Ingress | Mesh | Network | Peering | Route | RouteTable | Subnet | Tunnel)
}

fn charges(estimate: Option<&Estimate>) -> Option<Vec<Charge>> {
    let parts = estimate.filter(|estimate| estimate.is_complete())?.prices.iter().map(|price| {
        let (amount, per) = match &price.charge {
            prices::Charge::Usage(prices::Usage { amount, measure: Measure::Gibibyte | Measure::Gigabyte, .. }) | prices::Charge::Metered(prices::Metered { amount, .. }) =>
                (amount.normalize(), price.unit()),
            prices::Charge::Usage(_) => (price.rate().ok()?.hourly(), Period::Hour.to_string()),
            prices::Charge::Prepaid { terms } => {
                let [term] = terms.as_array()?;
                (term.amount.normalize(), term.length().to_string())
            }
        };
        Some(Charge { amount, currency: price.currency.to_string(), per: Some(per), by_use: price.is_metered() })
    });
    parts.collect()
}

pub(crate) fn operation_timeout(address: &Address) -> Duration {
    let parts = match address.segments() {
        [resource @ .., Segment::Order(_)] => resource,
        address => address,
    };
    Duration::from_mins(match parts {
        [Segment::Network(_), Segment::Ingress, ..]
        | [.., Segment::Certificate | Segment::RouteTable | Segment::Forwarding | Segment::Tunnel]
        | [Segment::Address(_) | Segment::Mesh(_)]
        | [Segment::Mesh(_), Segment::Release] => 5,
        [Segment::Machine(_) | Segment::Route(_)]
        | [Segment::Machine(_) | Segment::Zone(_), .., Segment::Runtime]
        | [Segment::Machine(_), Segment::Mesh(_)]
        | [.., Segment::Gateway]
        | [Segment::Disk(_), Segment::Attachment, Segment::Release] => 15,
        [Segment::SharedFilesystem(_)] => 20,
        [Segment::Network(_) | Segment::SharedFilesystem(_), ..] | [.., Segment::Attachment | Segment::Filesystem] | [Segment::Disk(_)] => 10,
        [Segment::Instance(_)] | [Segment::Instance(_), Segment::Runtime | Segment::Backup] => 45,
        [Segment::Snapshot(_) | Segment::Image(_) | Segment::Cluster(_)] => 60,
        _ => 0,
    })
}

// --- [WORKLOADS]

pub(crate) fn services<'held, P: 'held, On: 'held>(
    on: &Name,
    instances: &[&Instance<P>],
    containers: impl IntoIterator<Item = &'held Container<Lifecycle<NonZero<u16>>, On>>,
    (dependencies, works): (&Dependencies, &BTreeMap<Address, Work>),
    record: &record::Record,
    includes: &impl Fn(&Address) -> bool,
) -> Vec<DesiredChange> {
    let [runtime, whole] = [Segment::Runtime, Segment::Services].map(|part| machine_address(on, Some(part)));
    let containers = containers.into_iter().filter(|container| includes(&(&container.id).into())).collect::<Vec<_>>();
    let mounted = instances.iter().filter(|instance| includes(&instance.address())).filter_map(|instance| instance.volume.as_ref());
    let mounted = mounted.chain(containers.iter().flat_map(|container| container.mounts.values())).map(Address::from);
    let services = DesiredChange::step(whole.clone(), Action::Check).needing([runtime.clone()]).following(mounted);
    let instances = instances.iter().flat_map(|instance| {
        let (address, part) = (instance.address(), instance.address().child(Segment::Runtime));
        let server = if includes(&address) {
            let work = stated(works, &part);
            DesiredChange::part(part, &whole, work).needing(instance.volume.as_ref().map(Address::from))
        } else {
            DesiredChange::step(part, Action::Check).needing([runtime.clone()])
        };
        contents(instance, instances, works, record, includes).into_iter().chain([server])
    });
    let containers = containers.into_iter().map(|container| {
        let address = Address::from(&container.id);
        let work = stated(works, &address);
        DesiredChange::part(address, &whole, work).using(dependencies)
    });
    iter::once(services).chain(instances).chain(containers).collect()
}

pub(crate) fn contents<P>(instance: &Instance<P>, beside: &[&Instance<P>], works: &BTreeMap<Address, Work>, record: &record::Record, includes: &impl Fn(&Address) -> bool) -> Vec<DesiredChange> {
    let (address, is_proxied) = (instance.address(), interface(instance.category).is_proxied);
    let messages = uses_messaging(instance, record);
    let is_needed = |other: &&&Instance<P>| is_proxied && other.category == ServiceKind::ReverseProxy || messages && uses_messaging(other, record);
    let used = beside.iter().filter(is_needed).map(|used| used.address()).chain([address.clone()]).map(|used| used.child(Segment::Runtime));
    let shares = instance.shares.iter().filter(|share| includes(&share.owner)).flat_map(|share| {
        let stored = share.kind.messages().filter(|message| message.name != share.owner && message.delivery.is_stored());
        let stored = stored.map(|message| DesiredChange::new(message.name.clone(), DesiredAction::Workload, stated(works, &message.name)).needing([share.owner.clone()]));
        stored.chain([DesiredChange::part(share.owner.clone(), &address, stated(works, &share.owner))])
    });
    shares.chain([DesiredChange::step(address.clone(), Action::Check).needing(used)]).collect()
}

pub(crate) fn daemons<'held, On: 'held>(
    on: &Name,
    daemons: impl IntoIterator<Item = &'held Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>,
    (dependencies, works): (&Dependencies, &BTreeMap<Address, Work>),
) -> Vec<DesiredChange> {
    let whole = machine_address(on, Some(Segment::Daemons));
    let parts = daemons.into_iter().map(|daemon| {
        let address = Address::from(&daemon.id);
        let work = stated(works, &address);
        DesiredChange::part(address, &whole, work).using(dependencies)
    });
    iter::once(DesiredChange::step(whole.clone(), Action::Check)).chain(parts).collect()
}

pub(crate) fn apps<'app, On>(
    (dependencies, works): (&Dependencies, &BTreeMap<Address, Work>),
    apps: impl IntoIterator<Item = &'app App>,
    runs: &[Run<On>],
    is_due: impl Fn(&Run<On>) -> bool,
) -> Vec<DesiredChange> {
    let desired = apps.into_iter().flat_map(|declared| {
        let artifacts = Address::from(&declared.id).child(Segment::Artifacts);
        let processes = runs.iter().filter(|run| run.process.app == declared.id).map(|run| {
            let address = Address::from(&run.process);
            let work = stated(works, &address);
            let intent = match run.trigger {
                Trigger::Release | Trigger::Seed(_) => DesiredAction::Task { is_due: is_due(run) },
                Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => DesiredAction::Workload,
            };
            DesiredChange::new(address, intent, work).needing([artifacts.clone()]).using(dependencies)
        });
        let processes = processes.collect::<Vec<_>>();
        let work = stated(works, &artifacts);
        processes.into_iter().chain([DesiredChange::new(artifacts, DesiredAction::Workload, work)])
    });
    desired.collect()
}

fn stated(works: &BTreeMap<Address, Work>, address: &Address) -> Work { works.get(address).cloned().unwrap_or(Work::None) }

// --- [OBJECTS]

pub(crate) fn takes_object(address: &Address, from: &Address) -> bool {
    matches!(
        (address.kind(), from.kind(), address.root()),
        (Kind::Disk | Kind::Snapshot | Kind::Attachment | Kind::Filesystem, _, _)
            | (Kind::Machine, Kind::Network | Kind::Subnet, Segment::Machine(_))
            | (Kind::SharedFilesystem, Kind::Network, _)
            | (Kind::Subnet, Kind::SharedFilesystem | Kind::Subnet | Kind::Ingress, Segment::SharedFilesystem(_))
            | (Kind::Runtime | Kind::Forwarding | Kind::RouteTable | Kind::Mesh, Kind::Machine, _)
            | (Kind::Runtime, Kind::Tunnel, _)
            | (Kind::Instance, Kind::Runtime, _)
            | (Kind::Release, Kind::Disk | Kind::Machine, Segment::Disk(_))
    )
}

// --- [ADDRESSES]

pub(crate) fn protected(document: &Document, environment: Option<&Environment>) -> BTreeSet<Address> { Protections::stated(document, environment).protected().cloned().collect() }

pub(crate) fn machine_address(name: &Name, part: Option<Segment>) -> Address { Address::from(Segment::Machine(name.clone())).join(part) }

// --- [RETENTION]

impl Snapshot {
    pub(crate) fn declaration(&self, current: &Environment) -> Environment {
        let unrecorded = Environment { id: current.id.clone(), .. };
        let prior = self.declared.as_deref().unwrap_or(&unrecorded);
        let live = |address: &Address| self.record(address).is_some_and(|record| !record.is_vacant());
        let sources = prior.assets().filter(|asset| live(&asset.address())).filter_map(Asset::dependency).collect::<BTreeSet<_>>();
        let declared = current.assets().map(Asset::address).collect::<BTreeSet<_>>();
        let held = |asset: Asset<'_>| {
            let address = asset.address();
            !declared.contains(&address) && (live(&address) || sources.contains(&address))
        };
        let hosts = prior.assets().filter(|asset| held(*asset)).filter_map(Asset::machine).collect::<BTreeSet<_>>();
        let is_needed = |id: &Id<{ Kind::Machine }>| live(&id.into()) || self.hosts.contains_key(id.name()) || hosts.contains(id);
        let continued = current.networks.iter().map(|network| {
            let segment = |cidr| Address::from(&network.id).child(Segment::Subnet(cidr));
            let earlier = prior.networks.iter().filter(|before| before.id == network.id).flat_map(|before| &before.subnets).collect::<Vec<_>>();
            let kept = network.subnets.iter().map(|subnet| {
                let is_free = subnet.routes.iter().all(|route| route.to != INTERNET[0]) && live(&segment(subnet.cidr).child(Segment::Gateway));
                let gateway = earlier.iter().find(|before| is_free && before.cidr == subnet.cidr).and_then(|before| before.nat.clone());
                Subnet { nat: subnet.nat.clone().or(gateway), ..subnet.clone() }
            });
            let left = earlier.iter().filter(|before| live(&segment(before.cidr)) && network.subnets.iter().all(|subnet| subnet.cidr != before.cidr));
            let left = left.map(|before| Subnet { machines: Vec::new(), routes: Vec::new(), ..Subnet::clone(before) });
            Vpc { subnets: kept.chain(left).collect(), ..network.clone() }
        });
        let networks = continued.collect::<Vec<_>>();
        let is_published = self.records.iter().any(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Route(_)] | [Segment::Zone(_), Segment::Tunnel]));
        let routes = current.routes.iter().map(|route| Route { zone: route.zone.clone().or_else(|| current.zone.clone()), ..route.clone() }).collect::<Vec<_>>();
        Environment {
            networks: with_kept(&networks, &prior.networks, |network| live(&(&network.id).into()) && networks.iter().all(|stated| stated.id != network.id)),
            machines: with_kept(&current.machines, &prior.machines, |machine| is_needed(&machine.id) && current.machines.iter().all(|stated| stated.id != machine.id)),
            clusters: with_kept(&current.clusters, &prior.clusters, |cluster| live(&(&cluster.id).into()) && current.clusters.iter().all(|stated| stated.id != cluster.id)),
            disks: with_kept(&current.disks, &prior.disks, |disk| held(Asset::Disk(disk))),
            volumes: with_kept(&current.volumes, &prior.volumes, |volume| live(&(&volume.id).into()) && current.volumes.iter().all(|stated| stated.id != volume.id)),
            shared_filesystems: with_kept(&current.shared_filesystems, &prior.shared_filesystems, |filesystem| {
                live(&(&filesystem.id).into()) && current.shared_filesystems.iter().all(|stated| stated.id != filesystem.id)
            }),
            snapshots: with_kept(&current.snapshots, &prior.snapshots, |snapshot| held(Asset::Snapshot(snapshot))),
            addresses: with_kept(&current.addresses, &prior.addresses, |address| held(Asset::Address(address))),
            images: with_kept(&current.images, &prior.images, |image| held(Asset::Image(image))),
            routes: with_kept(&routes, &prior.routes, |route| is_published && routes.iter().all(|stated| (&stated.zone, &stated.edge) != (&route.zone, &route.edge))),
            zone: current.zone.clone().or_else(|| prior.zone.clone().filter(|zone| live(&zone.id().into()))),
            preview: false,
            preview_routes: BTreeMap::new(),
            ..without_apps(current, |_| true)
        }
    }
}

fn with_kept<T: Clone>(current: &[T], prior: &[T], is_kept: impl Fn(&T) -> bool) -> Vec<T> { current.iter().chain(prior.iter().filter(|held| is_kept(held))).cloned().collect() }

// --- [REQUESTS]

pub(crate) const fn acquisition_action(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt(_) => Action::Adopt,
    }
}
