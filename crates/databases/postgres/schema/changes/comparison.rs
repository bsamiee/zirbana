use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{EitherOrBoth, Itertools, chain};

use super::{Conflict, Disposition, Live, reach};
use crate::hazards::{Hazard, HazardKind};
use crate::schema::catalog::{Alteration, Detail, Id, Kind, Object, Origin, Sequence, Type, Work, lineage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Change<'schema> {
    Altered { statements: Vec<Cow<'schema, str>>, work: Work },
    Validated,
    Exchanged,
    Prepared,
}

impl<'schema> From<&'schema Alteration> for Change<'schema> {
    fn from(alteration: &'schema Alteration) -> Self { Self::Altered { statements: vec![alteration.statement.as_str().into()], work: alteration.work } }
}

pub(super) struct Comparison<'schema> {
    pub(super) live: &'schema Live<'schema>,
    pub(super) desired: &'schema BTreeMap<&'schema Id, &'schema Object>,
    pub(super) dispositions: BTreeMap<&'schema Id, Disposition>,
    pub(super) changes: BTreeMap<&'schema Id, Change<'schema>>,
    pub(super) recomputed: BTreeSet<(&'schema Id, &'schema Id)>,
    pub(super) taken: BTreeMap<&'schema Id, &'schema Id>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBJECTS]

impl Sequence {
    fn passes(&self, desired: &Self) -> bool {
        let [least, most] = desired.bounds;
        self.position.is_some_and(|position| !(least..=most).contains(&position))
    }
}

impl Object {
    fn change<'schema>(&'schema self, kind: Kind, desired: &'schema Self) -> Option<Change<'schema>> {
        let alteration = desired.alter.as_ref().filter(|alteration| self.alter.as_ref().is_some_and(|held| alteration.within.starts_with(&held.within)));
        let renaming = self.renaming.as_deref().map(Cow::Borrowed);
        let is_restarted = matches!((&self.detail, &desired.detail), (Detail::Sequence(held), Detail::Sequence(sequence)) if held.is_unused || held.passes(sequence));
        match (&self.detail, &desired.detail) {
            _ if self.definition == desired.definition => {
                let finished = if kind == Kind::Index { Change::Exchanged } else { Change::Validated };
                let renamed = renaming.map(|statement| Change::Altered { statements: vec![statement], work: Work::Definition });
                (self.is_unfinished && !desired.is_unfinished).then_some(finished).or(renamed)
            }
            (Detail::Type(Type::Enum(held)), Detail::Type(Type::Enum(labels))) if !held.is_empty() && labels.iter().filter(|label| held.contains(label)).eq(held) => None,
            _ => Some(alteration.map_or(Change::Exchanged, |Alteration { statement, work, .. }| {
                let statement = if is_restarted { format!("{statement} RESTART").into() } else { Cow::from(statement) };
                Change::Altered { statements: renaming.into_iter().chain([statement]).collect(), work: *work }
            })),
        }
    }

    const fn is_made_with_its_parent(&self) -> bool { self.is_inline && self.create.is_none() }
}

// --- [CHANGES]

impl<'schema> Comparison<'schema> {
    pub(super) fn new(live: &'schema Live<'schema>, desired: &'schema BTreeMap<&'schema Id, &'schema Object>, dispositions: BTreeMap<&'schema Id, Disposition>) -> Result<Self, Conflict> {
        let differing = live.objects.iter().merge_join_by(desired, |(held, _), (id, _)| (*held).cmp(id)).filter_map(|entry| match entry {
            EitherOrBoth::Left((id, _)) => matches!(dispositions.get(id), Some(Disposition::Relaxed | Disposition::Dropped)).then_some((id, Change::Exchanged)),
            EitherOrBoth::Right((&id, object)) => object.is_declared(|link| live.objects.contains_key(link)).then_some((id, Change::Exchanged)),
            EitherOrBoth::Both((id, held), (_, object)) => {
                let is_taken_over = held.origin == Origin::Declared && object.inherited().next().is_some();
                let is_compared = held.origin != Origin::Managed && (is_taken_over || object.is_declared(|link| live.objects.contains_key(link)));
                is_compared.then(|| held.change(id.kind, object)).flatten().map(|change| (id, change))
            }
        });
        let differing = differing.collect::<Vec<_>>();
        let mut compared = Self { live, desired, dispositions, changes: BTreeMap::new(), recomputed: BTreeSet::new(), taken: BTreeMap::new() };
        for (id, change) in differing {
            compared.mark(id, change);
        }
        compared.recompute()?;
        compared.exchange_dependents()?;
        compared.prepare();
        Ok(compared)
    }

    fn mark(&mut self, id: &'schema Id, change: Change<'schema>) {
        let (held, desired) = (self.live.objects.get(id), self.desired.get(id).copied());
        let is_bound = held.is_some_and(|held| held.is_inline && held.drop.is_none()) || desired.is_some_and(Object::is_made_with_its_parent);
        let parent = desired.or(held).and_then(|object| object.parent.as_ref()).filter(|_| is_bound && change == Change::Exchanged);
        self.changes.insert(id, change);
        if let Some(parent) = parent {
            self.mark(parent, Change::Exchanged);
        }
    }

    fn recompute(&mut self) -> Result<(), Conflict> {
        let (live, desired) = (self.live, self.desired);
        let body = |object: Option<&'schema Object>| if let Detail::Routine(routine) = &object?.detail { Some(routine.body.as_str()) } else { None };
        let is_changed = |id: &Id, change: &Change<'_>| matches!(change, Change::Altered { .. }) && body(live.objects.get(id)) != body(desired.get(id).copied());
        let results = self.changes.iter().filter(|(id, change)| is_changed(id, change)).flat_map(|(&routine, _)| {
            let callers = reach([routine], |id| live.dependents(id).filter(|caller| matches!(caller.kind, Kind::Routine | Kind::Aggregate)));
            callers.into_iter().flat_map(|caller| live.dependents(caller)).map(move |result| (routine, result))
        });
        let recomputed = results.filter(|(_, result)| !self.is_inherited(result)).filter_map(|(routine, result)| {
            let change = match (result.kind, desired.get(result)) {
                (Kind::Table, _) => Err(Conflict::Dependent { object: routine.clone(), dependent: result.clone() }),
                (Kind::Index | Kind::Constraint, Some(_)) => Ok(Change::Exchanged),
                (Kind::Default, Some(Object { is_inline: true, alter: Some(alteration @ Alteration { work: Work::Rewrite, .. }), .. })) => Ok(Change::from(alteration)),
                _ => return None,
            };
            Some(change.map(|change| (routine, result, change)))
        });
        for (routine, result, change) in recomputed.collect::<Result<Vec<_>, _>>()? {
            self.recomputed.insert((routine, result));
            if !self.leaves(result) && (change == Change::Exchanged || !self.changes.contains_key(result)) {
                self.mark(result, change);
            }
        }
        Ok(())
    }

    fn exchange_dependents(&mut self) -> Result<(), Conflict> {
        let live = self.live;
        let started = self.changes.keys().copied().filter(|id| self.leaves(id) || self.converts(id));
        let mut pending = started.map(|id| (id, self.converts(id).then_some(id))).collect::<Vec<_>>();
        while let Some((id, converted)) = pending.pop() {
            for (copy, is_exchanged) in self.copies(id, converted) {
                self.changes.extend(is_exchanged.then_some((copy, Change::Exchanged)));
                pending.push((copy, converted));
            }
            if let Some(cause) = converted {
                let carried = live.dependents(id).filter(|dependent| dependent.kind.follows_columns() && !self.leaves(dependent)).collect::<Vec<_>>();
                pending.extend(carried.iter().filter(|dependent| dependent.kind == Kind::Index).map(|&index| (index, converted)));
                for dependent in carried {
                    if let Some(Object { is_reset: true, alter: Some(alteration), .. }) = self.desired.get(dependent) {
                        self.recomputed.insert((cause, dependent));
                        self.changes.entry(dependent).or_insert_with(|| Change::from(alteration));
                    }
                }
            }
            let disturbed = live.dependents(id).filter_map(|dependent| self.disturbed(id, dependent, converted)).collect::<Vec<_>>();
            for dependent in disturbed {
                let held = &live.objects[dependent];
                let is_lost = || live.loss(dependent, self.desired.get(dependent).copied(), |_| false).is_some();
                if held.origin == Origin::Managed || held.parent.as_ref() != Some(id) && is_lost() {
                    return Err(Conflict::Dependent { object: id.clone(), dependent: dependent.clone() });
                }
                self.changes.insert(dependent, Change::Exchanged);
                pending.push((dependent, None));
            }
        }
        Ok(())
    }

    fn copies(&self, id: &Id, converted: Option<&Id>) -> Vec<(&'schema Id, bool)> {
        let copies = self.live.copies.get(id).into_iter().flatten().copied().filter(|copy| self.is_inherited(copy));
        let followed = copies.filter_map(|copy| {
            let (held, object) = (&self.live.objects[copy], self.desired.get(copy));
            let Some((link, _)) = held.inherited().find(|(_, source)| converted.is_none() && *source == id) else { return Some((copy, false)) };
            let is_own = object.is_some_and(|object| object.origin == Origin::Declared);
            let is_separate = link.kind == Kind::Inheritance;
            let stays = is_separate && (is_own || copy.kind != Kind::Column && object.is_some_and(|object| object.definition == held.definition));
            let is_last = !self.leaves(copy) && held.inherited().all(|(_, source)| source == id || self.leaves(source));
            (is_last && !stays).then_some((copy, is_separate || is_own))
        });
        followed.collect()
    }

    fn disturbed(&self, id: &Id, dependent: &'schema Id, converted: Option<&Id>) -> Option<&'schema Id> {
        let desired = self.desired.get(dependent);
        let holder = self.live.objects[dependent].parent.as_ref().filter(|parent| desired.is_some_and(|object| object.is_made_with_its_parent()) && !self.leaves(parent));
        let is_released = self.converts(dependent) && desired.is_some_and(|object| !object.needs.contains(id));
        let is_carried = dependent.kind.follows_columns() && converted.is_some();
        let disturbed = holder.unwrap_or(dependent);
        (disturbed != id && !self.leaves(disturbed) && !self.is_inherited(disturbed) && !is_released && !is_carried).then_some(disturbed)
    }

    // --- [PREPARATION]

    fn prepare(&mut self) {
        let prepared = self.changes.iter().filter(|(id, change)| **change == Change::Exchanged && self.is_prepared(id)).map(|(&id, _)| id).collect::<Vec<_>>();
        let live = self.live;
        let taken = prepared.iter().filter_map(|&id| Some((&self.desired.get(id)?.beside.as_ref()?.place, id))).filter(|(place, _)| live.objects.contains_key(*place)).collect::<BTreeMap<_, _>>();
        let is_taken = |id: &Id| lineage(|id| live.objects.get(id), id).any(|held| taken.contains_key(held) && (held == id || held.kind != Kind::Index));
        self.changes.retain(|id, _| !is_taken(id));
        self.dispositions.retain(|id, _| !is_taken(id));
        self.changes.extend(prepared.into_iter().map(|id| (id, Change::Prepared)));
        self.taken = taken;
    }

    fn is_prepared(&self, id: &Id) -> bool {
        self.desired.get(id).filter(|object| object.beside.is_some()).is_some_and(|object| {
            let needed = || reach(object.requirements(), |id| self.desired.get(id).into_iter().flat_map(|object| object.requirements()));
            let is_replaceable = || !needed().into_iter().any(|need| self.changes.contains_key(need));
            let is_addable = || object.parent.as_ref().is_some_and(|table| !self.arrives(table));
            if self.live.objects.contains_key(id) { is_replaceable() } else { is_addable() }
        })
    }

    // --- [QUESTIONS]

    fn is_exchanged(&self, id: &Id) -> bool { matches!(self.changes.get(id), Some(Change::Exchanged | Change::Prepared)) }

    pub(super) fn leaves(&self, id: &Id) -> bool { self.live.objects.contains_key(id) && self.is_exchanged(id) }

    pub(super) fn arrives(&self, id: &Id) -> bool { self.desired.contains_key(id) && self.is_exchanged(id) }

    pub(super) fn converts(&self, id: &Id) -> bool { matches!(id.kind, Kind::Column | Kind::Attribute) && matches!(self.changes.get(id), Some(Change::Altered { .. })) }

    pub(super) fn is_inherited(&self, id: &Id) -> bool {
        let held = &self.live.objects[id];
        matches!(held.origin, Origin::Inherited(_)) && !held.is_declared(|link| self.desired.contains_key(link))
    }

    pub(super) fn is_given(&self, object: &Object) -> bool { !object.is_declared(|link| self.live.objects.contains_key(link)) }

    pub(super) fn held_needs(&self, id: &Id) -> BTreeSet<&'schema Id> { self.needs(self.live.objects.get(id), |need| self.live.objects.get(need).filter(|_| self.is_inherited(need))) }

    pub(super) fn desired_needs(&self, id: &Id) -> BTreeSet<&'schema Id> { self.needs(self.desired.get(id).copied(), |need| self.desired.get(need).copied()) }

    fn needs(&self, object: Option<&'schema Object>, copy: impl Fn(&Id) -> Option<&'schema Object>) -> BTreeSet<&'schema Id> {
        let givers = |need: &'schema Id| copy(need).filter(|_| !self.changes.contains_key(need)).into_iter().flat_map(Object::givers);
        reach(object.into_iter().flat_map(Object::requirements), givers)
    }

    // --- [HAZARDS]

    pub(super) fn hazards(&self) -> BTreeSet<Hazard> {
        let lost = self.changes.keys().filter(|id| self.leaves(id) && !self.is_inherited(id)).filter_map(|id| self.live.loss(id, self.desired.get(id).copied(), |held| self.leaves(held)));
        let altered = self.changes.iter().filter(|(_, change)| matches!(change, Change::Altered { .. })).filter_map(|(id, _)| {
            let kind = match (&self.live.objects.get(*id)?.detail, &self.desired.get(id)?.detail) {
                (Detail::Sequence(held), Detail::Sequence(sequence)) if held.passes(sequence) => HazardKind::RestartSequence,
                _ if self.converts(id) => HazardKind::AlterColumnType,
                _ => return None,
            };
            Some(Hazard { kind, path: id.path.clone() })
        });
        chain!(lost, altered, self.dispositions.values().filter_map(Disposition::hazard).cloned(), self.exposures()).collect()
    }
}
