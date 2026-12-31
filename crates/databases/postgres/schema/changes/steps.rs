use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use petgraph::{algo::kosaraju_scc, graphmap::UnGraphMap};

use super::comparison::{Comparison, Fate};
use super::names::Rename;
use super::objects::Generation;
use super::{Conflict, Effect, Mode, Step, ordered};
use crate::hazards::split_path;
use crate::schema::catalog::{Constraint, Detail, Id, Index, IndexedKey, Kind, Object, Rule, RuleClass, View, Work, lineage};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Release,
    Rename,
    Drop,
    Create,
    Trail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Order {
    Addition,
    Routine,
    Removal,
}

struct Statement<'schema> {
    object: &'schema Id,
    phase: Phase,
    text: Cow<'schema, str>,
    work: Work,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Claim<'schema> {
    Object(&'schema Id),
    Name(&'schema str),
    Role(Kind, &'schema Id),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Fate<'_> {
    const fn order(&self, kind: Kind) -> Order {
        match self {
            Self::Created if !matches!(kind, Kind::Routine | Kind::Trigger) => Order::Addition,
            _ if matches!(kind, Kind::Routine | Kind::Aggregate | Kind::Trigger) && !matches!(self, Self::Dropped) => Order::Routine,
            _ => Order::Removal,
        }
    }
}

impl<'schema> Comparison<'schema> {
    pub(super) fn steps(&self) -> Result<Vec<Step>, Conflict> {
        let (created, following) = self.arrivals()?;
        let released = self.fates.iter().filter_map(|(&object, fate)| {
            if let Fate::Altered { release: Some(text), .. } = fate { Some(Statement { object, phase: Phase::Release, text: Cow::Owned(text.clone()), work: Work::Definition }) } else { None }
        });
        let renamed = self.renames.iter().map(|Rename { id: object, statement, .. }| Statement { object, phase: Phase::Rename, text: Cow::Borrowed(statement.as_str()), work: Work::Definition });
        let extended = self.fates.values().filter_map(|fate| if let Fate::Extended(labels) = fate { Some(labels) } else { None }).flatten();
        let extended = extended.map(|statement| Step { mode: Mode::Alone, statements: vec![statement.clone()], .. });
        let (discarded, removed, aside) = self.index_removals();
        let transactions = self.transactions(chain!(released, renamed, aside, self.removals()?, created).collect());
        let builds = self.fates.iter().filter(|(_, fate)| matches!(fate, Fate::Exchanged)).filter_map(|(id, _)| self.build(id));
        Ok(chain!(extended, discarded, builds, transactions, following, removed).collect())
    }

    fn build(&self, id: &Id) -> Option<Step> {
        let object = self.declared.get(id)?;
        let (place, _) = self.preparation(id, object)?;
        let held = self.live.get(&place);
        match &object.detail {
            Detail::Constraint(Constraint { key: Some(IndexedKey { index, .. }), .. }) => held.is_none_or(|held| held.is_unfinished).then(|| index.build(&index.temporary_name(Generation::Next))),
            _ => {
                let parts = self.declared.values().filter(|part| part.parent.as_ref() == Some(id));
                let indexes = parts.filter_map(|part| if let Detail::Index(index) = &part.detail { Some((index, index.temporary_name(Generation::Next))) } else { None }).collect::<Vec<_>>();
                let is_built = held.is_some() && indexes.iter().all(|(index, name)| self.live.contains_key(&index.id(name)));
                let former = held.and_then(|held| held.drop.clone());
                let created = indexes.iter().map(|(index, name)| index.creation(name, &place.path));
                let statements = chain!(former, [self.materialization(id, object, &place.path)], created).collect();
                (!is_built).then(|| Step { mode: Mode::Build, statements, effects: vec![Effect { relation: id.path.clone(), work: Work::Build, .. }] })
            }
        }
    }

    fn materialization(&self, id: &Id, object: &Object, path: &str) -> String {
        let is_populated = |object: &Object| matches!(object.detail, Detail::View(View { is_populated: true, .. }));
        let emptied = if is_populated(self.live.get(id).unwrap_or(object)) { "" } else { " WITH NO DATA" };
        format!("CREATE MATERIALIZED VIEW {path} {}{emptied}", object.definition)
    }

    // --- [REMOVALS]

    fn is_within(&self, id: &Id) -> bool { self.live[id].parent.as_ref().is_some_and(|parent| self.leaves(parent)) }

    fn crosses(&self, id: &Id) -> bool {
        let held = &self.live[id];
        held.needs.iter().any(|need| (self.leaves(need) || self.converts(need)) && held.parent.as_ref() != Some(need))
    }

    fn online_index(&self, id: &Id) -> Option<&'schema Index> {
        let Detail::Index(index) = &self.live[id].detail else { return None };
        (index.is_online && !self.is_within(id) && !self.crosses(id)).then_some(index)
    }

    fn index_removals(&self) -> (Vec<Step>, Vec<Step>, Vec<Statement<'schema>>) {
        let keys = self.declared.values().filter_map(|object| if let Detail::Constraint(Constraint { key: Some(key), .. }) = &object.detail { Some(key.index.path.as_str()) } else { None });
        let keys = keys.collect::<BTreeSet<_>>();
        let leaving = self.fates.iter().filter(|(_, fate)| fate.leaves()).filter_map(|(&id, _)| Some((id, self.online_index(id)?)));
        let removing = |id: &'schema Id, index: &Index, name: &str| index.step(name, None, self.effects(id, Work::Definition));
        let (discarded, usable): (Vec<_>, Vec<_>) = leaving.partition(|(id, _)| self.live[*id].is_unfinished);
        let usable = usable.into_iter().map(|(id, index)| (id, index, (self.arrives(id) || keys.contains(id.path.as_str())).then(|| index.temporary_name(Generation::Former))));
        let (removed, aside): (Vec<_>, Vec<_>) = usable
            .map(|(object, index, former)| {
                let renamed = former.as_ref().map(|former| Statement { object, phase: Phase::Rename, text: index.renaming(&index.name, former).into(), work: Work::Definition });
                (removing(object, index, former.as_ref().unwrap_or(&index.name)), renamed)
            })
            .unzip();
        (discarded.iter().map(|(id, index)| removing(id, index, &index.name)).collect(), removed, aside.into_iter().flatten().collect())
    }

    fn removals(&self) -> Result<Vec<Statement<'schema>>, Conflict> {
        let live = self.live;
        let leaving = self.fates.iter().filter(|(_, fate)| fate.leaves()).map(|(id, _)| *id).filter(|id| self.online_index(id).is_none()).collect::<BTreeSet<_>>();
        let is_stated = |id: &Id| !self.is_within(id) || live[id].loss(id.kind, self.wanted(id)).is_none() && live[id].drop.is_some() && self.crosses(id);
        let ordered = ordered(|id| &live[id], const { &BTreeMap::new() }, &leaving, is_stated)?.into_iter().rev().sorted_by_key(|id| live[*id].ordinal >= 0);
        let removals = ordered.scan(BTreeSet::new(), |trailing, id| {
            let is_held = self.dependents.get(id).into_iter().flatten().any(|dependent| self.converts(dependent) || trailing.contains(dependent));
            is_held.then(|| trailing.insert(id));
            Some((id, if is_held { Phase::Trail } else { Phase::Drop }))
        });
        Ok(removals.filter_map(|(object, phase)| Some(Statement { object, phase, text: Cow::Borrowed(live[object].drop.as_deref()?), work: Work::Definition })).collect())
    }

    // --- [ARRIVALS]

    fn arrivals(&self) -> Result<(Vec<Statement<'schema>>, Vec<Step>), Conflict> {
        let arriving = self.fates.iter().filter(|(_, fate)| match fate {
            Fate::Created | Fate::Finished | Fate::Exchanged | Fate::Replaced | Fate::Altered { statement: Some(_), .. } => true,
            Fate::Extended(_) | Fate::Altered { statement: None, .. } | Fate::Dropped => false,
        });
        let arriving = &arriving.filter_map(|(&id, _)| Some((id, self.wanted(id)?))).collect::<BTreeMap<_, _>>();
        let has_new_parent = |id: &Id| arriving[id].parent.as_ref().is_some_and(|parent| self.arrives(parent));
        let selected = arriving.keys().copied().collect();
        let ordered = ordered(|id| arriving[id], &self.recomputed, &selected, |id| !(arriving[id].is_inline && has_new_parent(id)))?;
        let (statements, following, _) = ordered.into_iter().fold((Vec::new(), Vec::new(), BTreeSet::new()), |(mut statements, mut following, mut late), id| {
            let object = arriving[id];
            let is_filled = object.parent.as_ref().is_some_and(|parent| parent.kind == Kind::MaterializedView);
            let (statement, steps) = self.arrival(id, object, has_new_parent(id));
            let statement = statement.map(|(text, work)| (text, if has_new_parent(id) && !is_filled { Work::Definition } else { work }));
            let is_late = object.requirements().any(|need| late.contains(need));
            late.extend((is_late || !steps.is_empty()).then_some(id));
            let (delayed, prompt) = if is_late { (statement, None) } else { (None, statement) };
            statements.extend(prompt.map(|(text, work)| Statement { object: id, phase: Phase::Create, text, work }));
            following.extend(delayed.map(|(text, work)| Step { mode: Mode::Transaction(work), statements: vec![text.into_owned()], .. }).into_iter().chain(steps));
            (statements, following, late)
        });
        Ok((statements, following))
    }

    fn arrival(&self, id: &'schema Id, object: &'schema Object, has_new_parent: bool) -> (Option<(Cow<'schema, str>, Work)>, Vec<Step>) {
        let defined = |text: String| (Some((Cow::Owned(text), Work::Definition)), Vec::new());
        let created = || (Some(self.creation(id, object)), Vec::new());
        let is_exchanged = object.parent.as_ref().is_some_and(|parent| matches!(self.fates.get(parent), Some(Fate::Exchanged)));
        let validation = |constraint: &Constraint| match &object.parent {
            Some(Id { kind: Kind::Domain, .. }) => Step { mode: Mode::Transaction(Work::Scan), statements: vec![constraint.validate.clone()], .. },
            _ => Step { mode: Mode::Alone, statements: vec![constraint.validate.clone()], effects: self.effects(id, Work::Scan) },
        };
        match (self.fates.get(id), &object.detail) {
            (Some(Fate::Altered { statement, work, .. }), _) => (statement.clone().map(|text| (text, *work)), Vec::new()),
            (Some(Fate::Exchanged), Detail::Constraint(Constraint { key: Some(key), .. })) => defined(key.attachment(&key.index.temporary_name(Generation::Next))),
            (Some(Fate::Exchanged), _) => {
                let [_, name, _] = split_path(&id.path).unwrap_or_default();
                defined(self.with_privileges(id, object, &format!("ALTER MATERIALIZED VIEW {} RENAME TO {name}", object.beside(id).path)))
            }
            (Some(Fate::Finished), Detail::Constraint(constraint)) => (None, vec![validation(constraint)]),
            (_, Detail::Index(index)) if is_exchanged => defined(index.renaming(&index.temporary_name(Generation::Next), &index.name)),
            _ if has_new_parent => created(),
            (_, Detail::Index(index)) if index.is_online => (None, vec![index.build(&index.name)]),
            (_, Detail::Constraint(constraint @ Constraint { is_online: true, key: None, .. })) =>
                (Some((format!("{} NOT VALID", object.create).into(), Work::Definition)), vec![validation(constraint)]),
            (Some(Fate::Created), Detail::Constraint(Constraint { is_online: true, key: Some(key), .. })) => {
                let (index, place) = (&key.index, key.index.id(&key.index.name));
                let held = self.live.get(&place).filter(|_| !self.leaves(&place));
                let build = held.is_none_or(|held| held.is_unfinished).then(|| index.build(&index.name));
                (None, build.into_iter().chain([Step { mode: Mode::Transaction(Work::Definition), statements: vec![key.attachment(&index.name)], .. }]).collect())
            }
            _ => created(),
        }
    }

    fn creation(&self, id: &Id, object: &'schema Object) -> (Cow<'schema, str>, Work) {
        let is_numbered = object.requirements().all(|need| match need.kind {
            Kind::Column => self.live.contains_key(need) && !self.arrives(need),
            Kind::Sequence => !self.live.contains_key(need),
            _ => true,
        });
        match (object.following.as_ref().filter(|_| is_numbered), self.live.get(id)) {
            (Some(following), _) => (format!("{}; {following}", object.create).into(), Work::Scan),
            (None, Some(Object { detail: Detail::View(View { is_populated, .. }), .. })) if id.kind == Kind::MaterializedView =>
                (self.with_privileges(id, object, &self.materialization(id, object, &id.path)).into(), if *is_populated { Work::Build } else { Work::default() }),
            (None, Some(_)) => (self.with_privileges(id, object, &object.create).into(), object.work),
            (None, None) => (Cow::Borrowed(object.create.as_str()), object.work),
        }
    }

    fn with_privileges(&self, id: &Id, object: &Object, statement: &str) -> String {
        let held = self.live.get(id);
        let shown = held.into_iter().flat_map(Object::view_columns).filter(|column| object.view_columns().iter().any(|other| other.name == column.name));
        chain!([statement], held.and_then(|held| held.privileges.as_deref()), shown.filter_map(|column| column.privileges.as_deref())).join("; ")
    }

    fn effects(&self, id: &'schema Id, work: Work) -> Vec<Effect> {
        let holders = iter::once(id).chain(self.live.get(id).and_then(|held| held.parent.as_ref()).and_then(|parent| self.dependents.get(parent)).into_iter().flatten().copied());
        let relations = holders.filter_map(|holder| self.relation(holder)).unique();
        relations.map(|relation| Effect { relation: relation.to_owned(), work, .. }).collect()
    }

    // --- [TRANSACTIONS]

    fn transactions(&self, mut statements: Vec<Statement<'schema>>) -> Vec<Step> {
        const LARGEST_ADDITION: usize = 64;
        let places = self.places();
        let place = |statement: &Statement<'_>| places.get(statement.object).copied();
        let is_addition = |statement: &Statement<'_>| place(statement).is_some_and(|(is_change, ..)| !is_change);
        statements.sort_by_cached_key(|statement| (place(statement), statement.phase));
        let grouped = statements.chunk_by(|statement, next| place(statement) == place(next) || is_addition(statement) && is_addition(next));
        let limited = grouped.flat_map(|group| group.chunks(if group.first().is_some_and(is_addition) { LARGEST_ADDITION } else { usize::MAX }));
        let transactions = limited.map(|group| Step {
            mode: Mode::Transaction(group.iter().map(|statement| statement.work).max().unwrap_or_default()),
            statements: group.iter().map(|statement| statement.text.clone().into_owned()).collect(),
            ..
        });
        transactions.collect()
    }

    fn is_within_addition(&self, id: &'schema Id) -> bool {
        let locking = self.wanted(id).filter(|_| matches!(id.kind, Kind::Constraint | Kind::Partition | Kind::Inheritance));
        let locked = locking.into_iter().flat_map(|object| object.needs.iter().chain(object.rule.as_ref().and_then(|rule| rule.references.as_ref()).map(|reference| &reference.table)));
        let is_new = lineage(self.declared, id).last().is_some_and(|root| matches!(self.fates.get(root), Some(Fate::Created)));
        is_new && !locked.into_iter().any(|need| self.live.contains_key(need) && !self.leaves(need))
    }

    fn places(&self) -> BTreeMap<&'schema Id, (bool, Option<Order>, &'schema Id)> {
        let changed = self.fates.keys().copied().chain(self.renames.iter().map(|rename| &rename.id)).collect::<BTreeSet<_>>();
        let objects = changed.iter().flat_map(|&id| [self.live.get(id), self.wanted(id)].into_iter().flatten().map(move |object| (id, object)));
        let needs = objects.clone().flat_map(|(id, object)| object.requirements().chain(object.links()).map(move |need| (id, need)));
        let recomputed = self.recomputed.iter().flat_map(|(&result, routines)| routines.iter().map(move |&routine| (result, routine)));
        let needs = needs.chain(recomputed).chain(changed.iter().map(|&id| (id, id))).filter(|(id, need)| changed.contains(id) && changed.contains(need));
        let names = self.renames.iter().flat_map(|Rename { former, id, .. }| [former, id].map(|name| (id, Claim::Name(&name.path))));
        let edges = chain!(needs.map(|(id, need)| (id, Claim::Object(need))), objects.flat_map(|(id, object)| claims(id, object).map(move |claim| (id, claim))), names);
        let graph = edges.map(|(id, claim)| (Claim::Object(id), claim)).collect::<UnGraphMap<_, ()>>();
        let places = kosaraju_scc(&graph).into_iter().flat_map(|members| {
            let members = members.into_iter().filter_map(|member| if let Claim::Object(id) = member { Some(id) } else { None }).collect::<BTreeSet<_>>();
            let parts = members.iter().filter_map(|&id| self.fates.get(id).map(|fate| (self.is_within_addition(id), fate.order(id.kind))));
            let (is_new, order) = parts.reduce(|(is_new, order), (is_part, part)| (is_new && is_part, order.max(part))).unzip();
            let place = members.first().map(|&first| (is_new != Some(true), order, first));
            members.into_iter().filter_map(move |id| Some((id, place?)))
        });
        places.collect()
    }
}

fn claims<'schema>(id: &'schema Id, object: &'schema Object) -> impl Iterator<Item = Claim<'schema>> {
    let name = match &object.detail {
        Detail::Constraint(Constraint { key: Some(IndexedKey { index, .. }), .. }) => Some(index.path.as_str()),
        Detail::Sequence(sequence) => Some(sequence.name.as_str()),
        _ => None,
    };
    let is_sole = |rule: &Rule| rule.rejects_null && matches!(rule.class, RuleClass::Key | RuleClass::Exclusion | RuleClass::NotNull);
    let role = match id.kind {
        Kind::Constraint => object.rule.as_ref().filter(|rule| is_sole(rule)).and(Some(Kind::Constraint)),
        Kind::Default | Kind::Identity => Some(Kind::Default),
        Kind::Policy | Kind::RowSecurity | Kind::ForcedRowSecurity => Some(Kind::Policy),
        Kind::Trigger | Kind::Rule => Some(Kind::Trigger),
        Kind::Partition => Some(Kind::Partition),
        _ => None,
    };
    let holder = if id.kind == Kind::Partition { object.needs.first() } else { object.parent.as_ref() };
    chain!(id.kind.shares_names().then_some(id.path.as_str()), name).map(Claim::Name).chain(role.zip(holder).map(|(role, holder)| Claim::Role(role, holder)))
}
