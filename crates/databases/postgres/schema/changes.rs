use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};

use self::comparison::{Comparison, Fate};
use self::names::with_declared_names;
use super::catalog::{Catalog, Compatibility, Detail, Id, Interface, Kind, Object, Obstacle, Work};
use super::digest;
use crate::hazards::Hazard;

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
mod exposures;
mod names;
mod objects;
mod steps;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{}", steps.iter().format("; "))]
pub struct Changes {
    pub steps: Vec<Step>,
    pub hazards: BTreeSet<Hazard>,
    #[serde(default)]
    pub dispositions: BTreeMap<Id, Disposition>,
    #[serde(default)]
    pub compatibility: BTreeMap<String, Compatibility>,
    pub source: BTreeMap<Id, String>,
    pub target: String,
}

impl Changes {
    #[must_use]
    pub const fn is_empty(&self) -> bool { self.steps.is_empty() }

    pub fn statements(&self) -> impl Iterator<Item = &String> { self.steps.iter().flat_map(Step::statements) }

    #[must_use]
    pub fn unapproved(&self, allowed: &BTreeSet<Hazard>) -> Option<NEVec<Hazard>> { NEVec::try_from_vec(self.hazards.difference(allowed).cloned().collect()) }

    fn continuation(self, reviewed: &Self) -> Option<Self> {
        (self.target == reviewed.target || self.is_empty() && reviewed.target.is_empty()).then_some(())?;
        self.source.iter().all(|(id, held)| reviewed.source.get(id) == Some(held)).then_some(())?;
        self.hazards.is_subset(&reviewed.hazards).then_some(())?;
        let remaining = self.steps.iter().flat_map(Step::operations).sorted_unstable().collect::<Vec<_>>();
        let boundary = (0..=reviewed.steps.len()).rev().find(|&boundary| reviewed.steps.iter().skip(boundary).map(|step| step.operations().count()).sum::<usize>() >= remaining.len())?;
        let suffix = reviewed.steps.get(boundary..)?;
        suffix.iter().flat_map(Step::operations).sorted_unstable().eq(remaining).then_some(())?;
        let is_interrupted = self.steps.iter().filter_map(Step::interrupted_build).collect::<BTreeSet<_>>();
        let steps = suffix.iter().enumerate().map(|(position, step)| match step {
            Step::ConcurrentIndex { relation, create, discard_invalid, invalid } => {
                let resumed = is_interrupted.contains(create.as_str());
                (position == 0 || resumed == *invalid).then(|| Step::ConcurrentIndex { relation: relation.clone(), create: create.clone(), discard_invalid: discard_invalid.clone(), invalid: resumed })
            }
            Step::Alone { .. } | Step::IndexRemoval { .. } | Step::Transaction { .. } | Step::Build { .. } | Step::Backfill { .. } => Some(step.clone()),
        });
        Some(Self { steps: steps.collect::<Option<Vec<_>>>()?, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case", rename_all_fields = "camelCase")]
#[display("{}", self.statements().format("; "))]
pub enum Step {
    Alone {
        statement: String,
        effects: Vec<Effect>,
    },
    IndexRemoval {
        index: Id,
        statement: String,
        effects: Vec<Effect>,
    },
    Transaction {
        statements: Vec<String>,
        work: Work,
    },
    ConcurrentIndex {
        relation: String,
        create: String,
        discard_invalid: String,
        invalid: bool,
    },
    Build {
        relation: String,
        statements: Vec<String>,
    },
    #[display("{}", columns.iter().format_with("; ", |fill, out| out(&format_args!("fill {relation}.{} with {}", fill.column, fill.expression))))]
    Backfill {
        relation: String,
        columns: Vec<Fill>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
pub struct Fill {
    pub column: String,
    pub expression: String,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Operation<'step> {
    Alone(&'step str),
    Transacted(&'step str),
    Built(&'step str),
    Filled(&'step str, &'step Fill),
}

impl Step {
    pub fn statements(&self) -> impl Iterator<Item = &String> {
        match self {
            Self::Alone { statement, .. } | Self::IndexRemoval { statement, .. } => Either::Left(slice::from_ref(statement).iter()),
            Self::Transaction { statements, .. } | Self::Build { statements, .. } => Either::Left(statements.iter()),
            Self::ConcurrentIndex { create, discard_invalid, invalid, .. } => Either::Right(invalid.then_some(discard_invalid).into_iter().chain([create])),
            Self::Backfill { .. } => Either::Left([].iter()),
        }
    }

    #[must_use]
    pub fn effects(&self) -> Vec<Effect> {
        let working = |relation: &String, work| vec![Effect { relation: relation.clone(), blocks: Blocks::Nothing, work }];
        match self {
            Self::Alone { effects, .. } | Self::IndexRemoval { effects, .. } => effects.clone(),
            Self::Transaction { .. } => Vec::new(),
            Self::ConcurrentIndex { relation, .. } | Self::Build { relation, .. } => working(relation, Work::Build),
            Self::Backfill { relation, .. } => working(relation, Work::Backfill),
        }
    }

    fn operations(&self) -> impl Iterator<Item = Operation<'_>> {
        let (statements, operation): (_, fn(&str) -> Operation<'_>) = match self {
            Self::Alone { statement, .. } | Self::IndexRemoval { statement, .. } => (slice::from_ref(statement), |statement| Operation::Alone(statement)),
            Self::Transaction { statements, .. } => (statements.as_slice(), |statement| Operation::Transacted(statement)),
            Self::ConcurrentIndex { create, .. } => (slice::from_ref(create), |statement| Operation::Alone(statement)),
            Self::Build { statements, .. } => (statements.as_slice(), |statement| Operation::Built(statement)),
            Self::Backfill { .. } => ([].as_slice(), |statement| Operation::Alone(statement)),
        };
        let filled = if let Self::Backfill { relation, columns } = self { Some(columns.iter().map(move |fill| Operation::Filled(relation, fill))) } else { None };
        statements.iter().map(move |statement| operation(statement)).chain(filled.into_iter().flatten())
    }

    fn interrupted_build(&self) -> Option<&str> { if let Self::ConcurrentIndex { create, invalid: true, .. } = self { Some(create) } else { None } }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[display("{relation} blocks {blocks} {work}")]
pub struct Effect {
    pub relation: String,
    pub blocks: Blocks,
    pub work: Work,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Blocks {
    #[display("nothing")]
    Nothing,
    #[display("writes")]
    Writes,
    #[display("reads and writes")]
    ReadsAndWrites,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Extent {
    #[serde(flatten)]
    pub effect: Effect,
    pub bytes: Option<u64>,
}

// --- [RETENTION]

#[derive(Debug, Clone, Copy)]
pub struct Retention<'records> {
    pub versions: &'records BTreeMap<String, Interface> = const { &BTreeMap::new() },
    pub excluded: &'records BTreeSet<Id> = const { &BTreeSet::new() },
    pub renamed: &'records BTreeSet<Id> = const { &BTreeSet::new() },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Disposition {
    Excluded,
    Compatibility,
    Deferred { versions: NEVec<String>, hazard: Option<Hazard> },
    Relaxed,
    Dropped,
}

impl Disposition {
    const fn stays(&self) -> bool {
        match self {
            Self::Excluded | Self::Compatibility | Self::Deferred { .. } => true,
            Self::Relaxed | Self::Dropped => false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Conflict {
    #[error("declares reserved {}", _0.iter().format(", "))]
    Reserved(NEVec<String>),
    #[error("declares unsupported {}", _0.iter().format(", "))]
    Unsupported(NEVec<String>),
    #[error("cannot change {object} while {dependent} depends on it")]
    Dependent { object: Id, dependent: Id },
    #[error("holds objects that depend on each other: {}", _0.iter().format(", "))]
    Cycle(NEVec<Id>),
    #[error("declares {declared} in place of {object}, which version {} still uses", versions.iter().format(", "))]
    Occupied { object: Id, declared: Id, versions: NEVec<String> },
    #[error("keeps what the declared schema cannot live with: {}", _0.iter().format(", "))]
    Obstructed(NEVec<Obstacle>),
}

type Objects = BTreeMap<Id, Object>;

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [DIFFERENCE]

impl Catalog {
    pub fn changes(&self, declared: &Self, retention: &Retention<'_>) -> Result<Changes, Conflict> { self.changes_with(declared, retention, None) }

    pub fn remaining_changes(&self, declared: &Self, retention: &Retention<'_>, reviewed: &Changes) -> Result<Option<Changes>, Conflict> {
        let transacted = reviewed.steps.iter().filter(|step| matches!(step, Step::Transaction { .. })).flat_map(Step::statements).map(String::as_str).collect();
        Ok(self.changes_with(declared, retention, Some(&transacted))?.continuation(reviewed))
    }

    pub(crate) fn prerequisites<'schema>(&'schema self, roots: impl IntoIterator<Item = &'schema Id>, is_present: impl Fn(&Id) -> bool) -> Result<Vec<String>, Conflict> {
        let parts = parts(&self.objects);
        let own = |id: &'schema Id| parts.get(id).into_iter().flatten().copied();
        let roots = roots.into_iter().collect::<BTreeSet<_>>();
        let is_absent = |id: &&'schema Id| self.objects.contains_key(*id) && !roots.contains(*id) && !is_present(id);
        let next = |id: &'schema Id| {
            let own = own(id).filter(move |_| matches!(id.kind, Kind::Domain | Kind::Type));
            self.objects.get(id).into_iter().flat_map(Object::requirements).chain(own).filter(is_absent)
        };
        let starts = roots.iter().copied().flat_map(|id| iter::once(id).chain(own(id).filter(|part| part.kind == Kind::Default)));
        let starts = starts.filter_map(|id| self.objects.get(id)).flat_map(|object| &object.needs).filter(is_absent);
        let needed = reach(starts, next);
        let objects = &self.objects;
        let created = ordered(|id| &objects[id], const { &BTreeMap::new() }, &needed, |id| !objects[id].is_inline)?;
        Ok(created.into_iter().map(|id| objects[id].create.clone()).collect())
    }

    fn changes_with(&self, declared: &Self, retention: &Retention<'_>, reviewed: Option<&BTreeSet<&str>>) -> Result<Changes, Conflict> {
        NEVec::try_from_vec(declared.reserved.clone()).map_or(Ok(()), |schemas| Err(Conflict::Reserved(schemas)))?;
        NEVec::try_from_vec(declared.unsupported.clone()).map_or(Ok(()), |objects| Err(Conflict::Unsupported(objects)))?;
        let (live, renames) = with_declared_names(&self.objects, &declared.objects, reviewed);
        let compared = Comparison::new(&live, &declared.objects, &renames, retention)?;
        let compatibility = compared.compatibility(retention)?;
        let is_at_risk = |id: &Id, held: &Object| {
            held.loss(id.kind, None).is_some()
                || matches!(held.detail, Detail::View(_) | Detail::Policy(_) | Detail::Column(_))
                || matches!(id.kind, Kind::RowSecurity | Kind::ForcedRowSecurity)
                || held.is_inline && held.drop.is_none()
        };
        let source = compared
            .fates
            .iter()
            .filter(|(_, fate)| !matches!(fate, Fate::Extended(_)))
            .filter_map(|(&id, _)| Some((id, live.get(id)?)))
            .filter(|(id, held)| is_at_risk(id, held))
            .map(|(id, held)| (id.clone(), digest([&held.definition])));
        let steps = compared.steps(reviewed.unwrap_or(const { &BTreeSet::new() }))?;
        Ok(Changes {
            steps,
            hazards: compared.hazards(),
            dispositions: compared.dispositions.into_iter().map(|(id, disposition)| (id.clone(), disposition)).collect(),
            compatibility,
            source: source.collect(),
            target: declared.digest(),
        })
    }
}

fn parts(objects: &Objects) -> HashMap<&Id, Vec<&Id>> { objects.iter().filter_map(|(id, object)| Some((object.parent.as_ref()?, id))).into_group_map() }

// --- [GRAPH]

fn lineage<'schema>(objects: &'schema Objects, id: &'schema Id) -> impl Iterator<Item = &'schema Id> { iter::successors(Some(id), move |held| objects.get(*held)?.parent.as_ref()) }

fn reach<'schema, Next: IntoIterator<Item = &'schema Id>>(starts: impl IntoIterator<Item = &'schema Id>, next: impl Fn(&'schema Id) -> Next) -> BTreeSet<&'schema Id> {
    let mut reached = BTreeSet::new();
    let mut pending = starts.into_iter().collect::<Vec<_>>();
    while let Some(id) = pending.pop() {
        if reached.insert(id) {
            pending.extend(next(id));
        }
    }
    reached
}

fn ordered<'schema>(
    objects: impl Fn(&'schema Id) -> &'schema Object,
    recomputed: &BTreeMap<&'schema Id, BTreeSet<&'schema Id>>,
    selected: &BTreeSet<&'schema Id>,
    is_stated: impl Fn(&Id) -> bool,
) -> Result<Vec<&'schema Id>, Conflict> {
    let stating = |id: &'schema Id| {
        let lineage = iter::successors(Some(id), |held| selected.contains(*held).then(|| objects(held).parent.as_ref()).flatten());
        lineage.into_iter().find(|held| selected.contains(*held) && is_stated(held)).unwrap_or(id)
    };
    let mut graph = DiGraphMap::<_, ()>::new();
    for id in selected.iter().copied().sorted_by_key(|id| (objects(id).ordinal, *id)).rev() {
        graph.add_node(stating(id));
    }
    for &id in selected {
        let needs = objects(id).requirements().chain(recomputed.get(id).into_iter().flatten().copied());
        let needs = needs.filter(|need| selected.contains(*need)).map(|need| (stating(need), stating(id)));
        graph.extend(needs.filter(|(need, statement)| need != statement));
    }
    toposort(&graph, None).or_else(|_| {
        let cycles = tarjan_scc(&graph).into_iter().filter(|members| members.len() > 1).flatten().cloned().sorted_unstable().collect();
        NEVec::try_from_vec(cycles).map_or_else(|| Ok(Vec::new()), |cycles| Err(Conflict::Cycle(cycles)))
    })
}
