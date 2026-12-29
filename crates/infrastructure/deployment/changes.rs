use core::{iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Trigger};
use zirbana::container::Container;
use zirbana::daemon::{BACKUP, BACKUP_PRUNE, Daemon, Supervision};
use zirbana::quantities::{self, Size};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana::{environment::Environment, hosting::ServiceKind, names::Name, project::Document};
use zirbana_accounts::Recorded;
use zirbana_costs::prices::{self, Measure, Period, Price};
use zirbana_placement::catalog::{Generated, Routing, interface};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{DeliveryMode, Instance, ShareKind};
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Input, Interruption, Output, Reason};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::ingress::edge::tunnels;
use crate::state::{OBJECT, Snapshot, is_released};
use crate::{DeploymentError, record, worker::uses_messaging};

// --- [VALUES] --------------------------------------------------------------------------

const PROTECT: &str = "protect";

pub(crate) const EDGES: &str = "edges";

const EXCLUDED_FIELDS: [&str; 4] = ["id", "env", "aliases", PROTECT];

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    Needs,
    After,
}

#[derive(Debug, Clone)]
pub(crate) struct DesiredChange {
    pub address: Address,
    pub intent: DesiredAction,
    pub work: Value = Value::Null,
    pub part_of: Option<Address> = None,
    pub needs: BTreeSet<Address> = BTreeSet::new(),
    pub after: BTreeSet<Address> = BTreeSet::new(),
}

impl DesiredChange {
    pub(crate) const fn new(address: Address, intent: DesiredAction, work: Value) -> Self { Self { address, intent, work, .. } }

    pub(crate) const fn step(address: Address, action: Action) -> Self { Self::new(address, DesiredAction::Step(action), Value::Null) }

    pub(crate) fn part(address: Address, whole: &Address, work: Value) -> Self { Self { part_of: Some(whole.clone()), ..Self::new(address, DesiredAction::Workload, work) } }

    pub(crate) fn needing(mut self, needs: impl IntoIterator<Item = Address>) -> Self {
        self.needs.extend(needs);
        self
    }

    pub(crate) const fn is_leaving(&self) -> bool { matches!(self.intent, DesiredAction::Withdrawn | DesiredAction::Step(Action::Remove)) }
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ObservedState {
    Absent,
    Same,
    Differs(BTreeSet<String>),
    Unread,
}

#[derive(Debug, Clone)]
pub(crate) struct ResourceObservation {
    pub status: ObservedState,
    pub effects: (Interruption, DataEffect),
    pub shown: Value,
    pub evidence: Vec<crate::drift::Field> = Vec::new(),
}

impl ResourceObservation {
    pub(crate) const fn absent(shown: Value) -> Self { Self { status: ObservedState::Absent, effects: (Interruption::None, DataEffect::None), shown, .. } }

    pub(crate) fn unread(reason: &str) -> Self { Self { status: ObservedState::Unread, effects: (Interruption::Unknown, DataEffect::Unknown), shown: json!({ "unresolved": reason }), .. } }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Limits {
    #[serde(alias = "expire")]
    retention: Option<quantities::Duration>,
    size: Option<Size>,
    lock: bool,
    #[serde(skip)]
    archive_lock: Option<quantities::Duration>,
    collection: Option<zirbana::telemetry::Collection>,
}

impl Limits {
    fn of(address: &Address, work: &Value) -> Option<Self> {
        let stated = match address.segments() {
            _ if matches!(origin(work), Some(Origin::Existing(_))) => None,
            [.., Segment::Bucket(_)] => work.get("settings"),
            [.., Segment::Stream(_)] => work.pointer("/streams/0/stored"),
            [.., Segment::Queue(_)] => work.pointer("/delivery/stored").or_else(|| work.pointer("/queues/0/stored")),
            [Segment::Machine(_), Segment::Daemon(duty)] if duty.as_ref() == BACKUP_PRUNE => {
                let schedule = zirbana::environment::BackupSchedule::deserialize(work.pointer("/for/schedule")?).ok()?;
                return Some(Self { retention: Some(schedule.keep), ..Self::default() });
            }
            [Segment::Machine(_), Segment::Daemon(duty)] if duty.as_ref() == BACKUP => {
                let archive_lock = Option::<quantities::Duration>::deserialize(work.pointer("/for/lock")?).ok()?;
                return Some(Self { archive_lock, ..Self::default() });
            }
            [Segment::Machine(_), Segment::Daemon(_)] => work.get("for"),
            _ => None,
        };
        Self::deserialize(stated?).ok()
    }

    fn deletes_beyond(&self, held: &Self) -> bool {
        let signals = held.collection.as_ref().zip(self.collection.as_ref()).is_some_and(|(held, stated)| stated.retention.deletes_beyond(&held.retention));
        is_tighter(held.retention, self.retention) || is_tighter(held.size, self.size) || held.lock && !self.lock || self.archive_lock < held.archive_lock || signals
    }
}

// --- [RECONCILIATION]

pub(crate) struct Reconciliation<'run> {
    pub state: &'run Snapshot,
    pub standing: BTreeSet<Address>,
    pub specifications: &'run BTreeMap<Address, Value>,
    pub live: &'run BTreeMap<Address, ResourceObservation> = const { &BTreeMap::new() },
    pub protected: BTreeSet<Address>,
    pub stopping: BTreeSet<Address> = BTreeSet::new(),
    pub refusals: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Reconciliation<'_> {
    pub(crate) fn graph<'price>(
        &self,
        target: &Name,
        stated: impl IntoIterator<Item = DesiredChange>,
        order: impl Fn(&DesiredChange, &DesiredChange) -> Option<Order>,
        stays: impl Fn(&Address) -> bool,
        priced: impl Fn(&Address) -> Option<Vec<&'price [Price]>>,
        describe: impl Fn(Change<Address, Value>) -> Change<Address, Value>,
    ) -> Result<Graph<Address, Value>, DeploymentError> {
        let stated = stated.into_iter().map(|stated| (stated.address.clone(), stated)).collect::<BTreeMap<_, _>>();
        let is_stated = |above: &Address| stated.keys().any(|address| above.contains(address));
        let regions = self.refusals.keys().filter_map(|subject| Some((subject, ancestors(subject).find(is_stated)?))).collect::<BTreeMap<_, _>>();
        let refused = self.refusals.iter().map(|(subject, reason)| (subject, ResourceObservation::unread(reason))).collect::<BTreeMap<_, _>>();
        let live = |address: &Address| refused.get(address).or_else(|| self.live.get(address));
        let withheld = self.refusals.keys().map(|subject| (subject.clone(), DesiredChange::step(subject.clone(), Action::Run)));
        let wanted = withheld.chain(stated).collect::<BTreeMap<_, _>>();
        let withholds = |by: &Address, address: &Address| regions.get(by).is_some_and(|region| region.contains(address));
        let related = |of: &DesiredChange| -> (BTreeSet<_>, BTreeSet<_>) {
            let others = wanted.values().filter(|on| on.address != of.address && !withholds(&of.address, &on.address));
            let ordered = others.filter_map(|on| {
                let is_named = of.needs.contains(&on.address) || withholds(&on.address, &of.address);
                let relation = is_named.then_some(Order::Needs).or_else(|| order(of, on)).or_else(|| of.after.contains(&on.address).then_some(Order::After));
                Some((relation?, on.address.clone()))
            });
            ordered.partition_map(|(relation, on)| match relation {
                Order::Needs => Either::Left(on),
                Order::After => Either::Right(on),
            })
        };
        let decided = wanted.iter().map(|(address, wanted)| {
            let (dependencies, after) = related(wanted);
            let change = Change { dependencies, after, ..self.decided(wanted) };
            let change = Change { observed: live(address).map(|seen| seen.shown.clone()).filter(|shown| !shown.is_null()), ..change };
            (address, if refused.contains_key(address) { Change { action: Action::Run, recorded: false, basis: None, ..change } } else { change })
        });
        let decided = decided.collect::<BTreeMap<_, _>>();
        let changes = decided.iter().map(|(address, change)| {
            let is_taken = |on: &&Address| takes_object(address, on) && decided.get(*on).is_some_and(|made| made.outputs.contains_key(OBJECT));
            let inputs = change.dependencies.iter().filter(is_taken).map(object_input).collect();
            let is_reconciled = matches!(wanted.get(*address), Some(DesiredChange { intent: DesiredAction::Workload | DesiredAction::Recorded | DesiredAction::Supplied(_), .. }));
            let change = self.settled(Change { inputs, ..change.clone() }, self.renewal(&decided, address), is_reconciled, stays(address));
            let held = self.state.record(address).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
            let (interruption, data, cost) = effects(&change, held, (live(address), self.stopping.contains(*address)), priced(address));
            Change { observed: change.observed.filter(|_| change.action.is_change()), interruption, data, cost, ..change }
        });
        let records = self.state.records.iter().filter(|(address, _)| !matches!(address.segments(), [Segment::Network(_), Segment::Ingress] | [Segment::Machine(_), Segment::Runtime]));
        Graph::new(changes.map(describe), records).map_err(|invalid| DeploymentError::Unsupported { target: target.clone(), reason: invalid.to_string() })
    }

    fn decided(&self, DesiredChange { address, intent, work, part_of, .. }: &DesiredChange) -> Change<Address, Value> {
        let (record, protected) = (self.state.record(address), self.protected.iter().any(|held| held.contains(address)));
        let (standing, open) = (record.and_then(|record| record.standing.as_ref()), record.and_then(Record::open));
        let work = self.specifications.get(address).map_or_else(|| work.clone(), |known| overlay(work.clone(), known.clone()));
        let protection = standing.filter(|request| request.protected != protected).map(|_| PROTECT.to_owned());
        let (action, reason) = match *intent {
            DesiredAction::Step(Action::Check) if address.kind() == Kind::Release && protection.is_some() => (Action::Update, Reason::Declared(protection.into_iter().collect())),
            DesiredAction::Step(Action::Check) | DesiredAction::Prepare(Action::Check) | DesiredAction::Task { is_due: false } => (Action::Check, Reason::Standing),
            DesiredAction::Step(Action::Create) | DesiredAction::Prepare(Action::Create) => (Action::Create, Reason::Missing),
            DesiredAction::Withdrawn | DesiredAction::Step(Action::Remove) => (Action::Remove, Reason::Undeclared),
            DesiredAction::Prepare(Action::Update) if standing.is_some_and(|request| request.work.get("upkeep") != work.get("upkeep")) =>
                (Action::Update, Reason::Declared(BTreeSet::from(["upkeep".to_owned()]))),
            DesiredAction::Step(action) | DesiredAction::Prepare(action) => (action, Reason::Requested),
            DesiredAction::Task { is_due: true } => (Action::Run, Reason::Required(address.parent().as_ref().unwrap_or(address).to_string())),
            DesiredAction::Workload if let Some(login) = self.renewed(address, part_of.as_ref(), &work) => (Action::Adopt, Reason::Adopted(login)),
            DesiredAction::Supplied(_) | DesiredAction::Workload | DesiredAction::Recorded => {
                let first = match *intent {
                    DesiredAction::Supplied(first) => first,
                    _ if adopted(address, &work).is_some() => Action::Adopt,
                    _ => Action::Create,
                };
                let revision = if first == Action::Read { Action::Read } else { Action::Update };
                let live = self.live.get(address).map(|live| &live.status);
                let changed = standing.map(|request| {
                    let mut fields = changed_fields(&request.work, &work);
                    fields.extend(protection);
                    fields
                });
                match (changed, live) {
                    (None, Some(ObservedState::Same | ObservedState::Differs(_))) => (Action::Update, Reason::Unrecorded),
                    (None, _) => (first, if matches!(first, Action::Read | Action::Adopt) { Reason::Unrecorded } else { Reason::Missing }),
                    (Some(_), Some(ObservedState::Absent)) => (Action::Create, Reason::Missing),
                    (Some(changed), _) if !changed.is_empty() => (revision, Reason::Declared(changed)),
                    (Some(_), Some(ObservedState::Differs(differs))) if !differs.is_empty() => (revision, Reason::Drifted(differs.clone())),
                    (Some(_), _) if self.standing.contains(address) => (if matches!(intent, DesiredAction::Supplied(_)) { Action::Keep } else { Action::Check }, Reason::Standing),
                    (Some(_), _) => (revision, Reason::Drifted(BTreeSet::from([address.to_string()]))),
                }
            }
        };
        let is_step = matches!(intent, DesiredAction::Step(_) | DesiredAction::Prepare(_));
        let is_recorded = matches!(intent, DesiredAction::Prepare(_) | DesiredAction::Withdrawn | DesiredAction::Recorded | DesiredAction::Task { .. });
        let sent = open.filter(|open| is_recorded && *intent != DesiredAction::Withdrawn && open.receipt.is_some()).map(|open| open.work.clone());
        let planned = change(self.state, address.clone(), action, sent.unwrap_or(work));
        let recorded = is_recorded || !is_step && planned.action != Action::Check;
        let has_object = !matches!(address.kind(), Kind::Ingress | Kind::RouteTable | Kind::Peering | Kind::Forwarding | Kind::Attachment | Kind::Filesystem);
        let is_made = matches!(intent, DesiredAction::Supplied(_)) && planned.action != Action::Remove && has_object;
        Change {
            reason: if open.is_some() && !is_step { Reason::Unfinished } else { reason },
            recorded,
            basis: planned.basis.filter(|_| recorded),
            protected: protected && !is_step && *intent != DesiredAction::Withdrawn,
            scope: address.root().try_as_machine_ref().filter(|_| is_step).map(ToString::to_string),
            part_of: part_of.clone(),
            outputs: is_made.then(object_outputs).unwrap_or_default(),
            ..planned
        }
    }

    fn renewed(&self, address: &Address, server: Option<&Address>, work: &Value) -> Option<String> {
        let login = adopted(address, work)?;
        let is_known = self.state.services.instances.iter().any(|(name, held)| Some(&held.address(name)) == server && held.share_secret(login, Generated::Password).is_some());
        (!is_known).then(|| format!("gives login `{login}` a new password, so clients that hold the present one can no longer connect"))
    }

    fn settled(&self, change: Change<Address, Value>, by: Option<&Address>, is_reconciled: bool, stays: bool) -> Change<Address, Value> {
        let record = self.state.record(&change.address);
        let is_made = |request: &Request<Address>| matches!(&request.outcome, Some(Ok(outputs)) if outputs.unusable(&change.outputs).is_none());
        let stands = record.and_then(|record| record.standing.as_ref()).map(|request| is_made(request) && change.needs().into_iter().eq(&request.dependencies));
        let required = by.filter(|_| !stays).map(|by| Reason::Required(by.to_string()));
        match (change.action, required.or_else(|| (stands == Some(false)).then_some(Reason::Standing))) {
            (Action::Check | Action::Keep, Some(reason)) if is_reconciled => Change { action: Action::Update, reason, recorded: true, basis: record.and_then(Record::basis), ..change },
            (Action::Update, _) if is_reconciled && change.recorded && stays && stands == Some(true) => Change { action: Action::Keep, reason: Reason::Standing, ..change },
            _ => change,
        }
    }

    fn renewal<'decided>(&self, decided: &'decided BTreeMap<&Address, Change<Address, Value>>, address: &Address) -> Option<&'decided Address> {
        let needed = |of: &Address| decided.get(of).into_iter().flat_map(|change| &change.dependencies).filter_map(|needed| decided.get(needed));
        let created = |of: &Address| needed(of).find(|change| change.action == Action::Create && change.address.kind() != Kind::Artifacts);
        let is_new = |change: &&Change<Address, Value>| !change.outputs.is_empty() && self.state.record(&change.address).and_then(Record::outputs).is_none();
        let is_unread = |of: &Address| self.live.get(of).is_some_and(|live| live.status == ObservedState::Unread);
        let renewing = match address.segments() {
            [Segment::App(_), Segment::Process(_)] => created(address),
            [owner @ (Segment::App(_) | Segment::Container(_)), Segment::Ingress] =>
                needed(address).find(|change| change.address.root() == owner && (change.action.is_change() || created(&change.address).is_some())),
            [.., Segment::Database(_)] | [Segment::Machine(_), Segment::Daemon(_)] if is_unread(address) => {
                let used = &decided.get(decided.get(address)?.part_of.as_ref()?)?.dependencies;
                decided.values().find(|change| change.action.is_change() && [Some(&change.address), change.part_of.as_ref()].into_iter().flatten().any(|part| used.contains(part)))
            }
            [.., Segment::RouteTable] => decided.get(address).filter(|table| table.work != json!([]))?.after.iter().filter_map(|member| decided.get(member)).find(is_new),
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
        let tunnels = environment.map(tunnels).into_iter().flatten().map(|(address, (_, tunnel))| (address, tunnel.options.protect));
        Self(declared.chain(tunnels).into_grouping_map().max().into_iter().collect())
    }

    pub(crate) fn protected(&self) -> impl Iterator<Item = &Address> { self.0.iter().filter(|(_, is_protected)| **is_protected).map(|(address, _)| address) }

    pub(crate) fn of(&self, address: &Address) -> Option<bool> {
        let is_declared_apart = |held: &Address| {
            held.segments().len() == 1
                || matches!(held.kind(), Kind::Database | Kind::Cache | Kind::Kv | Kind::Bucket | Kind::Queue | Kind::Stream | Kind::Identity | Kind::Subnet | Kind::Gateway | Kind::Tunnel)
        };
        let is_protected = self.protected().any(|held| held.contains(address));
        if is_protected { Some(true) } else { self.0.get(&ancestors(address).find(is_declared_apart)?).copied() }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHANGES]

pub(crate) fn writes(graph: &Graph<Address, Value>) -> impl Iterator<Item = &Change<Address, Value>> {
    graph.iter().filter(|change| change.action.is_change() || change.action == Action::Check && (change.recorded || is_released(&change.address)))
}

pub(crate) fn change(state: &Snapshot, address: Address, action: Action, work: Value) -> Change<Address, Value> {
    let record = state.record(&address);
    let open = record.and_then(Record::open);
    let is_replaced = action == Action::Remove && is_released(&address);
    let action = open.filter(|request| request.receipt.is_some() && !is_replaced).map_or(action, |request| request.action);
    let within = SignedDuration::try_from(operation_timeout(&address)).ok().filter(SignedDuration::is_positive);
    let reason = match (open, action) {
        (Some(_), _) => Reason::Unfinished,
        (None, Action::Remove) => Reason::Undeclared,
        (None, Action::Create) => Reason::Missing,
        (None, _) => Reason::Requested,
    };
    Change { address, action, reason, work, basis: record.and_then(Record::basis), within, .. }
}

pub(crate) fn origin(stated: &Value) -> Option<Origin> { Origin::deserialize(stated.get("origin")?).ok() }

fn adopted<'work>(address: &Address, work: &'work Value) -> Option<&'work str> {
    work.get("name").filter(|_| address.kind() == Kind::Database && matches!(origin(work), Some(Origin::Adopt(_))))?.as_str()
}

pub(crate) fn changed_fields(held: &Value, work: &Value) -> BTreeSet<String> {
    match (held, work) {
        (Value::Object(held), Value::Object(work)) => held.keys().chain(work.keys()).filter(|field| held.get(*field) != work.get(*field)).cloned().collect(),
        (held, work) => (held != work).then(|| "its settings".to_owned()).into_iter().collect(),
    }
}

pub(crate) fn overlay(left: Value, right: Value) -> Value {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => left.into_iter().chain(right).collect(),
        (Value::Null, right) => right,
        (left, _) => left,
    }
}

// --- [EFFECTS]

fn is_tighter<Limit: Ord>(held: Option<Limit>, stated: Option<Limit>) -> bool { stated.is_some_and(|stated| held.is_none_or(|held| stated < held)) }

fn effects(
    change: &Change<Address, Value>,
    held: Option<&Value>,
    (live, stops): (Option<&ResourceObservation>, bool),
    price: Option<Vec<&[Price]>>,
) -> (Interruption, DataEffect, Option<Vec<Charge>>) {
    let (address, work) = (&change.address, &change.work);
    let (interrupts, alters) = match address.segments() {
        [Segment::Machine(_)] | [.., Segment::Daemon(_)] | [Segment::App(_) | Segment::Machine(_), Segment::Release] => (Interruption::Service, DataEffect::Retained),
        [Segment::Instance(_), Segment::Runtime] if work.get("provider").is_none_or(Value::is_null) => (Interruption::Service, DataEffect::Retained),
        [Segment::Instance(_), Segment::Runtime] | [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] => (Interruption::Connections, DataEffect::Retained),
        [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [_, Segment::Ingress, Segment::Release] | [Segment::Address(_), Segment::Attachment] =>
            (Interruption::Connections, DataEffect::None),
        [Segment::Disk(_), Segment::Attachment, Segment::Release] if work.get("stops_machine").and_then(Value::as_bool) == Some(true) => (Interruption::Service, DataEffect::Retained),
        [.., Segment::Database(_)] if work.pointer("/structure/allow").and_then(Value::as_array).is_some_and(|allowed| !allowed.is_empty()) => (Interruption::Unknown, DataEffect::Unknown),
        [Segment::Machine(_), Segment::Runtime | Segment::Services | Segment::Daemons] | [.., Segment::Database(_)] => (Interruption::Unknown, DataEffect::Retained),
        [.., Segment::Gateway] | [Segment::Disk(_) | Segment::Address(_)] => (Interruption::None, DataEffect::None),
        [Segment::Snapshot(_) | Segment::Image(_)] => (Interruption::None, DataEffect::Copied),
        _ => (Interruption::None, DataEffect::Retained),
    };
    let is_unpriced = matches!(address.kind(), Kind::Gateway | Kind::Disk | Kind::Address | Kind::Snapshot | Kind::Image);
    let cost = price.map_or_else(|| (!is_unpriced).then(Vec::new), |parts| parts.into_iter().map(charge).collect());
    let retained = held.and_then(|held| Limits::of(address, held)).or_else(|| matches!(origin(work), Some(Origin::Adopt(_))).then(Limits::default));
    let is_shortened = Limits::of(address, work).zip(retained).is_some_and(|(stated, earlier)| stated.deletes_beyond(&earlier));
    match (change.action, &change.reason) {
        (Action::Keep | Action::Check | Action::Read, _) => (Interruption::None, DataEffect::None, Some(Vec::new())),
        (_, Reason::Declared(fields)) if fields.iter().eq([PROTECT]) || fields.iter().eq([EDGES]) => (Interruption::None, DataEffect::None, Some(Vec::new())),
        (_, Reason::Declared(fields))
            if matches!(address.kind(), Kind::Process | Kind::Container)
                && fields.iter().all(|field| field == "keepRunning" || matches!(field.as_str(), "cpus" | "memory") && work.get(field).is_some_and(|limit| !limit.is_null())) =>
            (Interruption::None, DataEffect::None, cost),
        (Action::Adopt, Reason::Adopted(_)) => {
            let (interruption, data) = live.map_or((Interruption::None, DataEffect::Retained), |seen| seen.effects);
            (interruption.max(Interruption::Connections), data, cost)
        }
        _ if is_shortened => (live.map_or(interrupts, |seen| seen.effects.0), DataEffect::Deleted, cost),
        _ if let Some(ResourceObservation { effects: (interruption, data), .. }) = live => (*interruption, *data, cost),
        (Action::Run, _) if address.kind() == Kind::Process => (Interruption::None, DataEffect::Unknown, cost),
        (Action::Create | Action::Adopt | Action::Run, _) | (_, Reason::Missing) => (Interruption::None, if alters == DataEffect::Copied { alters } else { DataEffect::None }, cost),
        _ => (if stops { Interruption::Service } else { interrupts }, alters, cost),
    }
}

fn charge(prices: &[Price]) -> Option<Charge> {
    let price = prices.iter().filter(|price| price.measure == Measure::Item && price.charge != prices::Charge::Cap).exactly_one().ok()?;
    let per = match (price.period, price.count) {
        (Period::Once, _) => None,
        (period, 1) => Some(period.to_string()),
        (period, count) => Some(format!("{count} {period}s")),
    };
    Some(Charge { amount: price.amount.normalize(), currency: price.currency.clone(), per })
}

pub(crate) fn operation_timeout(address: &Address) -> Duration {
    let parts = match address.segments() {
        [resource @ .., Segment::Order(_)] => resource,
        address => address,
    };
    Duration::from_mins(match parts {
        [Segment::Network(_), Segment::Ingress, ..] | [.., Segment::RouteTable | Segment::Forwarding | Segment::Tunnel] | [Segment::Address(_)] => 5,
        [Segment::Machine(_) | Segment::Route(_)]
        | [Segment::Machine(_) | Segment::Zone(_), .., Segment::Runtime]
        | [.., Segment::Gateway]
        | [Segment::Disk(_), Segment::Attachment, Segment::Release] => 15,
        [Segment::Network(_), ..] | [.., Segment::Attachment | Segment::Filesystem] | [Segment::Disk(_)] => 10,
        [Segment::Instance(_)] | [Segment::Instance(_), Segment::Runtime | Segment::Backup] => 45,
        [Segment::Snapshot(_) | Segment::Image(_)] => 60,
        _ => 0,
    })
}

// --- [WORKLOADS]

pub(crate) fn services<'held, P: 'held, On: Serialize + 'held>(
    on: &Name,
    instances: &[&Instance<P>],
    containers: impl IntoIterator<Item = &'held Container<Lifecycle<NonZero<u16>>, On>>,
    dependencies: &Dependencies,
    record: &record::Record,
    includes: &impl Fn(&Address) -> bool,
) -> Result<Vec<DesiredChange>, DeploymentError> {
    let [runtime, whole] = [Segment::Runtime, Segment::Services].map(|part| machine_address(on, Some(part)));
    let containers = containers.into_iter().filter(|container| includes(&(&container.id).into())).collect::<Vec<_>>();
    let mounted = instances.iter().filter(|instance| includes(&instance.address())).filter_map(|instance| instance.volume.as_ref());
    let mounted = mounted.chain(containers.iter().flat_map(|container| container.mounts.values())).map(Address::from);
    let services = DesiredChange { after: mounted.collect(), ..DesiredChange::step(whole.clone(), Action::Check).needing([runtime.clone()]) };
    let instances = instances.iter().flat_map(|instance| {
        let (address, part) = (instance.address(), instance.address().child(Segment::Runtime));
        let held = if includes(&address) {
            let work = json!({ "category": instance.category, "on": machine_address(on, None), "cpus": instance.cpus, "memory": instance.memory, "volume": instance.volume });
            DesiredChange::part(part, &whole, work).needing(instance.volume.as_ref().map(Address::from))
        } else {
            DesiredChange::step(part, Action::Check).needing([runtime.clone()])
        };
        contents(instance, instances, record, includes).into_iter().chain([held])
    });
    let containers = containers.into_iter().map(|container| {
        let address = Address::from(&container.id);
        let needs = container.mounts.values().map(Address::from).chain(program_inputs(dependencies, &address)).collect();
        Ok(DesiredChange { needs, ..DesiredChange::part(address, &whole, resource_settings(container, &EXCLUDED_FIELDS)?) })
    });
    iter::once(services).chain(instances).map(Ok).chain(containers).collect()
}

pub(crate) fn contents<P>(instance: &Instance<P>, beside: &[&Instance<P>], record: &record::Record, includes: &impl Fn(&Address) -> bool) -> Vec<DesiredChange> {
    let (address, is_proxied) = (instance.address(), interface(instance.category).routing == Routing::Proxied);
    let messages = uses_messaging(instance, record);
    let is_needed = |other: &&&Instance<P>| is_proxied && other.category == ServiceKind::ReverseProxy || messages && uses_messaging(other, record);
    let used = beside.iter().filter(is_needed).map(|used| used.address()).chain([address.clone()]).map(|used| used.child(Segment::Runtime));
    let shares = instance.shares.iter().filter(|share| includes(&share.owner)).flat_map(|share| {
        let work = match &share.kind {
            ShareKind::Database { structure, extensions, settings, limits, queues, streams } => json!({
                "name": share.native_name, "origin": share.origin, "extensions": extensions, "settings": settings, "limits": limits, "structure": structure, "replicas": share.replicas,
                "queues": queues, "streams": streams,
            }),
            kind => json!({ "name": share.native_name, "origin": share.origin, "settings": kind }),
        };
        let stored = share.kind.messages().filter(|message| message.name != share.owner && matches!(message.delivery, DeliveryMode::Stored { .. }));
        let stored = stored.map(|message| {
            let held = json!({ "name": message.native_name, "in": share.owner, "delivery": message.delivery });
            DesiredChange::new(message.name.clone(), DesiredAction::Workload, held).needing([share.owner.clone()])
        });
        stored.chain([DesiredChange::part(share.owner.clone(), &address, work)])
    });
    shares.chain([DesiredChange::step(address.clone(), Action::Check).needing(used)]).collect()
}

pub(crate) fn daemons<'held, On: Serialize + 'held>(
    on: &Name,
    daemons: impl IntoIterator<Item = &'held Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>,
    dependencies: &Dependencies,
) -> Result<Vec<DesiredChange>, DeploymentError> {
    let whole = machine_address(on, Some(Segment::Daemons));
    let parts = daemons.into_iter().map(|daemon| {
        let owner = Address::from(&daemon.id);
        let needs = program_inputs(dependencies, &owner).collect();
        Ok(DesiredChange { needs, ..DesiredChange::part(owner, &whole, resource_settings(daemon, &EXCLUDED_FIELDS)?) })
    });
    iter::once(Ok(DesiredChange::step(whole.clone(), Action::Check))).chain(parts).collect()
}

fn program_inputs<'held>(dependencies: &'held Dependencies, program: &'held Address) -> impl Iterator<Item = Address> + 'held {
    dependencies.inputs(program).map(|input| match input.kind() {
        Kind::Machine => input.child(Segment::Runtime),
        _ => input.clone(),
    })
}

pub(crate) fn apps<'app, On: Serialize>(
    dependencies: &Dependencies,
    apps: impl IntoIterator<Item = &'app App>,
    runs: &[Run<On>],
    is_due: impl Fn(&Run<On>) -> bool,
) -> Result<Vec<DesiredChange>, DeploymentError> {
    let waves = dependencies.waves().into_iter().enumerate().flat_map(|(wave, ready)| ready.into_iter().map(move |app| (app, wave))).collect::<BTreeMap<_, _>>();
    let wanted = apps.into_iter().flat_map(|declared| {
        let (id, owner) = (&declared.id, Address::from(&declared.id));
        let artifacts = owner.child(Segment::Artifacts);
        let used = dependencies.links().iter().filter(|link| link.from == owner && (link.relation == Relation::Needs || link.relation == Relation::Uses && link.to.kind() != Kind::Process));
        let called = dependencies.producers(id).into_iter().filter(|called| waves.get(&called.app) < waves.get(id)).map(|called| Address::from(&called));
        let common = used.map(|link| link.to.clone()).chain(called).chain([artifacts.clone()]).collect::<BTreeSet<_>>();
        let tasks = declared.processes().filter(|(_, process)| process.run.is_task() && !process.run.is_deferred()).map(|(name, _)| owner.child(Segment::Process(name.clone()))).collect::<Vec<_>>();
        let processes = runs.iter().filter(|run| run.process.app == *id).map(|run| {
            let address = Address::from(&run.process);
            let mounts = run.mounts.values().map(Address::from);
            let needs = common.iter().chain(tasks.iter().take_while(|task| **task != address)).cloned().chain(mounts).chain(program_inputs(dependencies, &address)).collect();
            let work = match run.trigger {
                Trigger::Seed(_) => Value::Null,
                _ => {
                    let work = resource_settings(run, &["process", "entry"])?;
                    let entry = run.command(&declared.source)?.map_or_default(|entry| json!({ "entry": entry }));
                    overlay(work, entry)
                }
            };
            let intent = if run.trigger.is_task() && !run.trigger.is_deferred() { DesiredAction::Task { is_due: is_due(run) } } else { DesiredAction::Workload };
            Ok::<_, DeploymentError>(DesiredChange { needs, ..DesiredChange::new(address, intent, work) })
        });
        processes.collect::<Vec<_>>().into_iter().chain([Ok(DesiredChange::new(artifacts, DesiredAction::Workload, Value::Null))])
    });
    wanted.collect()
}

// --- [OBJECTS]

pub(crate) fn object_outputs() -> BTreeMap<String, Output> { [(OBJECT.to_owned(), Output::of::<Recorded>())].into() }

pub(crate) fn takes_object(address: &Address, from: &Address) -> bool {
    matches!(
        (address.kind(), from.kind(), address.root()),
        (Kind::Disk | Kind::Snapshot | Kind::Attachment | Kind::Filesystem, _, _)
            | (Kind::Machine, Kind::Network | Kind::Subnet, _)
            | (Kind::Runtime | Kind::Forwarding | Kind::RouteTable, Kind::Machine, _)
            | (Kind::Runtime, Kind::Tunnel, _)
            | (Kind::Instance, Kind::Runtime, _)
            | (Kind::Release, Kind::Disk | Kind::Machine, Segment::Disk(_))
    )
}

pub(crate) fn object_input(from: &Address) -> (String, Input<Address>) { (from.to_string(), Input::of::<Recorded>(from.clone(), OBJECT)) }

// --- [ADDRESSES]

pub(crate) fn protected(document: &Document, environment: Option<&Environment>) -> BTreeSet<Address> { Protections::stated(document, environment).protected().cloned().collect() }

pub(crate) fn ancestors(address: &Address) -> impl Iterator<Item = Address> + use<> { iter::successors(Some(address.clone()), Address::parent) }

pub(crate) fn machine_address(name: &Name, part: Option<Segment>) -> Address { Address::from(Segment::Machine(name.clone())).join(part) }

// --- [REQUESTS]

pub(crate) const fn acquisition_action(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt(_) => Action::Adopt,
    }
}

pub(crate) fn resource_settings(declared: &impl Serialize, omitted: &[&str]) -> Result<Value, serde_json::Error> {
    match serde_json::to_value(declared)? {
        Value::Object(fields) => Ok(fields.into_iter().filter(|(name, value)| !(omitted.contains(&name.as_str()) || value.is_null())).collect()),
        value => Ok(value),
    }
}
