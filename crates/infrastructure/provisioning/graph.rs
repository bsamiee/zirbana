use core::fmt::{self, Display};
use core::{convert::identity, ops::Not, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use jiff::fmt::serde::unsigned_duration;
use petgraph::{algo::kosaraju_scc, graph::DiGraph};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::errors::{ChangeError, Fault};
use crate::record::{Record, Request};
use crate::resources::{Resource, Resources};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ACTIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Action {
    Keep,
    Check,
    Create,
    Read,
    Adopt,
    Update,
    Replace,
    Remove,
    Run,
}

impl Action {
    pub const fn is_change(self) -> bool { !matches!(self, Self::Keep | Self::Check) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Reason {
    #[display("it does not exist")]
    Missing,
    #[display("nothing records it here")]
    Unrecorded,
    #[display("the declaration changed {}", _0.iter().join(", "))]
    Declared(BTreeSet<String>),
    #[display("{} changed outside the recorded requests", _0.iter().join(", "))]
    Drifted(BTreeSet<String>),
    #[display("nothing declares it")]
    Undeclared,
    #[display("a recorded request is unfinished")]
    Unfinished,
    #[display("{_0} requires it")]
    Required(String),
    #[display("its adoption {_0}")]
    Adopted(String),
    #[display("it is stopped")]
    Stopped,
    #[display("it was requested")]
    Requested,
    #[display("it stands as declared")]
    Standing,
}

// --- [IMPACTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Interruption {
    None,
    Queries,
    Connections,
    Service,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum DataEffect {
    None,
    Retained,
    Copied,
    Rewritten,
    Deleted,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Charge {
    #[schemars(with = "String")]
    pub amount: Decimal,
    pub currency: String,
    pub per: Option<String>,
    #[serde(default, skip_serializing_if = "Not::not")]
    #[schemars(description = "Rate of what is stored, sent or read, which nobody knows beforehand. A total names it and never adds it up.")]
    pub by_use: bool = false,
}

impl Display for Charge {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "{} {}", self.amount, self.currency)?;
        self.per.iter().try_for_each(|unit| write!(out, " per {unit}"))?;
        if self.by_use { out.write_str(" by use") } else { Ok(()) }
    }
}

// --- [EDGES]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Wait {
    End,
    Success,
    Release,
    Values(BTreeSet<String>),
    Restore,
}

impl Wait {
    fn joined(self, other: Self) -> Self {
        match (self, other) {
            (Self::Values(names), Self::Values(others)) => Self::Values(names.into_iter().chain(others).collect()),
            (wait, other) => wait.max(other),
        }
    }

    pub fn on(&self, address: impl Display) -> impl Display {
        fmt::from_fn(move |out| match self {
            Self::End => write!(out, "{address} to end"),
            Self::Success => write!(out, "{address} to be ready"),
            Self::Release => write!(out, "{address} to release it"),
            Self::Values(names) => write!(out, "the {} of {address}", names.iter().format(" and ")),
            Self::Restore => write!(out, "the data of {address} to be restored"),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum Hold {
    #[display("names")]
    Reference,
    #[display("needs")]
    Dependency,
}

// --- [CHANGES]

#[expect(unevaluated_default_field_value, reason = "the defaults are the same for all resources")]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound = "")]
#[schemars(rename = "Change", bound = "R: schemars::JsonSchema, R::Address: schemars::JsonSchema, R::Scope: schemars::JsonSchema, R::Work: schemars::JsonSchema, R::Observed: schemars::JsonSchema")]
pub struct Change<R: Resources> {
    pub address: R::Address,
    pub action: Action,
    pub reason: Reason,
    pub work: R::Work,
    pub dependencies: BTreeMap<R::Address, BTreeSet<String>> = BTreeMap::new(),
    pub after: BTreeSet<R::Address> = BTreeSet::new(),
    pub references: BTreeSet<R::Address> = BTreeSet::new(),
    pub part_of: Option<R::Address> = None,
    pub inputs: BTreeSet<R::Address> = BTreeSet::new(),
    pub basis: Option<Uuid> = None,
    pub observed: Option<R::Observed> = None,
    pub scope: Option<R::Scope> = None,
    pub protected: bool = false,
    pub recorded: bool = true,
    pub supersedes: bool = false,
    #[serde(default, serialize_with = "unsigned_duration::optional::serialize", deserialize_with = "unsigned_duration::optional::deserialize")]
    #[schemars(with = "Option<String>")]
    pub within: Option<Duration> = None,
    pub interruption: Interruption = Interruption::Unknown,
    pub data: DataEffect = DataEffect::Unknown,
    pub cost: Option<Vec<Charge>> = None,
}

impl<R: Resources> Change<R> {
    pub fn work_of<K: Resource<R>>(&self) -> Option<&K> { K::work(&self.work) }

    pub(crate) fn required(&self) -> impl Iterator<Item = &R::Address> { self.dependencies.keys().chain(&self.inputs) }

    fn prerequisites(&self) -> impl Iterator<Item = &R::Address> { self.required().chain(&self.part_of) }

    pub fn needs(&self) -> BTreeSet<&R::Address> { self.prerequisites().collect() }

    pub(crate) fn earlier(&self) -> impl DoubleEndedIterator<Item = &R::Address> { self.needs().into_iter().chain(&self.after) }

    pub fn waits(&self) -> BTreeMap<&R::Address, Wait> {
        let needed = self.dependencies.iter().map(|(address, names)| match self.action {
            _ if !names.is_empty() => (address, Wait::Values(names.clone())),
            Action::Remove => (address, Wait::Release),
            Action::Keep | Action::Check | Action::Create | Action::Read | Action::Adopt | Action::Update | Action::Replace | Action::Run => (address, Wait::Success),
        });
        let read = self.inputs.iter().chain(&self.part_of).map(|address| (address, Wait::Success));
        merged(self.after.iter().map(|address| (address, Wait::End)).chain(needed).chain(read))
    }

    fn uses(&self, address: &R::Address) -> bool { self.references.contains(address) || self.prerequisites().any(|needed| needed == address) }

    pub(crate) fn refused(&self, request: Option<Uuid>, fault: Fault) -> ChangeError<R::Address> { ChangeError { address: self.address.clone(), request, fault } }
}

impl<R: Resources> Display for Change<R> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { address, action, reason, work, inputs, observed, scope, interruption, data, cost, .. } = self;
        write!(out, "{action} {address}")?;
        scope.iter().try_for_each(|scope| write!(out, " in {scope}"))?;
        writeln!(out, ", as {reason}")?;
        let observed = observed.as_ref().map(serde_json::to_value).transpose().map_err(|_| fmt::Error)?;
        let has_observation = |name: &str| observed.as_ref().is_some_and(|observed| observed.get(name).is_some());
        match serde_json::to_value(work) {
            Ok(Value::Null) => Ok(()),
            Ok(Value::Object(fields)) => fields.iter().filter(|(name, value)| has_content(value) && !has_observation(name)).try_for_each(|(name, value)| writeln!(out, "  {name}: {value}")),
            Ok(value) => writeln!(out, "  {value}"),
            Err(error) => writeln!(out, "  its work cannot be recorded: {error}"),
        }?;
        observed.iter().try_for_each(|observed| write_observation(out, observed, 2))?;
        inputs.iter().try_for_each(|producer| writeln!(out, "  reads {producer}"))?;
        writeln!(out, "  interruption: {interruption}, data: {data}, cost: {}", display_charges(cost.as_deref()))
    }
}

// --- [GRAPHS]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, derive_more::Deref, derive_more::IntoIterator, schemars::JsonSchema)]
#[serde(try_from = "Vec<Change<R>>", bound = "")]
#[schemars(rename = "Graph", bound = "R: schemars::JsonSchema, R::Address: schemars::JsonSchema, R::Scope: schemars::JsonSchema, R::Work: schemars::JsonSchema, R::Observed: schemars::JsonSchema")]
pub struct Graph<R: Resources>(#[deref(forward)] pub(crate) Vec<Change<R>>);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Invalid<Address> {
    #[error("{0} is changed twice")]
    Repeated(Address),
    #[error("{0} is protected. Apply a change that clears its protection before replacing or removing it")]
    Protected(Address),
    #[error("{change} needs {needs}, which is not in the graph")]
    Missing { change: Address, needs: Address },
    #[error("{removed} cannot be removed while {consumer} {hold} it")]
    Stranded { removed: Address, consumer: Address, hold: Hold },
    #[error("changes wait on each other: {}", _0.iter().map(|members| members.iter().join(", ")).join("; "))]
    Cycles(Vec<BTreeSet<Address>>),
}

impl<R: Resources> Graph<R> {
    // --- [CONSTRUCTION]

    pub fn new<'record>(changes: impl IntoIterator<Item = Change<R>>, records: impl IntoIterator<Item = (&'record R::Address, &'record Record<R>)>) -> Result<Self, Invalid<R::Address>> {
        let mut changes = changes.into_iter().map(|change| Change::<R> { basis: change.basis.filter(|_| change.recorded), ..change });
        let mut by_address = changes.try_fold(BTreeMap::<R::Address, Change<R>>::new(), |mut by_address, change| match by_address.try_insert(change.address.clone(), change) {
            Ok(_) => Ok(by_address),
            Err(repeated) => Err(Invalid::Repeated(repeated.value.address)),
        })?;
        let records = records.into_iter().collect::<BTreeMap<_, _>>();
        let disposed = by_address.values().find(|change| matches!(change.action, Action::Replace | Action::Remove) && records.get(&change.address).is_some_and(|record| record.is_protected()));
        disposed.map_or(Ok(()), |change| Err(Invalid::Protected(change.address.clone())))?;
        let recorded = records.into_iter().flat_map(|(consumer, record)| record.live().flat_map(Request::holds).map(move |(needed, hold)| (needed, consumer, hold)));
        let planned = by_address.values().flat_map(|change| change.references.iter().map(|named| (named, &change.address, Hold::Reference)));
        let holds = recorded.chain(planned).filter(|(needed, ..)| by_address.get(*needed).is_some_and(|change| change.action == Action::Remove));
        let released = holds.map(|(removed, consumer, hold)| match (by_address.get(consumer), hold) {
            (Some(change), _) if change.action == Action::Remove && change.part_of.as_ref() == Some(removed) => Ok(None),
            (Some(change), Hold::Reference) if change.action == Action::Remove => Ok(Some(Either::Right((removed.clone(), consumer.clone())))),
            (Some(change), _) if change.action == Action::Remove || change.recorded && change.action.is_change() && !change.uses(removed) =>
                Ok(Some(Either::Left((removed.clone(), consumer.clone())))),
            _ => Err(Invalid::Stranded { removed: removed.clone(), consumer: consumer.clone(), hold }),
        });
        let (released, named): (Vec<_>, Vec<_>) = released.collect::<Result<Vec<_>, _>>()?.into_iter().flatten().partition_map(identity);
        await_release(&mut by_address, released);
        let groups = components(&by_address, &named);
        let group = groups.iter().enumerate().flat_map(|(index, members)| members.iter().map(move |&address| (address, index))).collect::<BTreeMap<_, _>>();
        let apart = named.iter().filter(|(removed, consumer)| group.get(removed) != group.get(consumer)).cloned().collect::<Vec<_>>();
        await_release(&mut by_address, apart);
        Self::ordered(by_address)
    }

    fn ordered(mut changes: BTreeMap<R::Address, Change<R>>) -> Result<Self, Invalid<R::Address>> {
        let missing = changes.iter().find_map(|(address, change)| Some((address, change.prerequisites().filter(|needed| !changes.contains_key(*needed)).min()?)));
        missing.map_or(Ok(()), |(address, needs)| Err(Invalid::Missing { change: address.clone(), needs: needs.clone() }))?;
        let components = components(&changes, &[]);
        let waits_on_itself = |address: &R::Address| changes.get(address).is_some_and(|change| change.earlier().any(|earlier| earlier == address));
        let cycles = components.iter().filter(|members| members.len() > 1 || members.iter().any(|&address| waits_on_itself(address)));
        let cycles = cycles.map(|members| members.iter().copied().cloned().collect()).collect::<Vec<_>>();
        cycles.is_empty().ok_or(Invalid::Cycles(cycles))?;
        let order = components.into_iter().flatten().cloned().collect_vec();
        Ok(Self(order.iter().filter_map(|address| changes.remove(address)).collect()))
    }

    pub fn map<S: Resources<Address = R::Address, Scope = R::Scope>>(self, work: impl Fn(&R::Address, R::Work) -> S::Work, observed: impl Fn(R::Observed) -> S::Observed) -> Graph<S> {
        Graph(self.0.into_iter().map(|change| Change { work: work(&change.address, change.work), observed: change.observed.map(&observed), ..change }).collect())
    }

    pub fn select(mut self, chosen: impl Fn(&Change<R>) -> bool) -> (Self, BTreeSet<R::Address>) {
        let mut included = BTreeSet::new();
        self.iter().rev().for_each(|change| {
            let selected = chosen(change) || included.contains(&change.address);
            included.extend(selected.then(|| change.prerequisites().chain([&change.address]).cloned()).into_iter().flatten());
        });
        let mut affected = BTreeSet::new();
        self.0.retain(|change| {
            let selected = included.contains(&change.address);
            let reached = !selected && change.prerequisites().any(|needed| included.contains(needed) || affected.contains(needed));
            affected.extend(reached.then(|| change.address.clone()));
            selected
        });
        (self, affected)
    }

    // --- [QUESTIONS]

    pub fn changes(&self) -> impl DoubleEndedIterator<Item = &Change<R>> { self.iter().filter(|change| change.action.is_change()) }

    pub fn find(&self, address: &R::Address) -> Option<&Change<R>> { self.iter().find(|change| change.address == *address) }

    pub fn waits(&self) -> BTreeMap<&R::Address, BTreeMap<&R::Address, Wait>> {
        let changing = self.changes().map(|change| &change.address).collect::<BTreeSet<_>>();
        self.iter().fold(BTreeMap::new(), |mut waits, change| {
            let nearest = merged(change.waits().into_iter().flat_map(|(earlier, wait)| {
                let direct = changing.contains(earlier).then(|| BTreeMap::from([(earlier, wait)]));
                direct.or_else(|| waits.get(earlier).cloned()).unwrap_or_default()
            }));
            waits.insert(&change.address, nearest);
            waits
        })
    }

    pub fn carries(&self, release: Uuid, address: &R::Address, record: &Record<R>) -> bool {
        let planned = self.find(address).filter(|change| change.recorded).map(|change| Request::planned(change, BTreeMap::new(), Some(release)));
        planned.zip(record.last()).is_some_and(|(planned, last)| last.release == planned.release && last.has_work_of(&planned) && last.has_edges_of(&planned))
    }

    pub fn cost(&self) -> Option<Vec<Charge>> {
        let charges = self.changes().map(|change| change.cost.as_ref()).collect::<Option<Vec<_>>>()?;
        let (rates, fixed): (Vec<_>, Vec<_>) = charges.into_iter().flatten().partition(|charge| charge.by_use);
        let mut totals = BTreeMap::<_, Decimal>::new();
        fixed.into_iter().try_for_each(|Charge { amount, currency, per, .. }| {
            let total = totals.entry((currency, per)).or_default();
            total.checked_add(*amount).map(|sum| *total = sum)
        })?;
        let totals = totals.into_iter().map(|((currency, per), amount)| Charge { amount, currency: currency.clone(), per: per.clone(), .. });
        Some(totals.chain(rates.into_iter().unique_by(|rate| (rate.amount, &rate.currency, &rate.per)).cloned()).collect())
    }
}

impl<R: Resources> TryFrom<Vec<Change<R>>> for Graph<R> {
    type Error = Invalid<R::Address>;

    fn try_from(changes: Vec<Change<R>>) -> Result<Self, Self::Error> { Self::new(changes, []) }
}

impl<R: Resources> Display for Graph<R> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut changes = self.changes().peekable();
        if changes.peek().is_none() {
            return writeln!(out, "nothing to change");
        }
        let wholes = self.iter().filter_map(|change| Some((&change.address, change.part_of.as_ref()?))).collect::<BTreeMap<_, _>>();
        let mut waits = self.waits();
        changes.try_for_each(|change| {
            write!(out, "{change}")?;
            let needs = waits.remove(&change.address).filter(|needs| !needs.is_empty()).map(|needs| issued(needs, |part| wholes.get(part).copied()));
            needs.map_or(Ok(()), |needs| writeln!(out, "  {}", waiting(&needs)))
        })?;
        let unpriced = self.changes().filter(|change| change.cost.is_none()).map(|change| &change.address).collect::<Vec<_>>();
        match unpriced.as_slice() {
            [] => writeln!(out, "total cost: {}", display_charges(self.cost().as_deref())),
            addresses => writeln!(out, "total cost: unknown, as no price is known for {}", addresses.iter().format(", ")),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn await_release<R: Resources>(changes: &mut BTreeMap<R::Address, Change<R>>, releases: Vec<(R::Address, R::Address)>) {
    releases.into_iter().for_each(|(removed, consumer)| _ = changes.get_mut(&removed).map(|change| change.dependencies.entry(consumer).or_default()));
}

fn components<'graph, R: Resources>(changes: &'graph BTreeMap<R::Address, Change<R>>, releases: &[(R::Address, R::Address)]) -> Vec<Vec<&'graph R::Address>> {
    let mut graph = DiGraph::<_, ()>::with_capacity(changes.len(), releases.len());
    let nodes = changes.keys().map(|address| (address, graph.add_node(address))).collect::<BTreeMap<_, _>>();
    let ordered = changes.iter().flat_map(|(address, change)| change.earlier().rev().map(move |earlier| (earlier, address)));
    let edges = ordered.chain(releases.iter().map(|(removed, consumer)| (consumer, removed)));
    edges.filter_map(|(earlier, later)| nodes.get(earlier).copied().zip(nodes.get(later).copied())).for_each(|(earlier, later)| _ = graph.add_edge(earlier, later, ()));
    kosaraju_scc(&graph).into_iter().rev().map(|members| members.into_iter().map(|node| graph[node]).collect()).collect()
}

pub fn waiting<Address: Display>(needs: &BTreeMap<Address, Wait>) -> impl Display {
    fmt::from_fn(move |out| write!(out, "waits for {}", needs.iter().format_with(", ", |(address, wait), text| text(&wait.on(address)))))
}

pub(crate) fn issued<'graph, Address: Ord>(needs: BTreeMap<&'graph Address, Wait>, whole: impl Fn(&Address) -> Option<&'graph Address>) -> BTreeMap<&'graph Address, Wait> {
    merged(needs.into_iter().map(|(address, wait)| match wait {
        Wait::Values(_) => (whole(address).unwrap_or(address), wait),
        Wait::End | Wait::Success | Wait::Release | Wait::Restore => (address, wait),
    }))
}

fn merged<Address: Ord>(waits: impl IntoIterator<Item = (Address, Wait)>) -> BTreeMap<Address, Wait> {
    waits.into_iter().fold(BTreeMap::new(), |mut merged, (address, wait)| {
        let wait = merged.remove(&address).into_iter().fold(wait, Wait::joined);
        merged.insert(address, wait);
        merged
    })
}

fn has_content(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Array(values) => !values.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(_) | Value::Number(_) | Value::String(_) => true,
    }
}

fn write_observation(out: &mut fmt::Formatter<'_>, value: &Value, depth: usize) -> fmt::Result {
    let within = |text: &str| text.trim_end().replace('\n', &format!("\n{:1$}", "", depth + 2));
    match value {
        Value::Object(fields) => fields.iter().filter(|(_, held)| has_content(held)).try_for_each(|(name, held)| match held {
            Value::Object(_) | Value::Array(_) => {
                writeln!(out, "{:depth$}{name}:", "")?;
                write_observation(out, held, depth + 2)
            }
            Value::String(text) => writeln!(out, "{:depth$}{name}: {}", "", within(text)),
            plain => writeln!(out, "{:depth$}{name}: {plain}", ""),
        }),
        Value::Array(items) => items.iter().try_for_each(|item| write_observation(out, item, depth)),
        Value::String(text) => writeln!(out, "{:depth$}{}", "", within(text)),
        plain => writeln!(out, "{:depth$}{plain}", ""),
    }
}

fn display_charges(charges: Option<&[Charge]>) -> impl Display {
    fmt::from_fn(move |out| match charges {
        None => out.write_str("unknown"),
        Some([]) => out.write_str("none"),
        Some(charges) => write!(out, "{}", charges.iter().format(", ")),
    })
}
