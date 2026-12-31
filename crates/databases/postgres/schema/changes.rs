use core::fmt::{self, Display, Formatter};
use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::Itertools;
use nonempty_collections::NEVec;
use petgraph::algo::{tarjan_scc, toposort};
use petgraph::graphmap::DiGraphMap;
use serde::{Deserialize, Serialize};

use self::comparison::Comparison;
use self::names::with_declared_names;
use super::catalog::{Catalog, Compatibility, Id, Interface, Kind, Object, Obstacle, Work};
use crate::hazards::Hazard;

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
mod exposures;
pub(super) mod names;
mod objects;
mod steps;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CHANGES]

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("{}", steps.iter().format("; "))]
pub struct Changes {
    pub steps: Vec<Step>,
    pub hazards: BTreeSet<Hazard>,
    pub dispositions: BTreeMap<Id, Disposition>,
    pub compatibility: BTreeMap<String, Compatibility>,
    pub target: String,
}

impl Changes {
    pub const fn is_empty(&self) -> bool { self.steps.is_empty() }

    pub fn statements(&self) -> impl Iterator<Item = &String> { self.steps.iter().flat_map(|step| &step.statements) }

    pub fn unapproved(&self, allowed: &BTreeSet<Hazard>) -> Option<NEVec<Hazard>> { NEVec::try_from_vec(self.hazards.difference(allowed).cloned().collect()) }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Step {
    pub mode: Mode,
    pub statements: Vec<String> = Vec::new(),
    pub effects: Vec<Effect> = Vec::new(),
}

impl Display for Step {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result {
        match (&self.mode, self.statements.as_slice()) {
            (Mode::Backfill { relation, columns }, _) => columns.iter().format_with("; ", |fill, out| out(&format_args!("fill {relation}.{} with {}", fill.column, fill.expression))).fmt(out),
            (Mode::Index(_), [.., last]) => last.fmt(out),
            (Mode::Alone | Mode::Index(_) | Mode::Transaction(_) | Mode::Build, statements) => statements.iter().format("; ").fmt(out),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    Alone,
    Index(Id),
    Transaction(Work),
    Build,
    Backfill { relation: String, columns: Vec<Fill> },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Fill {
    pub column: String,
    pub expression: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Effect {
    pub relation: String,
    pub blocks: Blocks = Blocks::Nothing,
    pub work: Work,
    pub bytes: Option<u64> = None,
}

impl Display for Effect {
    fn fmt(&self, out: &mut Formatter<'_>) -> fmt::Result { write!(out, "{} blocks {} {}", self.relation, self.blocks, self.work) }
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
    pub(super) const fn hazard(&self) -> Option<&Hazard> { if let Self::Deferred { hazard, .. } = self { hazard.as_ref() } else { None } }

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
    pub fn changes(&self, declared: &Self, retention: &Retention<'_>) -> Result<Changes, Conflict> {
        NEVec::try_from_vec(declared.reserved.clone()).map_or(Ok(()), |schemas| Err(Conflict::Reserved(schemas)))?;
        NEVec::try_from_vec(declared.unsupported.clone()).map_or(Ok(()), |objects| Err(Conflict::Unsupported(objects)))?;
        let (live, renames) = with_declared_names(&self.objects, &declared.objects);
        let compared = Comparison::new(&live, &declared.objects, &renames, retention)?;
        let compatibility = compared.compatibility(retention)?;
        Ok(Changes {
            steps: compared.steps()?,
            hazards: compared.hazards(),
            dispositions: compared.dispositions.into_iter().map(|(id, disposition)| (id.clone(), disposition)).collect(),
            compatibility,
            target: declared.digest(),
        })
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
}

fn parts(objects: &Objects) -> HashMap<&Id, Vec<&Id>> { objects.iter().filter_map(|(id, object)| Some((object.parent.as_ref()?, id))).into_group_map() }

// --- [GRAPH]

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
