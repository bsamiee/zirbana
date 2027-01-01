use core::fmt::{self, Display, Formatter};
use core::iter;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{Itertools, chain};
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use self::comparison::Comparison;
use self::names::with_declared_names;
use super::catalog::{Catalog, Column, ColumnValue, Compatibility, Detail, Id, Interface, Kind, Object, Obstacle, Origin, RuleClass, Sequence, Work, lineage};
use crate::hazards::Hazard;

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
pub(crate) mod names;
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
    Transaction(Option<Work>),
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

// --- [LIVE_SCHEMA]

struct Live<'schema> {
    objects: &'schema BTreeMap<Id, Object>,
    dependents: HashMap<&'schema Id, Vec<&'schema Id>>,
    copies: HashMap<&'schema Id, Vec<&'schema Id>>,
}

impl<'schema> Live<'schema> {
    fn new(objects: &'schema BTreeMap<Id, Object>) -> Self {
        let copied = objects.iter().flat_map(|(id, held)| held.givers().map(move |giver| (giver, id)));
        Self { objects, dependents: dependents(objects.iter()), copies: copied.into_group_map() }
    }

    fn dependents(&self, id: &Id) -> impl Iterator<Item = &'schema Id> { self.dependents.get(id).into_iter().flatten().copied() }

    fn loss(&self, id: &Id, desired: Option<&Object>, is_leaving: impl Fn(&Id) -> bool) -> Option<Hazard> {
        let held = self.objects.get(id)?;
        let is_computed = |object: &Object| object.column().is_some_and(Column::is_computed);
        let owner = if let Detail::Sequence(Sequence { owner, .. }) = &held.detail { owner.as_ref() } else { None };
        let is_within = || chain!(&held.parent, owner).any(|holder| lineage(|id| self.objects.get(id), holder).any(&is_leaving));
        let loss = held.loss.filter(|_| !(is_within() || is_computed(held) && desired.is_some_and(is_computed)));
        loss.map(|kind| Hazard { kind, path: id.path.clone() })
    }

    fn dispositions(&self, declared: &BTreeMap<Id, Object>, retention: &Retention<'_>) -> Result<BTreeMap<&'schema Id, Disposition>, Conflict> {
        let objects = self.objects;
        let is_lacking = |id: &Id, held: &Object| !declared.contains_key(id) && held.is_declared(|link| declared.contains_key(link));
        let lacking = objects.iter().filter(|(id, held)| is_lacking(id, held)).map(|(id, _)| id).collect::<BTreeSet<_>>();
        let next = |id: &'schema Id| {
            let is_part = move |part: &&Id| objects[*part].parent.as_ref() == Some(id) || id.kind == Kind::Column && part.kind.follows_columns();
            let copies = reach([id], |held| self.copies.get(held).into_iter().flatten().copied().filter(|copy| copy.kind == Kind::Column && !lacking.contains(copy)));
            let defaults = copies.into_iter().flat_map(|copy| self.dependents(copy).filter(move |part| part.kind == Kind::Default && objects[*part].parent.as_ref() == Some(copy)));
            chain!(objects[id].requirements(), objects[id].inherited().map(|(link, _)| link), self.dependents(id).filter(is_part), defaults).filter(|id| lacking.contains(*id))
        };
        let starting = |is_start: &dyn Fn(&Id) -> bool| reach(lacking.iter().copied().filter(|id| is_start(id)), next);
        let excluded = starting(&|id| lineage(|id| objects.get(id), id).any(|held| retention.excluded.contains(held)));
        let compatible = starting(&|id| retention.renamed.contains(id));
        let versions = retention.versions.iter().flat_map(|(version, interface)| starting(&|id| interface.names(id)).into_iter().map(move |id| (id, version.clone()))).into_group_map();

        let is_relaxed = |id: &Id| {
            let is_open = |column: &Id| versions.contains_key(column) && !compatible.contains(column) && objects[column].parent.as_ref().is_some_and(|table| declared.contains_key(table));
            let is_filled = |column: &Id| objects[column].column().is_some_and(|column| column.value != ColumnValue::Absent);
            let refuses = objects[id].rule().filter(|rule| rule.rejects_null);
            refuses.is_some_and(|rule| objects[id].requirements().any(|need| need.kind == Kind::Column && is_open(need) && !(rule.class == RuleClass::NotNull && is_filled(need))))
        };
        let names = declared.iter().filter_map(|(id, object)| Some((object.name.as_deref()?, id))).collect::<BTreeMap<_, _>>();
        let is_leaving = |id: &Id| lacking.contains(id) && !excluded.contains(id) && !compatible.contains(id);
        let disposed = lacking.iter().map(|&id| {
            let disposition = match versions.get(id).cloned().and_then(NEVec::try_from_vec) {
                _ if excluded.contains(id) => Disposition::Excluded,
                _ if compatible.contains(id) => Disposition::Compatibility,
                Some(_) if is_relaxed(id) => Disposition::Relaxed,
                Some(versions) => match objects[id].name.as_deref().and_then(|name| names.get(name)) {
                    Some(&rival) => return Err(Conflict::Occupied { object: id.clone(), declared: rival.clone(), versions }),
                    None => Disposition::Deferred { versions, hazard: self.loss(id, None, is_leaving) },
                },
                None => Disposition::Dropped,
            };
            Ok((id, disposition))
        });
        disposed.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBJECTS]

impl Kind {
    const fn follows_columns(self) -> bool {
        matches!(self, Self::Identity | Self::Constraint | Self::Index | Self::Statistics | Self::SequenceOwner | Self::Property | Self::Comment | Self::SecurityLabel)
    }
}

impl Object {
    fn inherited(&self) -> impl Iterator<Item = (&Id, &Id)> {
        let sources = if let Origin::Inherited(sources) = &self.origin { Some(sources) } else { None };
        sources.into_iter().flatten()
    }

    fn givers(&self) -> impl Iterator<Item = &Id> {
        let table = self.parent.as_ref().filter(|_| matches!(self.origin, Origin::Inherited(_)));
        self.inherited().map(|(_, source)| source).chain(table)
    }

    fn is_declared(&self, is_link: impl Fn(&Id) -> bool) -> bool {
        match &self.origin {
            Origin::Declared => true,
            Origin::Inherited(sources) => !sources.is_empty() && !sources.keys().any(is_link),
            Origin::Managed => false,
        }
    }
}

// --- [DIFFERENCE]

impl Catalog {
    pub fn changes(&self, declared: &Self, retention: &Retention<'_>) -> Result<Changes, Conflict> {
        NEVec::try_from_vec(declared.reserved.clone()).map_or(Ok(()), |schemas| Err(Conflict::Reserved(schemas)))?;
        NEVec::try_from_vec(declared.unsupported.clone()).map_or(Ok(()), |objects| Err(Conflict::Unsupported(objects)))?;
        let live = with_declared_names(&self.objects, &declared.objects);
        let live = Live::new(&live);
        let dispositions = live.dispositions(&declared.objects, retention)?;
        let kept = dispositions.iter().filter(|(_, disposition)| !matches!(disposition, Disposition::Relaxed | Disposition::Dropped)).filter_map(|(&id, _)| live.objects.get_key_value(id));
        let desired = declared.objects.iter().chain(kept).collect::<BTreeMap<_, _>>();
        let left = Interface::new(desired.iter().map(|(&id, &object)| (id, object)), retention.renamed.clone());
        if let Compatibility::Incompatible(obstacles) = declared.interface().compatibility(&left) {
            return Err(Conflict::Obstructed(obstacles));
        }
        let compatibility = retention.versions.iter().map(|(version, interface)| (version.clone(), interface.compatibility(&left))).collect();
        let compared = Comparison::new(&live, &desired, dispositions)?;
        Ok(Changes {
            steps: compared.steps()?,
            hazards: compared.hazards(),
            dispositions: compared.dispositions.into_iter().map(|(id, disposition)| (id.clone(), disposition)).collect(),
            compatibility,
            target: declared.digest(),
        })
    }

    pub(crate) fn prerequisites<'schema>(&'schema self, roots: impl IntoIterator<Item = &'schema Id>, is_present: impl Fn(&Id) -> bool) -> Result<Vec<String>, Conflict> {
        let parts = self.objects.iter().filter_map(|(id, object)| Some((object.parent.as_ref()?, id))).into_group_map();
        let own = |id: &'schema Id| parts.get(id).into_iter().flatten().copied();
        let roots = roots.into_iter().collect::<BTreeSet<_>>();
        let is_absent = |id: &&'schema Id| self.objects.contains_key(*id) && !roots.contains(*id) && !is_present(id);
        let next = |id: &'schema Id| {
            let own = own(id).filter(move |_| matches!(id.kind, Kind::Domain | Kind::Type));
            self.objects.get(id).into_iter().flat_map(Object::requirements).chain(own).filter(is_absent)
        };
        let starts = roots.iter().copied().flat_map(|id| iter::once(id).chain(own(id).filter(|part| part.kind == Kind::Default)));
        let starts = starts.filter_map(|id| self.objects.get(id)).flat_map(|object| &object.needs).filter(is_absent);
        let needed = reach(starts, next).into_iter().filter_map(|id| Some((id.clone(), self.objects.get(id)?.clone())));
        Self { objects: needed.collect(), ..Self::default() }.creation()
    }

    pub(crate) fn creation(&self) -> Result<Vec<String>, Conflict> { Ok(Self::default().changes(self, &Retention { .. })?.statements().cloned().collect()) }
}

pub(super) fn reach<Node: Copy + Ord, Next: IntoIterator<Item = Node>>(starts: impl IntoIterator<Item = Node>, next: impl Fn(Node) -> Next) -> BTreeSet<Node> {
    let mut reached = BTreeSet::new();
    let mut pending = starts.into_iter().collect::<Vec<_>>();
    while let Some(node) = pending.pop() {
        if reached.insert(node) {
            pending.extend(next(node));
        }
    }
    reached
}

fn dependents<'schema>(objects: impl Iterator<Item = (&'schema Id, &'schema Object)>) -> HashMap<&'schema Id, Vec<&'schema Id>> {
    objects.flat_map(|(id, object)| object.requirements().map(move |need| (need, id))).into_group_map()
}
