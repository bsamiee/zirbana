use core::iter;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::SignedDuration;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use zirbana::app::App;
use zirbana::app::process::{Lifecycle, Supervision, Trigger};
use zirbana::container::Container;
use zirbana::daemon::Daemon;
use zirbana::environment::Environment;
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::quantities::{self, Size};
use zirbana::reference::{Address, Kind, Origin, Segment};
use zirbana_accounts::Recorded;
use zirbana_costs::prices::{self, Measure, Period, Price};
use zirbana_docker::projects::Storage;
use zirbana_placement::catalog::{Generated, Routing, interface};
use zirbana_placement::dependencies::{Dependencies, Relation};
use zirbana_placement::resources::Run;
use zirbana_placement::services::{DeliveryMode, Instance, ShareKind};
use zirbana_provisioning::graph::{Action, Change, Charge, DataEffect, Graph, Input, Interruption, Output, Reason};
use zirbana_provisioning::record::{Record, Request};
use zirbana_service_manager::supervision::{Restart, Scope, Start};

use crate::DeploymentError;
use crate::ingress::edge::tunnels;
use crate::record::Record as Services;
use crate::state::{OBJECT, Snapshot, is_released};
use crate::worker::exchanges;

// --- [VALUES] --------------------------------------------------------------------------

const PROTECT: &str = "protect";

pub(crate) const EDGES: &str = "edges";

const BESIDE: [&str; 4] = ["id", "env", "aliases", PROTECT];

const LIVE: [&str; 2] = ["cpus", "memory"];

// --- [TYPES] ---------------------------------------------------------------------------

// --- [DECLARATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Goal {
    Step(Action),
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
pub(crate) struct Wanted {
    pub address: Address,
    pub goal: Goal,
    pub work: Value = Value::Null,
    pub part_of: Option<Address> = None,
    pub needs: BTreeSet<Address> = BTreeSet::new(),
}

impl Wanted {
    pub(crate) const fn new(address: Address, goal: Goal, work: Value) -> Self { Self { address, goal, work, .. } }

    pub(crate) const fn step(address: Address, action: Action) -> Self { Self::new(address, Goal::Step(action), Value::Null) }

    pub(crate) fn part(address: Address, whole: &Address, work: Value) -> Self { Self { part_of: Some(whole.clone()), ..Self::new(address, Goal::Workload, work) } }

    pub(crate) fn needing(self, needs: impl IntoIterator<Item = Address>) -> Self { Self { needs: needs.into_iter().collect(), ..self } }

    pub(crate) const fn is_leaving(&self) -> bool { matches!(self.goal, Goal::Withdrawn | Goal::Step(Action::Remove)) }
}

// --- [KINDS]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Evidence {
    Containers,
    Record,
    Observation,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Nature {
    pub within: Option<Duration> = None,
    pub evidence: Evidence = Evidence::Observation,
    is_unpriced: bool = false,
    made: DataEffect = DataEffect::None,
    changed: (Interruption, DataEffect) = (Interruption::None, DataEffect::Retained),
}

pub(crate) fn nature(address: &Address, work: &Value) -> Nature {
    let minutes = |count| Some(Duration::from_mins(count));
    let states = |field: &str| work.get(field).is_some_and(|value| !value.is_null());
    let retaining = |interruption| (interruption, DataEffect::Retained);
    let [reconnecting, untouched] = [Interruption::Connections, Interruption::None].map(|interruption| (interruption, DataEffect::None));
    match address.segments() {
        [Segment::Machine(_)] => Nature { within: minutes(15), changed: retaining(Interruption::Service), .. },
        [Segment::Machine(_), Segment::Runtime] => Nature { within: minutes(15), changed: retaining(Interruption::Unknown), .. },
        [Segment::Machine(_), Segment::Services | Segment::Daemons] => Nature { changed: retaining(Interruption::Unknown), .. },
        [Segment::Zone(_), Segment::Tunnel, Segment::Runtime] => Nature { within: minutes(15), .. },
        [Segment::Network(_), Segment::Ingress, Segment::Release] => Nature { within: minutes(5), changed: reconnecting, .. },
        [Segment::Network(_), Segment::Ingress] | [.., Segment::RouteTable | Segment::Forwarding | Segment::Tunnel] => Nature { within: minutes(5), .. },
        [Segment::Network(_), Segment::Subnet(_), Segment::Gateway] => Nature { within: minutes(15), is_unpriced: true, changed: untouched, .. },
        [Segment::Address(_), Segment::Attachment] => Nature { within: minutes(10), changed: reconnecting, .. },
        [Segment::Network(_), ..] | [.., Segment::Attachment] => Nature { within: minutes(10), .. },
        [Segment::Disk(_)] => Nature { within: minutes(10), is_unpriced: true, changed: untouched, .. },
        [Segment::Address(_)] => Nature { within: minutes(5), is_unpriced: true, changed: untouched, .. },
        [Segment::Snapshot(_) | Segment::Image(_)] => Nature { within: minutes(60), is_unpriced: true, made: DataEffect::Copied, changed: (Interruption::None, DataEffect::Copied), .. },
        [Segment::Instance(_), Segment::Runtime] =>
            Nature { within: minutes(45), evidence: Evidence::Containers, changed: retaining(if states("provider") { Interruption::Connections } else { Interruption::Service }), .. },
        [Segment::Instance(_)] => Nature { within: minutes(45), evidence: Evidence::Record, .. },
        [Segment::Daemon(_)] | [Segment::Machine(_), Segment::Daemon(_)] | [Segment::App(_) | Segment::Machine(_), Segment::Release] =>
            Nature { evidence: Evidence::Record, changed: retaining(Interruption::Service), .. },
        [Segment::App(_), Segment::Process(_)] | [Segment::Container(_)] => Nature { evidence: Evidence::Containers, changed: retaining(Interruption::Connections), .. },
        [Segment::App(_) | Segment::Container(_), Segment::Ingress] | [Segment::Machine(_), Segment::Ingress, Segment::Release] => Nature { evidence: Evidence::Record, changed: reconnecting, .. },
        [.., Segment::Database(_)] => {
            let may_drop = work.pointer("/structure/allow").and_then(Value::as_array).is_some_and(|allowed| !allowed.is_empty());
            Nature { evidence: Evidence::Record, changed: (Interruption::Unknown, if may_drop { DataEffect::Unknown } else { DataEffect::Retained }), .. }
        }
        [Segment::Route(_)] => Nature { within: minutes(15), evidence: Evidence::Record, .. },
        [Segment::App(_) | Segment::Instance(_) | Segment::Queue(_) | Segment::Stream(_), ..] | [Segment::Machine(_), Segment::Ingress] => Nature { evidence: Evidence::Record, .. },
        _ => Nature { .. },
    }
}

// --- [IDENTITIES]

pub(crate) fn made() -> BTreeMap<String, Output> { [(OBJECT.to_owned(), Output::of::<Recorded>())].into() }

pub(crate) fn taken(from: &Address) -> (String, Input<Address>) { (from.to_string(), Input::of::<Recorded>(from.clone(), OBJECT)) }

fn is_identified(address: &Address) -> bool {
    matches!(address.kind(), Kind::Machine | Kind::Runtime | Kind::Disk | Kind::Snapshot | Kind::Address | Kind::Image | Kind::Network | Kind::Subnet | Kind::Gateway | Kind::Zone | Kind::Tunnel)
}

fn takes(of: &Address, on: &Address) -> bool {
    matches!(
        (of.kind(), on.kind()),
        (Kind::Machine, Kind::Network | Kind::Subnet)
            | (Kind::Runtime | Kind::Forwarding | Kind::RouteTable, Kind::Machine)
            | (Kind::Disk | Kind::Snapshot | Kind::Attachment, _)
            | (Kind::Runtime, Kind::Tunnel)
            | (Kind::Instance, Kind::Runtime)
    )
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Standing {
    Absent,
    Same,
    Differs(BTreeSet<String>),
    Unread,
}

#[derive(Debug, Clone)]
pub(crate) struct Live {
    pub standing: Standing,
    pub effects: (Interruption, DataEffect),
    pub shown: Value,
}

impl Live {
    pub(crate) const fn ordered(shown: Value) -> Self { Self { standing: Standing::Absent, effects: (Interruption::None, DataEffect::None), shown } }

    pub(crate) fn unread(reason: &str) -> Self { Self { standing: Standing::Unread, effects: (Interruption::Unknown, DataEffect::Unknown), shown: json!({ "unresolved": reason }) } }

    pub(crate) fn removing(containers: &BTreeMap<&str, Storage<'_>>) -> Result<Self, serde_json::Error> {
        let data = if containers.values().all(|storage| storage.removed.is_empty()) { DataEffect::Retained } else { DataEffect::Deleted };
        Ok(Self { standing: Standing::Same, effects: (Interruption::Service, data), shown: serde_json::to_value(containers)? })
    }
}

pub(crate) fn within(address: &Address) -> Duration { nature(address, &Value::Null).within.unwrap_or_default() }

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Limits {
    #[serde(alias = "expire")]
    retention: Option<quantities::Duration>,
    size: Option<Size>,
    keep: Option<NonZero<usize>>,
    lock: bool,
}

impl Limits {
    fn of(address: &Address, work: &Value) -> Option<Self> {
        let stated = match address.segments() {
            _ if matches!(origin(work), Some(Origin::Existing(_))) => None,
            [.., Segment::Bucket(_)] => work.get("settings"),
            [.., Segment::Stream(_)] => work.pointer("/streams/0/stored"),
            [.., Segment::Queue(_)] => work.pointer("/delivery/stored").or_else(|| work.pointer("/queues/0/stored")),
            [Segment::Machine(_), Segment::Daemon(_)] => work.get("for"),
            _ => None,
        };
        Self::deserialize(stated?).ok()
    }

    fn deletes_beyond(&self, held: &Self) -> bool { is_tighter(held.retention, self.retention) || is_tighter(held.size, self.size) || is_tighter(held.keep, self.keep) || held.lock && !self.lock }
}

fn is_tighter<Limit: Ord>(held: Option<Limit>, stated: Option<Limit>) -> bool { stated.is_some_and(|stated| held.is_none_or(|held| stated < held)) }

fn effects(change: &Change<Address, Value>, held: Option<&Value>, (live, stops): (Option<&Live>, bool), prices: Option<&[Price]>) -> (Interruption, DataEffect, Option<Vec<Charge>>) {
    let nature = nature(&change.address, &change.work);
    let cost = prices.map_or_else(|| (!nature.is_unpriced).then(Vec::new), charges);
    let retained = held.and_then(|held| Limits::of(&change.address, held)).or_else(|| matches!(origin(&change.work), Some(Origin::Adopt(_))).then(Limits::default));
    let is_shortened = Limits::of(&change.address, &change.work).zip(retained).is_some_and(|(stated, earlier)| stated.deletes_beyond(&earlier));
    match (change.action, &change.reason) {
        (Action::Keep | Action::Check | Action::Read, _) => (Interruption::None, DataEffect::None, Some(Vec::new())),
        (_, Reason::Declared(fields)) if fields.iter().eq([PROTECT]) || fields.iter().eq([EDGES]) => (Interruption::None, DataEffect::None, Some(Vec::new())),
        (_, Reason::Declared(fields))
            if change.address.kind() == Kind::Process && fields.iter().all(|field| LIVE.contains(&field.as_str()) && change.work.get(field).is_some_and(|limit| !limit.is_null())) =>
            (Interruption::None, DataEffect::None, cost),
        (Action::Adopt, Reason::Adopted(_)) => {
            let (interruption, data) = live.map_or((Interruption::None, DataEffect::Retained), |seen| seen.effects);
            (interruption.max(Interruption::Connections), data, cost)
        }
        _ if is_shortened => (live.map_or(nature.changed.0, |seen| seen.effects.0), DataEffect::Deleted, cost),
        _ if let Some(Live { effects: (interruption, data), .. }) = live => (*interruption, *data, cost),
        (Action::Run, _) if change.address.kind() == Kind::Process => (Interruption::None, DataEffect::Unknown, cost),
        (Action::Create | Action::Adopt | Action::Run, _) | (_, Reason::Missing) => (Interruption::None, nature.made, cost),
        _ => (if stops { Interruption::Service } else { nature.changed.0 }, nature.changed.1, cost),
    }
}

fn charges(prices: &[Price]) -> Option<Vec<Charge>> {
    let price = prices.iter().filter(|price| price.measure == Measure::Item && price.charge != prices::Charge::Cap).exactly_one().ok()?;
    let per = match (price.period, price.count) {
        (Period::Once, _) => None,
        (period, 1) => Some(period.to_string()),
        (period, count) => Some(format!("{count} {period}s")),
    };
    Some(vec![Charge { amount: price.amount.normalize(), currency: price.currency.clone(), per }])
}

// --- [DECISIONS]

pub(crate) struct Decisions<'run> {
    pub state: &'run Snapshot,
    pub standing: BTreeSet<Address>,
    pub works: &'run BTreeMap<Address, Value>,
    pub live: &'run BTreeMap<Address, Live> = const { &BTreeMap::new() },
    pub protected: BTreeSet<Address>,
    pub stopping: BTreeSet<Address> = BTreeSet::new(),
    pub refusals: BTreeMap<Address, String> = BTreeMap::new(),
}

impl Decisions<'_> {
    pub(crate) fn graph<'price>(
        &self,
        target: &Name,
        stated: impl IntoIterator<Item = Wanted>,
        order: impl Fn(&Wanted, &Wanted) -> Option<Order>,
        stays: impl Fn(&Address) -> bool,
        priced: impl Fn(&Address) -> Option<&'price [Price]>,
    ) -> Result<Graph<Address, Value>, DeploymentError> {
        let stated = stated.into_iter().map(|stated| (stated.address.clone(), stated)).collect::<BTreeMap<_, _>>();
        let is_stated = |above: &Address| stated.keys().any(|address| above.contains(address));
        let regions = self.refusals.keys().filter_map(|subject| Some((subject, above(subject).find(is_stated)?))).collect::<BTreeMap<_, _>>();
        let refused = self.refusals.iter().map(|(subject, reason)| (subject, Live::unread(reason))).collect::<BTreeMap<_, _>>();
        let live = |address: &Address| refused.get(address).or_else(|| self.live.get(address));
        let withheld = self.refusals.keys().map(|subject| (subject.clone(), Wanted::step(subject.clone(), Action::Run)));
        let wanted = withheld.chain(stated.clone()).collect::<BTreeMap<_, _>>();
        let withholds = |by: &Address, address: &Address| regions.get(by).is_some_and(|region| region.contains(address));
        let related = |of: &Wanted| -> (BTreeSet<_>, BTreeSet<_>) {
            let others = wanted.values().filter(|on| on.address != of.address && !withholds(&of.address, &on.address));
            let ordered = others.filter_map(|on| {
                let is_named = of.needs.contains(&on.address) || withholds(&on.address, &of.address);
                Some((if is_named { Order::Needs } else { order(of, on)? }, on.address.clone()))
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
            let producers = change.dependencies.iter().filter(|on| takes(address, on) && decided.get(*on).is_some_and(|made| made.outputs.contains_key(OBJECT)));
            let inputs = producers.map(taken).collect();
            let is_reconciled = matches!(wanted.get(*address), Some(Wanted { goal: Goal::Workload | Goal::Recorded | Goal::Supplied(_), .. }));
            let change = self.settled(Change { inputs, ..change.clone() }, self.renewal(&decided, address), is_reconciled, stays(address));
            let held = self.state.record(address).and_then(|record| record.standing.as_ref()).map(|request| &request.work);
            let (interruption, data, cost) = effects(&change, held, (live(address), self.stopping.contains(*address)), priced(address));
            Change { observed: change.observed.filter(|_| change.action.is_change()), interruption, data, cost, ..change }
        });
        let records = self.state.records.iter().filter(|(address, _)| wanted.contains_key(address) && !matches!(address.segments(), [Segment::Network(_), Segment::Ingress]));
        Graph::new(changes, records).map_err(|invalid| DeploymentError::Unsupported { target: target.clone(), reason: invalid.to_string() })
    }

    fn decided(&self, Wanted { address, goal, work, part_of, .. }: &Wanted) -> Change<Address, Value> {
        let (record, protected) = (self.state.record(address), self.protected.iter().any(|held| held.contains(address)));
        let (standing, open) = (record.and_then(|record| record.standing.as_ref()), record.and_then(Record::open));
        let work = self.works.get(address).map_or_else(|| work.clone(), |known| joined(work.clone(), known.clone()));
        let protection = standing.filter(|request| request.protected != protected).map(|_| PROTECT.to_owned());
        let (action, reason) = match *goal {
            Goal::Step(Action::Check) if address.kind() == Kind::Release && protection.is_some() => (Action::Update, Reason::Declared(protection.into_iter().collect())),
            Goal::Step(Action::Check) | Goal::Task { is_due: false } => (Action::Check, Reason::Standing),
            Goal::Step(Action::Create) => (Action::Create, Reason::Missing),
            Goal::Withdrawn | Goal::Step(Action::Remove) => (Action::Remove, Reason::Undeclared),
            Goal::Step(action) => (action, Reason::Requested),
            Goal::Task { is_due: true } => (Action::Run, Reason::Required(address.parent().as_ref().unwrap_or(address).to_string())),
            Goal::Workload if let Some(login) = self.renewed(address, part_of.as_ref(), &work) => (Action::Adopt, Reason::Adopted(login)),
            Goal::Supplied(_) | Goal::Workload | Goal::Recorded => {
                let first = match *goal {
                    Goal::Supplied(first) => first,
                    _ if adopted(address, &work).is_some() => Action::Adopt,
                    _ => Action::Create,
                };
                let revision = if first == Action::Read { Action::Read } else { Action::Update };
                let live = self.live.get(address).map(|live| &live.standing);
                let changed = standing.map(|request| fields(&request.work, &work)).map(|changed| if live == Some(&Standing::Same) { BTreeSet::new() } else { changed });
                match (changed.map(|changed| protection.into_iter().chain(changed).collect::<BTreeSet<_>>()), live) {
                    (None, Some(Standing::Same | Standing::Differs(_))) => (Action::Update, Reason::Unrecorded),
                    (None, _) => (first, if matches!(first, Action::Read | Action::Adopt) { Reason::Unrecorded } else { Reason::Missing }),
                    (Some(_), Some(Standing::Absent)) => (Action::Create, Reason::Missing),
                    (Some(changed), _) if !changed.is_empty() => (revision, Reason::Declared(changed)),
                    (Some(_), Some(Standing::Differs(differs))) if !differs.is_empty() => (revision, Reason::Drifted(differs.clone())),
                    (Some(_), _) if self.standing.contains(address) => (if matches!(goal, Goal::Supplied(_)) { Action::Keep } else { Action::Check }, Reason::Standing),
                    (Some(_), _) => (revision, Reason::Drifted(BTreeSet::from([address.to_string()]))),
                }
            }
        };
        let (is_step, is_recorded) = (matches!(goal, Goal::Step(_)), matches!(goal, Goal::Withdrawn | Goal::Recorded | Goal::Task { .. }));
        let sent = open.filter(|open| is_recorded && *goal != Goal::Withdrawn && open.receipt.is_some()).map(|open| open.work.clone());
        let planned = change(self.state, address.clone(), action, sent.unwrap_or(work));
        let recorded = is_recorded || !is_step && planned.action != Action::Check;
        let machine = address.segments().iter().find_map(|segment| if let Segment::Machine(name) = segment { Some(name.to_string()) } else { None });
        let is_made = matches!(goal, Goal::Supplied(_)) && planned.action != Action::Remove && is_identified(address);
        Change {
            reason: if open.is_some() && !is_step { Reason::Unfinished } else { reason },
            recorded,
            basis: planned.basis.filter(|_| recorded),
            protected: protected && !is_step && *goal != Goal::Withdrawn,
            scope: machine.filter(|_| is_step),
            part_of: part_of.clone(),
            outputs: is_made.then(made).unwrap_or_default(),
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
        let is_made = |request: &Request<Address>| matches!(&request.outcome, Some(Ok(outputs)) if change.outputs.keys().all(|name| outputs.values.contains_key(name)));
        let stands = record.and_then(|record| record.standing.as_ref()).map(|request| is_made(request) && change.needs() == request.dependencies.iter().collect());
        let required = by.filter(|_| !stays).map(|by| Reason::Required(by.to_string()));
        match (change.action, required.or_else(|| (stands == Some(false)).then_some(Reason::Standing))) {
            (Action::Check | Action::Keep, Some(reason)) if is_reconciled => Change { action: Action::Update, reason, recorded: true, basis: record.and_then(Record::basis), ..change },
            (Action::Update, _) if change.recorded && stays && stands == Some(true) => Change { action: Action::Keep, reason: Reason::Standing, ..change },
            _ => change,
        }
    }

    fn renewal<'decided>(&self, decided: &'decided BTreeMap<&Address, Change<Address, Value>>, address: &Address) -> Option<&'decided Address> {
        let needed = |of: &Address| decided.get(of).into_iter().flat_map(|change| &change.dependencies).filter_map(|needed| decided.get(needed));
        let created = |of: &Address| needed(of).find(|change| change.action == Action::Create && change.address.kind() != Kind::Artifacts);
        let is_new = |change: &&Change<Address, Value>| !change.outputs.is_empty() && self.state.record(&change.address).and_then(Record::outputs).is_none();
        let is_unread = |of: &Address| self.live.get(of).is_some_and(|live| live.standing == Standing::Unread);
        let renewing = match address.segments() {
            [Segment::App(_), Segment::Process(_)] => created(address),
            [owner @ (Segment::App(_) | Segment::Container(_)), Segment::Ingress] =>
                needed(address).find(|change| change.address.segments().first() == Some(owner) && (change.action.is_change() || created(&change.address).is_some())),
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

pub(crate) fn change(state: &Snapshot, address: Address, action: Action, work: Value) -> Change<Address, Value> {
    let record = state.record(&address);
    let open = record.and_then(Record::open);
    let is_replaced = action == Action::Remove && is_released(&address);
    let action = open.filter(|request| request.receipt.is_some() && !is_replaced).map_or(action, |request| request.action);
    let within = nature(&address, &work).within.and_then(|within| SignedDuration::try_from(within).ok());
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

pub(crate) fn fields(held: &Value, work: &Value) -> BTreeSet<String> {
    match (held, work) {
        (Value::Object(held), Value::Object(work)) => held.keys().chain(work.keys()).filter(|field| held.get(*field) != work.get(*field)).cloned().collect(),
        (held, work) => (held != work).then(|| "its settings".to_owned()).into_iter().collect(),
    }
}

pub(crate) fn joined(left: Value, right: Value) -> Value {
    match (left, right) {
        (Value::Object(left), Value::Object(right)) => left.into_iter().chain(right).collect(),
        (Value::Null, right) => right,
        (left, _) => left,
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn services<'held, P: 'held, On: Serialize + 'held>(
    on: &Name,
    instances: &[&Instance<P>],
    containers: impl IntoIterator<Item = &'held Container<Lifecycle<NonZero<u16>>, On>>,
    record: &Services,
    includes: &impl Fn(&Address) -> bool,
) -> Result<Vec<Wanted>, DeploymentError> {
    let [runtime, whole] = [Segment::Runtime, Segment::Services].map(|part| machine(on, Some(part)));
    let instances = instances.iter().flat_map(|instance| {
        let (address, part) = (instance.address(), instance.address().child(Segment::Runtime));
        let held = if includes(&address) {
            Wanted::part(part, &whole, json!({ "category": instance.category, "on": machine(on, None) }))
        } else {
            Wanted::step(part, Action::Check).needing([runtime.clone()])
        };
        contents(instance, instances, record, includes).into_iter().chain([held])
    });
    let containers = containers.into_iter().filter(|container| includes(&(&container.id).into()));
    let containers = containers.map(|container| Ok(Wanted::part((&container.id).into(), &whole, stated(container, &BESIDE)?)));
    iter::once(Wanted::step(whole.clone(), Action::Check).needing([runtime.clone()])).chain(instances).map(Ok).chain(containers).collect()
}

pub(crate) fn contents<P>(instance: &Instance<P>, beside: &[&Instance<P>], record: &Services, includes: &impl Fn(&Address) -> bool) -> Vec<Wanted> {
    let (address, is_proxied) = (instance.address(), interface(instance.category).routing == Routing::Proxied);
    let is_used = |other: &&&Instance<P>| is_proxied && other.category == ServiceKind::ReverseProxy || exchanges(instance, record) && exchanges(other, record);
    let used = beside.iter().filter(is_used).map(|used| used.address()).chain([address.clone()]).map(|used| used.child(Segment::Runtime));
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
            Wanted::new(message.name.clone(), Goal::Workload, held).needing([share.owner.clone()])
        });
        stored.chain([Wanted::part(share.owner.clone(), &address, work)])
    });
    shares.chain([Wanted::step(address.clone(), Action::Check).needing(used)]).collect()
}

pub(crate) fn daemons<'held, On: Serialize + 'held>(
    on: &Name,
    daemons: impl IntoIterator<Item = &'held Daemon<Supervision<Start, Restart, NonZero<u16>>, Scope, On>>,
) -> Result<Vec<Wanted>, DeploymentError> {
    let whole = machine(on, Some(Segment::Daemons));
    let parts = daemons.into_iter().map(|daemon| Ok(Wanted::part((&daemon.id).into(), &whole, stated(daemon, &BESIDE)?)));
    iter::once(Ok(Wanted::step(whole.clone(), Action::Check))).chain(parts).collect()
}

pub(crate) fn apps<'app, On: Serialize>(
    dependencies: &Dependencies,
    apps: impl IntoIterator<Item = &'app App>,
    runs: &[Run<On>],
    is_due: impl Fn(&Run<On>) -> bool,
) -> Result<Vec<Wanted>, DeploymentError> {
    let waves = dependencies.waves().into_iter().enumerate().flat_map(|(wave, ready)| ready.into_iter().map(move |app| (app, wave))).collect::<BTreeMap<_, _>>();
    let wanted = apps.into_iter().flat_map(|declared| {
        let (id, owner) = (&declared.id, Address::from(&declared.id));
        let artifacts = owner.child(Segment::Artifacts);
        let used = dependencies.links().iter().filter(|link| link.from == owner && (link.relation == Relation::Needs || link.relation == Relation::Uses && link.to.kind() != Kind::Process));
        let called = dependencies.producers(id).into_iter().filter(|called| waves.get(&called.app) < waves.get(id)).map(|called| Address::from(&called));
        let common = used.map(|link| link.to.clone()).chain(called).chain([artifacts.clone()]).collect::<BTreeSet<_>>();
        let tasks = declared.processes().filter(|(_, process)| process.run.is_task()).map(|(name, _)| owner.child(Segment::Process(name.clone()))).collect::<Vec<_>>();
        let processes = runs.iter().filter(|run| run.process.app == *id).map(|run| {
            let address = Address::from(&run.process);
            let earlier = tasks.iter().take_while(|task| **task != address).cloned().collect::<Vec<_>>();
            let work = if matches!(run.trigger, Trigger::Seed(_)) { Value::Null } else { stated(run, &["process"])? };
            let goal = if run.trigger.is_task() { Goal::Task { is_due: is_due(run) } } else { Goal::Workload };
            Ok(Wanted::new(address, goal, work).needing(common.iter().cloned().chain(earlier)))
        });
        processes.collect::<Vec<_>>().into_iter().chain([Ok(Wanted::new(artifacts, Goal::Workload, Value::Null))])
    });
    wanted.collect()
}

// --- [TYPES] ---------------------------------------------------------------------------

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
        if is_protected { Some(true) } else { self.0.get(&above(address).find(is_declared_apart)?).copied() }
    }
}

pub(crate) fn protected(document: &Document, environment: Option<&Environment>) -> BTreeSet<Address> { Protections::stated(document, environment).protected().cloned().collect() }

pub(crate) fn above(address: &Address) -> impl Iterator<Item = Address> + use<> { iter::successors(Some(address.clone()), Address::parent) }

pub(crate) fn machine(name: &Name, part: Option<Segment>) -> Address { part.into_iter().fold(Segment::Machine(name.clone()).into(), |address: Address, part| address.child(part)) }

pub(crate) const fn acquisition(origin: &Origin) -> Action {
    match origin {
        Origin::Create => Action::Create,
        Origin::Existing(_) => Action::Read,
        Origin::Adopt(_) => Action::Adopt,
    }
}

pub(crate) fn stated(declared: &impl Serialize, omitted: &[&str]) -> Result<Value, serde_json::Error> {
    match serde_json::to_value(declared)? {
        Value::Object(fields) => Ok(fields.into_iter().filter(|(name, value)| !(omitted.contains(&name.as_str()) || value.is_null())).collect()),
        value => Ok(value),
    }
}
