use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::{EitherOrBoth, Itertools, chain};
use nonempty_collections::NEVec;

use super::names::Rename;
use super::objects::Generation;
use super::{Conflict, Disposition, Objects, Retention, lineage, reach};
use crate::hazards::{Hazard, HazardKind};
use crate::schema::catalog::{Alteration, Column, ColumnValue, Compatibility, Constraint, Detail, Id, IndexedKey, Interface, Kind, Object, Origin, RuleClass, Sequence, Type, View, Work};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(super) enum Fate<'schema> {
    Created,
    Extended(Vec<String>),
    Altered { release: Option<&'schema str>, statement: Option<Cow<'schema, str>>, work: Work },
    Validated,
    Rebuilt,
    Exchanged,
    Replaced,
    Dropped,
}

impl Fate<'_> {
    pub(super) const fn leaves(&self) -> bool { matches!(self, Self::Exchanged | Self::Replaced | Self::Dropped) }

    pub(super) const fn arrives(&self) -> bool { matches!(self, Self::Created | Self::Exchanged | Self::Replaced) }
}

impl<'schema> From<&'schema Alteration> for Fate<'schema> {
    fn from(alteration: &'schema Alteration) -> Self { Self::Altered { release: None, statement: Some(Cow::Borrowed(alteration.statement.as_str())), work: alteration.work } }
}

pub(super) struct Comparison<'schema> {
    pub(super) live: &'schema Objects,
    pub(super) declared: &'schema Objects,
    pub(super) renames: &'schema [Rename],
    pub(super) dependents: HashMap<&'schema Id, Vec<&'schema Id>>,
    pub(super) dispositions: BTreeMap<&'schema Id, Disposition>,
    pub(super) fates: BTreeMap<&'schema Id, Fate<'schema>>,
    pub(super) recomputed: BTreeMap<&'schema Id, BTreeSet<&'schema Id>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FATES]

impl Object {
    fn fate<'schema>(&'schema self, declared: &'schema Self) -> Option<Fate<'schema>> {
        let altered = || self.alter.as_ref().zip(declared.alter.as_ref()).filter(|(held, alteration)| held.within == alteration.within).map(|(_, alteration)| Fate::from(alteration));
        let differs = self.definition != declared.definition;
        let fate = match (&self.detail, &declared.detail) {
            (Detail::Column(held), Detail::Column(column))
                if let Some(ColumnValue::Stored { drop_expression }) = &held.value
                    && !declared.is_generated() =>
            {
                let alteration = declared.alter.as_ref().filter(|_| held.data_type != column.data_type);
                Some(Fate::Altered {
                    release: Some(drop_expression),
                    statement: alteration.map(|alteration| Cow::Borrowed(alteration.statement.as_str())),
                    work: alteration.map_or_default(|alteration| alteration.work),
                })
            }
            (Detail::Type(Type::Enum { labels: held, .. }), Detail::Type(Type::Enum { labels, add })) if differs => extension(held, labels, add).map(Fate::Extended),
            (Detail::Sequence(held), Detail::Sequence(sequence)) if differs => declared.alter.as_ref().map(|alteration| Fate::Altered {
                release: None,
                statement: Some(if held.is_unused || held.passes(sequence) { format!("{} RESTART", alteration.statement).into() } else { alteration.statement.as_str().into() }),
                work: Work::Definition,
            }),
            (Detail::View(held), Detail::View(view)) if differs => altered().filter(|_| {
                iter::zip(&held.columns, &view.columns).all(|(held, column)| (&held.name, &held.data_type) == (&column.name, &column.data_type)) && held.columns.len() <= view.columns.len()
            }),
            (Detail::Routine(held), Detail::Routine(routine)) if differs => altered().filter(|_| held.defaults <= routine.defaults),
            (Detail::Constraint(_), Detail::Constraint(_)) if !differs => return (!self.is_finished() && declared.is_finished()).then_some(Fate::Validated),
            (Detail::Index(_), Detail::Index(_)) if !differs => return (!self.is_finished() && declared.is_finished()).then_some(Fate::Rebuilt),
            _ if differs => altered(),
            _ => return None,
        };
        Some(fate.unwrap_or(Fate::Replaced))
    }
}

fn extension(held: &[String], labels: &[String], add: &str) -> Option<Vec<String>> {
    let is_kept = !held.is_empty() && labels.iter().filter(|label| held.contains(label)).eq(held);
    let first = held.first().map(|label| format!("BEFORE {label}"));
    let places = first.into_iter().chain(labels.iter().map(|label| format!("AFTER {label}")));
    let added = iter::zip(labels, places).filter(|(label, _)| !held.contains(label)).map(|(label, place)| format!("{add}{label} {place}"));
    is_kept.then(|| added.collect())
}

// --- [COMPARISON]

impl<'schema> Comparison<'schema> {
    pub(super) fn new(live: &'schema Objects, declared: &'schema Objects, renames: &'schema [Rename], retention: &Retention<'_>) -> Result<Self, Conflict> {
        let dependents = live.iter().flat_map(|(id, held)| held.requirements().map(move |need| (need, id))).into_group_map();
        let mut compared = Self { live, declared, renames, dependents, dispositions: BTreeMap::new(), fates: BTreeMap::new(), recomputed: BTreeMap::new() };
        compared.dispositions = compared.dispositions(retention)?;
        let differing = live.iter().merge_join_by(declared, |(held, _), (declared, _)| held.cmp(declared)).filter_map(|entry| match entry {
            EitherOrBoth::Left((id, _)) => compared.dispositions.get(id).filter(|disposition| !disposition.stays()).map(|_| (id, Fate::Dropped)),
            EitherOrBoth::Right((id, object)) => (object.origin == Origin::Declared).then_some((id, Fate::Created)),
            EitherOrBoth::Both((id, held), (_, object)) => (held.is_declared(declared) && object.origin == Origin::Declared).then(|| held.fate(object)).flatten().map(|fate| (id, fate)),
        });
        compared.fates = differing.collect();
        compared.recompute()?;
        compared.replace_dependents()?;
        let exchanged = compared.fates.iter().filter(|(id, fate)| matches!(fate, Fate::Replaced) && compared.is_exchanged(id)).map(|(&id, _)| (id, Fate::Exchanged)).collect::<Vec<_>>();
        compared.fates.extend(exchanged);
        Ok(compared)
    }

    fn dispositions(&self, retention: &Retention<'_>) -> Result<BTreeMap<&'schema Id, Disposition>, Conflict> {
        let (live, declared) = (self.live, self.declared);
        let prepared = declared.iter().filter_map(|(id, object)| self.preparation(id, object));
        let prepared = prepared.filter(|(id, definition)| live.get(id).is_some_and(|held| held.definition == *definition)).map(|(id, _)| id).collect::<BTreeSet<_>>();
        let lacking = live
            .iter()
            .filter(|(id, held)| !declared.contains_key(*id) && held.is_declared(declared) && !lineage(live, id).any(|held| prepared.contains(held)))
            .map(|(id, _)| id)
            .collect::<BTreeSet<_>>();
        let next = |id: &'schema Id| {
            let parts = self.dependents.get(id).into_iter().flatten().copied().filter(move |part| live[*part].parent.as_ref() == Some(id) || id.kind == Kind::Column && part.kind.is_part_of_columns());
            live[id].requirements().chain(live[id].links()).chain(parts).filter(|id| lacking.contains(*id))
        };
        let starting = |is_start: &dyn Fn(&Id) -> bool| reach(lacking.iter().copied().filter(|id| is_start(id)), next);
        let excluded = starting(&|id| lineage(live, id).any(|held| retention.excluded.contains(held)));
        let compatible = starting(&|id| retention.renamed.contains(id));
        let versions = retention.versions.iter().flat_map(|(version, interface)| starting(&|id| interface.names(id)).into_iter().map(move |id| (id, version.clone()))).into_group_map();
        let is_relaxed = |id: &Id| {
            let held = &live[id];
            let refuses = held.rule.as_ref().filter(|rule| rule.is_enforced() && rule.rejects_null);
            let is_open = |column: &Id| versions.contains_key(column) && !compatible.contains(column) && live[column].parent.as_ref().is_some_and(|table| declared.contains_key(table));
            let is_filled = |column: &Id| live[column].column().is_some_and(|column| column.value.is_some());
            refuses.is_some_and(|rule| held.requirements().any(|need| need.kind == Kind::Column && is_open(need) && !(rule.class == RuleClass::NotNull && is_filled(need))))
        };
        let disposed = lacking.iter().map(|&id| {
            let disposition = match versions.get(id).cloned().and_then(NEVec::try_from_vec) {
                _ if excluded.contains(id) => Disposition::Excluded,
                _ if compatible.contains(id) => Disposition::Compatibility,
                Some(_) if is_relaxed(id) => Disposition::Relaxed,
                Some(versions) => {
                    let occupied = declared.keys().find(|other| id.kind.shares_names() && other.kind.shares_names() && other.path == id.path);
                    occupied.map_or(Ok(()), |other| Err(Conflict::Occupied { object: id.clone(), declared: other.clone(), versions: versions.clone() }))?;
                    Disposition::Deferred { versions, hazard: None }
                }
                None => Disposition::Dropped,
            };
            Ok((id, disposition))
        });
        let disposed = disposed.collect::<Result<BTreeMap<_, _>, _>>()?;
        let is_leaving = |id: &Id| disposed.get(id).is_some_and(|disposition| !matches!(disposition, Disposition::Excluded | Disposition::Compatibility));
        let hazards = disposed.keys().filter_map(|&id| Some((id, self.loss(id, is_leaving)?))).collect::<BTreeMap<_, _>>();
        let disposed = disposed.into_iter().map(|(id, disposition)| match disposition {
            Disposition::Deferred { versions, .. } => (id, Disposition::Deferred { versions, hazard: hazards.get(id).cloned() }),
            other => (id, other),
        });
        Ok(disposed.collect())
    }

    pub(super) fn preparation(&self, id: &Id, object: &Object) -> Option<(Id, String)> {
        match &object.detail {
            Detail::View(View { is_online: true, .. }) => Some((object.beside(id), object.definition.clone())),
            Detail::Constraint(Constraint { is_online: true, key: Some(IndexedKey { index, .. }), .. }) => {
                let name = self.live.get(id).map_or_else(|| index.name.clone(), |_| index.temporary_name(Generation::Next));
                Some((index.id(&name), index.definition()))
            }
            _ => None,
        }
    }

    fn recompute(&mut self) -> Result<(), Conflict> {
        let (live, declared) = (self.live, self.declared);
        let body = |object: Option<&'schema Object>| if let Detail::Routine(routine) = &object?.detail { Some(routine.body.as_str()) } else { None };
        let changed = self.fates.iter().filter(|(id, fate)| matches!(fate, Fate::Altered { .. }) && body(live.get(**id)) != body(declared.get(**id))).map(|(id, _)| *id);
        let dependents = |id: &'schema Id| self.dependents.get(id).into_iter().flatten().copied();
        let results = changed.flat_map(|routine| {
            let callers = reach([routine], |id| dependents(id).filter(|caller| matches!(caller.kind, Kind::Routine | Kind::Aggregate)));
            callers.into_iter().flat_map(dependents).map(move |result| (routine, result))
        });
        let recomputed = results.filter(|(_, result)| !self.is_inherited(&live[*result])).map(|(routine, result)| {
            let is_stored = |column: &Id| live.get(column).is_some_and(Object::is_stored);
            let fate = match (result.kind, self.wanted(result)) {
                (Kind::Table, _) => return Err(Conflict::Dependent { object: routine.clone(), dependent: result.clone() }),
                (Kind::Index | Kind::Constraint, Some(_)) => Some(Fate::Replaced),
                (Kind::Default, Some(Object { alter: Some(alteration), .. })) if live[result].parent.as_ref().is_some_and(is_stored) => Some(Fate::from(alteration)),
                _ => None,
            };
            Ok(fate.map(|fate| (routine, result, fate)))
        });
        for (routine, result, fate) in recomputed.filter_map(Result::transpose).collect::<Result<Vec<_>, _>>()? {
            self.recomputed.entry(result).or_default().insert(routine);
            if !self.leaves(result) && (fate.leaves() || !self.fates.contains_key(result)) {
                self.fates.insert(result, fate);
            }
        }
        Ok(())
    }

    fn replace_dependents(&mut self) -> Result<(), Conflict> {
        let live = self.live;
        let mut disturbed = self.fates.keys().copied().filter(|id| self.leaves(id) || self.converts(id)).collect::<Vec<_>>();
        while let Some(id) = disturbed.pop() {
            let replaced = self.dependents.get(id).into_iter().flatten().filter_map(|&dependent| self.disturbed(id, dependent)).collect::<Vec<_>>();
            for dependent in replaced {
                let held = &live[dependent];
                let is_within = held.parent.as_ref() == Some(id);
                if held.origin == Origin::Managed || !is_within && (held.loss(dependent.kind, self.wanted(dependent)).is_some() || held.drop.is_none()) {
                    return Err(Conflict::Dependent { object: id.clone(), dependent: dependent.clone() });
                }
                self.fates.insert(dependent, if self.wanted(dependent).is_some() { Fate::Replaced } else { Fate::Dropped });
                disturbed.push(dependent);
            }
        }
        Ok(())
    }

    fn disturbed(&self, id: &'schema Id, dependent: &'schema Id) -> Option<&'schema Id> {
        let live = self.live;
        let is_computed = |column: &&Id| dependent.kind == Kind::Default && self.converts(id) && live.get(*column).is_some_and(Object::is_generated);
        let computed = live[dependent].parent.as_ref().filter(is_computed);
        let is_released = match computed {
            Some(column) => column == id || matches!(self.fates.get(column), Some(Fate::Altered { release: Some(_), .. })),
            None => self.converts(dependent) && !self.declared[dependent].needs.contains(id),
        };
        let dependent = computed.unwrap_or(dependent);
        let is_rebuilt = dependent.kind.is_rebuilt_with_columns() && !self.leaves(id);
        (!self.leaves(dependent) && !self.is_inherited(&live[dependent]) && !is_released && !is_rebuilt).then_some(dependent)
    }

    fn is_exchanged(&self, id: &Id) -> bool {
        self.live.get(id).zip(self.declared.get(id)).is_some_and(|(held, object)| {
            let needed = reach(object.requirements(), |id| self.declared.get(id).into_iter().flat_map(Object::requirements));
            self.preparation(id, object).is_some() && held.definition != object.definition && !needed.iter().any(|need| self.fates.contains_key(need))
        })
    }

    // --- [QUESTIONS]

    pub(super) fn wanted(&self, id: &Id) -> Option<&'schema Object> { self.declared.get(id).or_else(|| self.stays(id).then(|| self.live.get(id)).flatten()) }

    pub(super) fn stays(&self, id: &Id) -> bool { self.dispositions.get(id).is_some_and(Disposition::stays) }

    pub(super) fn leaves(&self, id: &Id) -> bool { self.fates.get(id).is_some_and(Fate::leaves) }

    pub(super) fn arrives(&self, id: &Id) -> bool { self.fates.get(id).is_some_and(Fate::arrives) }

    fn is_inherited(&self, held: &Object) -> bool { matches!(held.origin, Origin::Inherited(_)) && !held.is_declared(self.declared) }

    pub(super) fn converts(&self, id: &Id) -> bool { matches!(id.kind, Kind::Column | Kind::Attribute) && matches!(self.fates.get(id), Some(Fate::Altered { statement: Some(_), .. })) }

    fn loss(&self, id: &Id, is_leaving: impl Fn(&Id) -> bool) -> Option<Hazard> {
        let held = &self.live[id];
        let owner = if let Detail::Sequence(Sequence { owner, .. }) = &held.detail { owner.as_ref() } else { None };
        let is_within = [held.parent.as_ref(), owner].into_iter().flatten().any(|holder| lineage(self.live, holder).any(&is_leaving));
        held.loss(id.kind, self.wanted(id)).filter(|_| !is_within).map(|kind| Hazard { kind, path: id.path.clone() })
    }

    pub(super) fn relation(&self, id: &'schema Id) -> Option<&'schema str> {
        let holds_rows = |held: &&'schema Id| matches!(held.kind, Kind::Table | Kind::MaterializedView);
        let objects = [self.declared, self.live].into_iter().find(|objects| objects.contains_key(id))?;
        lineage(objects, id).find(holds_rows).map(|table| table.path.as_str())
    }

    // --- [HAZARDS]

    pub(super) fn hazards(&self) -> BTreeSet<Hazard> {
        let lost = self.fates.iter().filter_map(|(&id, fate)| match fate {
            Fate::Altered { statement: Some(_), .. } => {
                let restarts = match (&self.live.get(id)?.detail, &self.declared.get(id)?.detail) {
                    (Detail::Sequence(held), Detail::Sequence(sequence)) => held.passes(sequence).then_some(HazardKind::RestartSequence),
                    _ => None,
                };
                let kind = self.converts(id).then_some(HazardKind::AlterColumnType).or(restarts)?;
                Some(Hazard { kind, path: id.path.clone() })
            }
            Fate::Exchanged | Fate::Replaced | Fate::Dropped if self.live.contains_key(id) => self.loss(id, |held| self.leaves(held)),
            Fate::Created | Fate::Extended(_) | Fate::Altered { .. } | Fate::Validated | Fate::Rebuilt | Fate::Exchanged | Fate::Replaced | Fate::Dropped => None,
        });
        let deferred = self.dispositions.values().filter_map(|disposition| if let Disposition::Deferred { hazard, .. } = disposition { hazard.clone() } else { None });
        chain!(lost, deferred, self.exposures()).collect()
    }

    // --- [VERSIONS]

    pub(super) fn compatibility(&self, retention: &Retention<'_>) -> Result<BTreeMap<String, Compatibility>, Conflict> {
        let is_relaxed = |id: &Id| {
            self.dependents
                .get(id)
                .into_iter()
                .flatten()
                .any(|part| self.dispositions.get(*part) == Some(&Disposition::Relaxed) && self.live[*part].rule.as_ref().is_some_and(|rule| rule.class == RuleClass::NotNull))
        };
        let kept = self.live.iter().filter(|(id, _)| self.stays(id));
        let kept = kept.map(|(id, held)| match held.column().filter(|_| is_relaxed(id)) {
            Some(column) => (id.clone(), Object { detail: Detail::Column(Column { is_not_null: false, ..column.clone() }), ..held.clone() }),
            None => (id.clone(), held.clone()),
        });
        let kept = kept.collect::<Objects>();
        let left = Interface::new(self.declared.iter().chain(&kept));
        if self.dispositions.values().any(Disposition::stays)
            && let Compatibility::Incompatible(obstacles) = Interface::new(self.declared.iter()).compatibility(&left, retention.renamed)
        {
            return Err(Conflict::Obstructed(obstacles));
        }
        Ok(retention.versions.iter().map(|(version, interface)| (version.clone(), interface.compatibility(&left, retention.renamed))).collect())
    }
}
