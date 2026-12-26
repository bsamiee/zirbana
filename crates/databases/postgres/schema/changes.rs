use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Either, EitherOrBoth, Itertools, chain};
use nonempty_collections::NEVec;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};

use super::{Reviewed, digest};
use crate::errors::PostgresError;
use crate::hazards::{Hazard, HazardKind};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{}", self.statements().format("; "))]
pub struct Changes {
    pub steps: Vec<Step>,
    pub hazards: Vec<Hazard>,
    pub source: BTreeMap<String, String>,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum Step {
    Alone(String),
    Transaction(Vec<String>),
    ConcurrentIndex { create: String, discard_invalid: String, invalid: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    #[display("briefly")]
    Definition,
    #[display("while its rows are read")]
    Scan,
    #[display("while it is rewritten")]
    Rewrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{relation} blocks {} {work}", if *reads { "reads and writes" } else { "writes" })]
pub struct Lock {
    pub relation: String,
    pub reads: bool,
    pub work: Work,
}

// --- [CATALOG]

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Origin {
    #[default]
    Declared,
    Inherited,
    Managed,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Completion {
    Built,
    Validated,
    Attached { index: String, constraint: String, discard_invalid: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
struct Visibility {
    guard: String,
    rows: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
struct View {
    invoker: bool,
    barrier: bool,
    reads_protected: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
struct Object {
    column: Option<Box<Column>>,
    path: String,
    place: i16,
    parent: Option<String>,
    needs: BTreeSet<String>,
    is_inline: bool,
    origin: Origin,
    links: BTreeSet<String>,
    follows_column: bool,
    definition: Option<String>,
    shape: Option<String>,
    create: String,
    alter: Option<String>,
    drop: Option<String>,
    online: Option<Completion>,
    aside: Option<(String, String)>,
    index: Option<String>,
    labels: Vec<String>,
    extend: String,
    owner: Option<String>,
    unused: bool,
    position: Option<i64>,
    bounds: Option<[i64; 2]>,
    loses: Option<HazardKind>,
    converts: Option<HazardKind>,
    hides: Option<Visibility>,
    shows: Option<Visibility>,
    view: Option<View>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct Column {
    schema: String,
    table: String,
    name: String,
    spelling: String,
    drop_expression: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Catalog {
    objects: BTreeMap<String, Object>,
    pub reserved: Vec<String>,
    pub unsupported: Vec<String>,
}

// --- [COMPARISON]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    Created,
    Altered,
    Replaced,
    Dropped,
}

struct Comparison<'schema> {
    live: &'schema BTreeMap<String, Object>,
    desired: &'schema BTreeMap<String, Object>,
    dependents: HashMap<&'schema str, Vec<&'schema str>>,
    fates: BTreeMap<&'schema str, Fate>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Step {
    pub fn statements(&self) -> impl ExactSizeIterator<Item = &String> {
        match self {
            Self::Alone(statement) => Either::Left(slice::from_ref(statement).iter()),
            Self::Transaction(statements) => Either::Left(statements.iter()),
            Self::ConcurrentIndex { create, discard_invalid, invalid } => Either::Right([discard_invalid, create].into_iter().skip(usize::from(!*invalid))),
        }
    }

    fn operations(&self) -> impl ExactSizeIterator<Item = (&str, bool, Option<&str>)> {
        let (statements, transaction, discard) = match self {
            Self::Alone(statement) => (slice::from_ref(statement), false, None),
            Self::Transaction(statements) => (statements.as_slice(), true, None),
            Self::ConcurrentIndex { create, discard_invalid, .. } => (slice::from_ref(create), false, Some(discard_invalid.as_str())),
        };
        statements.iter().map(move |statement| (statement.as_str(), transaction, discard))
    }
}

impl Changes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.steps.is_empty() }

    pub fn statements(&self) -> impl Iterator<Item = &String> { self.steps.iter().flat_map(Step::statements) }

    fn continuation(self, reviewed: &Self) -> Option<Self> {
        (self.target == reviewed.target || self.is_empty() && reviewed.target.is_empty()).then_some(())?;
        self.source.iter().all(|(id, held)| reviewed.source.get(id) == Some(held)).then_some(())?;
        self.hazards.iter().all(|hazard| reviewed.hazards.contains(hazard)).then_some(())?;
        let count = self.steps.iter().map(|step| step.operations().len()).sum::<usize>();
        let suffix = match count {
            0 => &[][..],
            _ => {
                let boundary = reviewed
                    .steps
                    .iter()
                    .enumerate()
                    .rev()
                    .scan(0, |operations, (index, step)| {
                        *operations += step.operations().len();
                        Some((index, *operations))
                    })
                    .find_map(|(index, seen)| (seen >= count).then_some(index))?;
                reviewed.steps.get(boundary..)?
            }
        };
        self.steps.iter().flat_map(Step::operations).eq(suffix.iter().flat_map(Step::operations)).then_some(())?;
        let mut indexes = self.steps.into_iter().filter(|step| matches!(step, Step::ConcurrentIndex { .. }));
        let steps = suffix
            .iter()
            .enumerate()
            .map(|(position, step)| match step {
                Step::ConcurrentIndex { .. } => indexes.next().filter(|held| position == 0 || held == step),
                Step::Alone(_) | Step::Transaction(_) => Some(step.clone()),
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { steps, ..self })
    }
}

impl Object {
    fn stated(&self) -> &str { self.definition.as_deref().unwrap_or(&self.create) }

    fn requirements(&self) -> impl Iterator<Item = &String> { self.needs.iter().chain(&self.parent) }

    fn origin_beside(&self, desired: &BTreeMap<String, Self>) -> Origin {
        if !self.links.is_empty() && self.links.iter().all(|link| !desired.contains_key(link)) { Origin::Declared } else { self.origin }
    }

    fn fate(&self, origin: Origin, desired: &Self) -> Option<Fate> {
        match (origin, desired.origin) {
            (Origin::Declared, Origin::Declared) if self.labels != desired.labels || self.stated() != desired.stated() => match self.shape.as_ref() {
                _ if self.extended_by(desired).is_some() => None,
                _ if let Some((_, changed)) = self.drop_expression(desired) => changed.then_some(Fate::Altered),
                Some(shape) if desired.shape.as_ref() == Some(shape) => desired.alter.as_ref().map(|_| Fate::Altered),
                _ => Some(Fate::Replaced),
            },
            _ => None,
        }
    }

    fn drop_expression(&self, desired: &Self) -> Option<(&String, bool)> {
        let held = self.column.as_ref()?;
        let statement = held.drop_expression.as_ref().filter(|_| desired.shape.as_deref() == Some(""))?;
        Some((statement, held.spelling != desired.column.as_ref()?.spelling))
    }

    fn extended_by(&self, desired: &Self) -> Option<impl Iterator<Item = String>> {
        let kept = desired.labels.iter().filter(|label| self.labels.contains(label)).eq(&self.labels);
        let first = self.labels.first().map(|label| format!("BEFORE {label}"));
        let places = first.into_iter().chain(desired.labels.iter().map(|label| format!("AFTER {label}")));
        let added = desired.labels.iter().zip(places).filter(move |(label, _)| !self.labels.contains(label)).map(move |(label, place)| format!("{}{label} {place}", desired.extend));
        (kept && !self.labels.is_empty() && self.labels.len() < desired.labels.len()).then_some(added)
    }

    fn passes(&self, desired: &Self) -> bool { self.position.zip(desired.bounds).is_some_and(|(position, [least, most])| !(least..=most).contains(&position)) }
}

impl Catalog {
    #[cfg(feature = "docker")]
    pub(crate) const fn is_empty(&self) -> bool { self.objects.is_empty() }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> { self.objects.keys().map(String::as_str) }

    pub(crate) fn stated(&self) -> impl Iterator<Item = String> { self.objects.iter().map(|(id, object)| format!("{id}\0{}", object.stated())) }

    pub(crate) fn identity(&self) -> String { digest(self.definitions(false).chain(self.unsupported.iter().cloned())) }

    #[cfg(feature = "docker")]
    pub(crate) fn basis(&self, inputs: &str) -> String { digest([inputs, &digest(self.definitions(true))]) }

    fn definitions(&self, include_managed: bool) -> impl Iterator<Item = String> {
        let objects = self.objects.iter().filter(move |(_, object)| include_managed || object.origin != Origin::Managed);
        objects.map(|(id, object)| format!("{id}\0{:?}\0{}", object.origin, object.stated()))
    }

    pub(crate) fn columns(&self, schema: &str, table: &str) -> impl Iterator<Item = (&str, &str)> {
        self.objects
            .values()
            .filter_map(|object| object.column.as_deref())
            .filter(move |column| column.schema == schema && column.table == table)
            .map(|column| (column.name.as_str(), column.spelling.as_str()))
    }

    pub(crate) fn offline(self) -> Self {
        let objects = self.objects.into_iter().filter(|(id, _)| !id.starts_with("comment of schema "));
        Self { objects: objects.map(|(id, object)| (id, Object { online: None, aside: None, ..object })).collect(), ..self }
    }

    pub(crate) fn installed(self, known: &BTreeSet<String>) -> Result<Self, String> {
        let foreign = self.objects.keys().filter(|id| !lineage(&self.objects, id).any(|held| known.contains(held))).cloned().collect::<BTreeSet<_>>();
        let routine = foreign.iter().find(|id| id.starts_with("routine ")).cloned();
        routine.map_or_else(|| Ok(Self { objects: self.objects.into_iter().filter(|(id, _)| !foreign.contains(id)).collect(), ..Self::default() }), Err)
    }

    pub(crate) fn added(&self, known: [&BTreeSet<String>; 2]) -> Option<&str> {
        self.objects.iter().find(|(id, object)| object.shape.as_deref() != Some("") && known.iter().all(|names| !names.contains(*id))).map(|(id, _)| id.as_str())
    }

    #[cfg(feature = "docker")]
    pub(crate) fn creation(&self, database: &str) -> Result<String, PostgresError> {
        Comparison::new(&BTreeMap::new(), &self.objects)
            .and_then(|compared| compared.steps(None))
            .map(|steps| steps.iter().flat_map(Step::statements).join(";\n"))
            .map_err(|reason| PostgresError::refused(format_args!("database `{database}`"), reason))
    }

    pub fn changes(&self, desired: &Self, database: &str, allowed: &BTreeSet<HazardKind>) -> Result<Changes, PostgresError> { self.planned(desired, database, allowed, None) }

    pub(crate) fn planned(&self, desired: &Self, database: &str, allowed: &BTreeSet<HazardKind>, reviewed: Option<&Reviewed>) -> Result<Changes, PostgresError> {
        let refused = |reason: String| PostgresError::refused(format_args!("database `{database}`"), reason);
        let named = [("reserved", &desired.reserved), ("unsupported", &desired.unsupported)].into_iter().filter(|(_, objects)| !objects.is_empty());
        PostgresError::unless(format_args!("database `{database}`"), named.map(|(kind, objects)| format!("declares {kind} {}", objects.iter().format(", "))))?;
        let compared = Comparison::new(&self.objects, &desired.objects).map_err(refused)?;
        let (permitted, denied): (BTreeSet<_>, BTreeSet<_>) = compared.hazards().partition(|hazard| allowed.contains(&hazard.kind));
        NEVec::try_from_vec(denied.into_iter().collect()).map_or(Ok(()), |hazards| Err(PostgresError::Hazards { database: database.to_owned(), hazards }))?;
        let source = compared.fates.keys().filter_map(|&id| {
            let held = self.objects.get(id)?;
            (held.loses.is_some() || held.converts.is_some() || held.view.is_some() || held.hides.is_some() || held.shows.is_some() || held.is_inline && held.drop.is_none())
                .then(|| (id.to_owned(), digest([held.stated()])))
        });
        let changes = Changes { steps: compared.steps(reviewed).map_err(refused)?, hazards: permitted.into_iter().collect(), source: source.collect(), target: desired.identity() };
        match reviewed {
            Some(Reviewed::Initial) => {
                let supplied = self.objects.get_key_value("comment of schema public").filter(|(id, held)| desired.objects.get(*id) == Some(*held));
                let initial = Self { objects: supplied.map(|(id, held)| (id.clone(), held.clone())).into_iter().collect(), ..Self::default() };
                changes.continuation(&initial.changes(desired, database, allowed)?)
            }
            Some(Reviewed::Changes { changes: original, .. }) => changes.continuation(original),
            None => Some(changes),
        }
        .ok_or_else(|| refused("its schema changes differ from the review".to_owned()))
    }
}

impl<'schema> Comparison<'schema> {
    fn new(live: &'schema BTreeMap<String, Object>, desired: &'schema BTreeMap<String, Object>) -> Result<Self, String> {
        let attachable = desired.values().filter_map(|wanted| match &wanted.online {
            Some(Completion::Attached { index, .. }) => Some((wanted.index.as_deref()?, index.as_str())),
            _ => None,
        });
        let attachable = attachable.collect::<BTreeSet<_>>();
        let fates = live.iter().merge_join_by(desired, |(held, _), (wanted, _)| held.cmp(wanted)).filter_map(|entry| match entry {
            EitherOrBoth::Left((id, held)) => (held.origin_beside(desired) == Origin::Declared && !attachable.contains(&(id.as_str(), held.stated()))).then_some((id.as_str(), Fate::Dropped)),
            EitherOrBoth::Right((id, wanted)) => (wanted.origin == Origin::Declared).then_some((id.as_str(), Fate::Created)),
            EitherOrBoth::Both((id, held), (_, wanted)) => held.fate(held.origin_beside(desired), wanted).map(|fate| (id.as_str(), fate)),
        });
        let dependents = live.iter().flat_map(|(id, held)| held.requirements().map(move |need| (need.as_str(), id.as_str()))).into_group_map();
        let mut compared = Self { live, desired, dependents, fates: fates.collect() };
        let mut disturbed = compared.fates.keys().copied().filter(|id| compared.leaves(id) || compared.converts(id)).collect::<Vec<_>>();
        while let Some(id) = disturbed.pop() {
            for dependent in compared.dependents.get(id).into_iter().flatten().copied() {
                let held = &live[dependent];
                let is_within = held.parent.as_deref() == Some(id);
                let is_released = compared.converts(dependent) && !desired[dependent].needs.contains(id);
                if compared.leaves(dependent) || held.origin_beside(desired) == Origin::Inherited || is_released || held.follows_column && !compared.leaves(id) {
                    continue;
                }
                if held.origin == Origin::Managed || !is_within && (held.loses.is_some() || held.drop.is_none()) {
                    return Err(format!("cannot change {} while {} depends on it", live[id].path, held.path));
                }
                compared.fates.insert(dependent, if desired.contains_key(dependent) { Fate::Replaced } else { Fate::Dropped });
                disturbed.push(dependent);
            }
        }
        Ok(compared)
    }

    fn leaves(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Dropped | Fate::Replaced)) }

    fn arrives(&self, id: &str) -> bool { matches!(self.fates.get(id), Some(Fate::Created | Fate::Replaced)) }

    fn converts(&self, id: &str) -> bool { self.fates.get(id) == Some(&Fate::Altered) && self.desired[id].converts.is_some() }

    fn hazards(&self) -> impl Iterator<Item = Hazard> {
        let is_leaving = |parent: &String| self.leaves(parent) || self.live[parent].parent.as_ref().is_some_and(|parent| self.leaves(parent));
        let lost = self.fates.iter().filter_map(move |(&id, fate)| {
            let held = self.live.get(id)?;
            let kind = match (fate, self.desired.get(id)) {
                (Fate::Altered, Some(wanted)) => wanted.converts.or_else(|| held.passes(wanted).then_some(HazardKind::RestartSequence)),
                _ => held.loses.filter(|_| ![&held.parent, &held.owner].into_iter().flatten().any(is_leaving)),
            };
            Some((kind?, held))
        });
        let [shown, hidden] = [self.live.values().filter_map(|held| held.shows.as_ref()).collect::<BTreeSet<_>>(), self.desired.values().filter_map(|wanted| wanted.hides.as_ref()).collect()];
        let is_changed = move |rows: Option<&Visibility>, known: &BTreeSet<&Visibility>| rows.is_some_and(|rows| self.live.contains_key(&rows.guard) && !known.contains(rows));
        let revealed = self.live.iter().filter(move |(id, held)| is_changed(held.hides.as_ref(), &hidden) && self.desired.contains_key(held.parent.as_ref().unwrap_or(id)));
        let opened = self.desired.values().filter(move |wanted| is_changed(wanted.shows.as_ref(), &shown));
        let calls = |wanted: &Object| wanted.needs.iter().any(|need| need.starts_with("routine ") && self.fates.contains_key(need.as_str()));
        let guarded = self.desired.iter().filter(|(id, _)| id.starts_with("policy ") && self.live.contains_key(*id)).map(|(_, wanted)| wanted);
        let recalled = guarded.filter(move |wanted| wanted.hides.as_ref().or(wanted.shows.as_ref()).is_some_and(|rows| self.live.contains_key(&rows.guard)) && calls(wanted));
        let views = self.desired.iter().filter_map(move |(id, wanted)| {
            let View { invoker, barrier, reads_protected } = wanted.view?;
            let prior = self.live.get(id).and_then(|held| held.view).unwrap_or_default();
            let exposed = !invoker && reads_protected && (!prior.reads_protected || self.fates.contains_key(id.as_str()));
            (prior.invoker && !invoker || prior.barrier && !barrier || exposed).then_some(wanted)
        });
        let exposed = revealed.map(|(_, held)| held).chain(opened).chain(recalled).chain(views).map(|object| (HazardKind::ExposeRows, object));
        lost.chain(exposed).map(|(kind, object)| Hazard { kind, path: object.path.clone() })
    }

    fn steps(&self, reviewed: Option<&Reviewed>) -> Result<Vec<Step>, String> {
        let live = self.live;
        let is_within = |id: &str| live[id].parent.as_ref().is_some_and(|parent| self.leaves(parent));
        let crosses = |id: &str| live[id].needs.iter().any(|need| self.leaves(need) && live[id].parent.as_ref() != Some(need));
        let invalid = self
            .desired
            .iter()
            .filter_map(|(id, wanted)| match &wanted.online {
                Some(Completion::Built) => Some((id.as_str(), wanted.create.as_str())),
                Some(Completion::Attached { index, .. }) => Some((wanted.index.as_deref()?, index.as_str())),
                Some(Completion::Validated) | None => None,
            })
            .filter_map(|(id, wanted)| {
                let held = live.get(id)?;
                (held.aside.is_some() && !is_within(id) && !crosses(id) && held.stated().strip_suffix(" INVALID") == Some(wanted)).then_some(id)
            })
            .collect::<BTreeSet<_>>();
        let renamed = self.desired.values().filter_map(|wanted| wanted.index.as_deref()).collect::<BTreeSet<_>>();
        let extended = live.iter().filter_map(|(id, held)| held.extended_by(self.desired.get(id)?)).flatten();
        let retained = live.iter().filter(|(id, _)| !self.leaves(id)).filter_map(|(id, held)| held.drop_expression(self.desired.get(id)?).map(|(statement, _)| statement));
        let (mut before, mut together, mut after, mut stated) = (extended.collect::<Vec<_>>(), retained.cloned().collect::<Vec<_>>(), Vec::new(), Vec::new());
        for id in self.fates.keys().copied().filter(|id| self.leaves(id)) {
            let held = &live[id];
            let unlocked = held.drop.as_deref().map(concurrently);
            match &held.aside {
                aside if aside.is_none() || crosses(id) || is_within(id) => stated.push(id),
                _ if invalid.contains(id) => (),
                _ if held.stated().ends_with(" INVALID") => before.extend(unlocked),
                Some((rename, drop)) if self.arrives(id) || renamed.contains(id) => {
                    together.push(rename.clone());
                    after.push(drop.clone());
                }
                _ => after.extend(unlocked),
            }
        }
        let is_stated = |id: &str| !is_within(id) || live[id].loses.is_none() && live[id].drop.is_some() && crosses(id);
        let leaving = ordered(live, stated.into_iter(), is_stated)?.into_iter().rev().sorted_by_key(|id| live[*id].place >= 0);
        let (dropped, trailing) = leaving.fold((Vec::new(), Vec::new()), |(mut dropped, mut trailing), id| {
            let is_held = self.dependents.get(id).into_iter().flatten().any(|dependent| self.converts(dependent) || trailing.contains(dependent));
            if is_held { &mut trailing } else { &mut dropped }.push(id);
            (dropped, trailing)
        });
        let drops = |ids: Vec<&str>| ids.into_iter().filter_map(|id| live[id].drop.clone()).collect::<Vec<_>>();
        let (created, arriving) = self.arrivals(&invalid, reviewed)?;
        together.extend(chain!(drops(dropped), created, drops(trailing)));
        let only_creates = matches!(reviewed, Some(Reviewed::Initial)) || self.fates.keys().all(|id| lineage(self.desired, id).last().is_some_and(|root| self.fates.get(root) == Some(&Fate::Created)));
        let grouped = together.chunks(if only_creates { 64 } else { usize::MAX }).map(|statements| Step::Transaction(statements.to_vec()));
        let steps = chain!(before.into_iter().map(Step::Alone), grouped, arriving, after.into_iter().sorted_unstable().map(Step::Alone));
        Ok(steps.collect())
    }

    fn arrivals(&self, invalid: &BTreeSet<&str>, reviewed: Option<&Reviewed>) -> Result<(Vec<String>, Vec<Step>), String> {
        let desired = self.desired;
        let has_new_parent = |id: &str| desired[id].parent.as_ref().is_some_and(|parent| self.arrives(parent));
        let arriving = ordered(desired, self.fates.iter().filter(|(_, fate)| **fate != Fate::Dropped).map(|(id, _)| *id), |id| !(desired[id].is_inline && has_new_parent(id)))?;
        let (mut late, mut together, mut following) = (BTreeSet::new(), Vec::new(), Vec::new());
        let transactions = match reviewed {
            Some(Reviewed::Changes { changes, .. }) => changes.steps.iter().filter(|step| matches!(step, Step::Transaction(_))).flat_map(Step::statements).collect::<BTreeSet<_>>(),
            _ => BTreeSet::new(),
        };
        let building = |statement: &str, index: &str, discard_invalid: String| Step::ConcurrentIndex { create: concurrently(statement), discard_invalid, invalid: invalid.contains(index) };
        for id in arriving {
            let (fate, wanted) = (self.fates.get(id).copied().unwrap_or(Fate::Created), &desired[id]);
            let together_with_parent = has_new_parent(id) || matches!(reviewed, Some(Reviewed::Initial)) || transactions.contains(&wanted.create);
            let completion = wanted.online.as_ref().filter(|_| fate == Fate::Altered || !together_with_parent && (fate == Fate::Created || wanted.index.is_none()));
            let (stated, built, attached) = match (completion, &wanted.alter, &wanted.drop) {
                (Some(Completion::Validated), Some(validate), _) => ((fate != Fate::Altered).then(|| format!("{} NOT VALID", wanted.create)), Some(Step::Alone(validate.clone())), None),
                (Some(Completion::Attached { index, constraint, discard_invalid }), ..) => {
                    let building = wanted.index.as_ref().filter(|held| !self.live.contains_key(*held) || self.leaves(held)).map(|held| building(index, held, discard_invalid.clone()));
                    (None, building, Some(constraint.clone()))
                }
                (Some(Completion::Built), _, Some(drop)) => (None, Some(building(&wanted.create, id, concurrently(drop))), None),
                (Some(_), ..) => (None, Some(Step::Alone(concurrently(&wanted.create))), None),
                (None, Some(alter), _) if fate == Fate::Altered => {
                    let restarts = self.live.get(id).is_some_and(|held| held.unused || held.passes(wanted));
                    (Some(format!("{alter}{}", if restarts { " RESTART" } else { "" })), None, None)
                }
                _ => (Some(wanted.create.clone()), None, None),
            };
            let is_late = stated.is_none() || wanted.requirements().any(|need| late.contains(need.as_str()));
            (is_late || built.is_some()).then(|| late.insert(id));
            let (delayed, prompt) = if is_late { (stated, None) } else { (None, stated) };
            together.extend(prompt);
            let locked = |statement| Step::Transaction(vec![statement]);
            following.extend([delayed.map(locked), built, attached.map(locked)].into_iter().flatten());
        }
        Ok((together, following))
    }
}

fn concurrently(statement: &str) -> String { statement.replacen(" INDEX ", " INDEX CONCURRENTLY ", 1) }

fn lineage<'schema>(objects: &'schema BTreeMap<String, Object>, id: &'schema str) -> impl Iterator<Item = &'schema str> {
    iter::successors(Some(id), move |held| objects.get(*held)?.parent.as_deref())
}

fn ordered<'schema>(objects: &'schema BTreeMap<String, Object>, selected: impl Iterator<Item = &'schema str>, is_stated: impl Fn(&str) -> bool) -> Result<Vec<&'schema str>, String> {
    let selected = selected.collect::<BTreeSet<_>>();
    let stating = |id: &'schema str| lineage(objects, id).find(|held| selected.contains(held) && is_stated(held)).unwrap_or(id);
    let mut graph = DiGraphMap::<_, ()>::new();
    for id in selected.iter().copied().sorted_by_key(|id| (objects[*id].place, *id)).rev() {
        graph.add_node(stating(id));
    }
    for &id in &selected {
        let needs = objects[id].requirements().filter_map(|need| selected.get(need.as_str())).map(|need| (stating(need), stating(id)));
        graph.extend(needs.filter(|(need, statement)| need != statement));
    }
    toposort(&graph, None).map_err(|_| {
        let cycles = tarjan_scc(&graph).into_iter().filter(|members| members.len() > 1).flatten().map(|id| objects[id].path.as_str()).sorted();
        format!("holds objects that depend on each other: {}", cycles.format(", "))
    })
}
