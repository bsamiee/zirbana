use core::iter;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use petgraph::unionfind::UnionFind;

use super::comparison::{Comparison, Fate};
use super::names::Rename;
use super::objects::Generation;
use super::{Blocks, Conflict, Effect, Step, lineage, ordered};
use crate::hazards::split_path;
use crate::schema::catalog::{Constraint, Detail, Id, Index, IndexedKey, Kind, Object, RuleClass, View, Work};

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

#[derive(Default)]
struct Arrivals<'schema> {
    transacted: Vec<Statement<'schema>>,
    following: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Exclusion<'schema> {
    Name(Cow<'schema, str>),
    Sole(&'schema Id),
    Value(&'schema Id),
    Rows(&'schema Id),
    Writes(&'schema Id),
    Bounds(&'schema Id),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'schema> Comparison<'schema> {
    pub(super) fn steps(&self, transacted: &BTreeSet<&str>) -> Result<Vec<Step>, Conflict> {
        let Arrivals { transacted: created, following } = self.arrivals(transacted)?;
        let released = self.fates.iter().filter_map(|(&object, fate)| {
            if let Fate::Altered { release: Some(text), .. } = fate { Some(Statement { object, phase: Phase::Release, text: Cow::Borrowed(*text), work: Work::Definition }) } else { None }
        });
        let renamed = self.renames.iter().map(|Rename { id: object, statement, .. }| Statement { object, phase: Phase::Rename, text: Cow::Borrowed(statement.as_str()), work: Work::Definition });
        let extended = self
            .fates
            .values()
            .filter_map(|fate| if let Fate::Extended(labels) = fate { Some(labels) } else { None })
            .flatten()
            .map(|statement| Step::Alone { statement: statement.clone(), effects: Vec::new() });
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
            Detail::Constraint(Constraint { key: Some(IndexedKey { index, .. }), .. }) =>
                held.is_none_or(|held| !held.is_finished()).then(|| index.build(&index.temporary_name(Generation::Next), held.is_some())),
            _ => {
                let parts = self.declared.values().filter(|part| part.parent.as_ref() == Some(id));
                let indexes = parts.filter_map(|part| if let Detail::Index(index) = &part.detail { Some((index, index.temporary_name(Generation::Next))) } else { None }).collect::<Vec<_>>();
                let is_built = held.is_some() && indexes.iter().all(|(index, name)| self.live.contains_key(&index.id(name)));
                let former = held.and_then(|held| held.drop.clone());
                let created = indexes.iter().map(|(index, name)| index.creation(name, &place.path));
                let statements = chain!(former, [self.materialization(id, object, &place.path)], created).collect();
                (!is_built).then(|| Step::Build { relation: id.path.clone(), statements })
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
        let keys = self.declared.values().filter_map(|object| if let Detail::Constraint(Constraint { key: Some(key), .. }) = &object.detail { Some(key.index.id(&key.index.name)) } else { None });
        let keys = keys.collect::<BTreeSet<_>>();
        let leaving = self.fates.iter().filter(|(_, fate)| fate.leaves()).filter_map(|(&id, _)| Some((id, self.online_index(id)?)));
        let removing = |id: &'schema Id, index: &Index, name: &str| Step::IndexRemoval { index: index.id(name), statement: index.removal(name), effects: self.effects(id, Work::Definition) };
        let (discarded, usable): (Vec<_>, Vec<_>) = leaving.partition(|(_, index)| !index.is_usable);
        let (replaced, dropped): (Vec<_>, Vec<_>) = usable.into_iter().partition(|(id, _)| self.arrives(id) || keys.contains(*id));
        let set_aside = |index: &Index| index.temporary_name(Generation::Former);
        let removed = chain!(replaced.iter().map(|(id, index)| removing(id, index, &set_aside(index))), dropped.iter().map(|(id, index)| removing(id, index, &index.name)));
        let aside = replaced.iter().map(|&(object, index)| {
            let text = Cow::Owned(index.renaming(&index.name, &set_aside(index)));
            Statement { object, phase: Phase::Rename, text, work: Work::Definition }
        });
        (discarded.iter().map(|(id, index)| removing(id, index, &index.name)).collect(), removed.collect(), aside.collect())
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

    fn arrivals(&self, transacted: &BTreeSet<&str>) -> Result<Arrivals<'schema>, Conflict> {
        let arriving = self.fates.iter().filter(|(_, fate)| match fate {
            Fate::Created | Fate::Validated | Fate::Rebuilt | Fate::Exchanged | Fate::Replaced | Fate::Altered { statement: Some(_), .. } => true,
            Fate::Extended(_) | Fate::Altered { statement: None, .. } | Fate::Dropped => false,
        });
        let arriving = &arriving.filter_map(|(&id, _)| Some((id, self.wanted(id)?))).collect::<BTreeMap<_, _>>();
        let has_new_parent = |id: &Id| arriving[id].parent.as_ref().is_some_and(|parent| self.arrives(parent));
        let selected = arriving.keys().copied().collect();
        let ordered = ordered(|id| arriving[id], &self.recomputed, &selected, |id| !(arriving[id].is_inline && has_new_parent(id)))?;
        let (arrivals, _) = ordered.into_iter().fold((Arrivals::default(), BTreeSet::new()), |(mut arrivals, mut late), id| {
            let object = arriving[id];
            let is_filled = object.parent.as_ref().is_some_and(|parent| parent.kind == Kind::MaterializedView);
            let is_transacted = has_new_parent(id) || transacted.contains(object.create.as_str());
            let (statement, following) = self.arrival(id, object, is_transacted);
            let statement = statement.map(|(text, work)| (text, if has_new_parent(id) && !is_filled { Work::Definition } else { work }));
            let is_late = object.requirements().any(|need| late.contains(need));
            if is_late || !following.is_empty() {
                late.insert(id);
            }
            let (delayed, prompt) = if is_late { (statement, None) } else { (None, statement) };
            arrivals.transacted.extend(prompt.map(|(text, work)| Statement { object: id, phase: Phase::Create, text, work }));
            arrivals.following.extend(delayed.map(|(text, work)| Step::Transaction { statements: vec![text.into_owned()], work }));
            arrivals.following.extend(following);
            (arrivals, late)
        });
        Ok(arrivals)
    }

    fn arrival(&self, id: &'schema Id, object: &'schema Object, is_transacted: bool) -> (Option<(Cow<'schema, str>, Work)>, Vec<Step>) {
        let defined = |text: String| (Some((Cow::Owned(text), Work::Definition)), Vec::new());
        let created = || (Some(self.creation(id, object)), Vec::new());
        let is_exchanged = object.parent.as_ref().is_some_and(|parent| matches!(self.fates.get(parent), Some(Fate::Exchanged)));
        let validation = |constraint: &Constraint| match &object.parent {
            Some(Id { kind: Kind::Domain, .. }) => Step::Transaction { statements: vec![constraint.validate.clone()], work: Work::Scan },
            _ => Step::Alone { statement: constraint.validate.clone(), effects: self.effects(id, Work::Scan) },
        };
        match (self.fates.get(id), &object.detail) {
            (Some(Fate::Altered { statement, work, .. }), _) => (statement.clone().map(|text| (text, *work)), Vec::new()),
            (Some(Fate::Exchanged), Detail::Constraint(Constraint { key: Some(key), .. })) => defined(key.attachment(&key.index.temporary_name(Generation::Next))),
            (Some(Fate::Exchanged), _) => {
                let [_, name, _] = split_path(&id.path).unwrap_or_default();
                defined(self.with_privileges(id, object, &format!("ALTER MATERIALIZED VIEW {} RENAME TO {name}", object.beside(id).path)))
            }
            (Some(Fate::Validated), Detail::Constraint(constraint)) => (None, vec![validation(constraint)]),
            (Some(Fate::Rebuilt), Detail::Index(index)) if index.is_online => (None, vec![index.build(&index.name, true)]),
            (_, Detail::Index(index)) if is_exchanged => defined(index.renaming(&index.temporary_name(Generation::Next), &index.name)),
            _ if is_transacted => created(),
            (_, Detail::Index(index)) if index.is_online => (None, vec![index.build(&index.name, false)]),
            (_, Detail::Constraint(constraint @ Constraint { is_online: true, key: None, .. })) =>
                (Some((format!("{} NOT VALID", object.create).into(), Work::Definition)), vec![validation(constraint)]),
            (Some(Fate::Created), Detail::Constraint(Constraint { is_online: true, key: Some(key), .. })) => {
                let (index, place) = (&key.index, key.index.id(&key.index.name));
                let held = self.live.get(&place).filter(|_| !self.leaves(&place));
                let build = held.is_none_or(|held| !held.is_finished()).then(|| index.build(&index.name, held.is_some()));
                (None, build.into_iter().chain([Step::Transaction { statements: vec![key.attachment(&index.name)], work: Work::Definition }]).collect())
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
        relations.map(|relation| Effect { relation: relation.to_owned(), blocks: Blocks::Nothing, work }).collect()
    }

    // --- [TRANSACTIONS]

    fn transactions(&self, mut statements: Vec<Statement<'schema>>) -> Vec<Step> {
        const LARGEST_ADDITION: usize = 64;
        let sets = self.dependent_sets();
        let set = |statement: &Statement<'_>| sets.get(statement.object).copied();
        let orders = self.fates.iter().map(|(id, fate)| {
            (sets.get(id).copied(), match fate {
                Fate::Created if !matches!(id.kind, Kind::Routine | Kind::Trigger) => Order::Addition,
                _ if matches!(id.kind, Kind::Routine | Kind::Aggregate | Kind::Trigger) && !matches!(fate, Fate::Dropped) => Order::Routine,
                _ => Order::Removal,
            })
        });
        let orders = orders.into_grouping_map().max();
        let is_new = |id: &'schema Id| lineage(self.declared, id).last().is_some_and(|root| matches!(self.fates.get(root), Some(Fate::Created))) && !self.locks_existing(id);
        let additions = self.fates.keys().map(|&id| (sets.get(id).copied(), is_new(id))).into_grouping_map().fold(true, |is_new, _, is_part| is_new && is_part);
        statements.sort_by_key(|statement| {
            let set = set(statement);
            (!additions.get(&set).copied().unwrap_or_default(), orders.get(&set).copied(), set, statement.phase)
        });
        let grouped = statements.chunk_by(|statement, next| set(statement) == set(next) || [statement, next].map(|statement| additions.get(&set(statement)) == Some(&true)) == [true; 2]);
        let limited = grouped.flat_map(|group| {
            let is_addition = group.first().is_some_and(|statement| additions.get(&set(statement)) == Some(&true));
            group.chunks(if is_addition { LARGEST_ADDITION } else { usize::MAX })
        });
        let transactions = limited.map(|group| Step::Transaction {
            statements: group.iter().map(|statement| statement.text.clone().into_owned()).collect(),
            work: group.iter().map(|statement| statement.work).max().unwrap_or_default(),
        });
        transactions.collect()
    }

    fn locks_existing(&self, id: &'schema Id) -> bool {
        let object = self.wanted(id);
        let referenced = object
            .into_iter()
            .filter(|_| matches!(id.kind, Kind::Constraint | Kind::Partition | Kind::Inheritance))
            .flat_map(|object| object.needs.iter().chain(object.rule.as_ref().and_then(|rule| rule.references.as_ref()).map(|reference| &reference.table)));
        referenced.into_iter().any(|need| self.live.contains_key(need) && !self.leaves(need))
    }

    fn dependent_sets(&self) -> BTreeMap<&'schema Id, usize> {
        let changed = self.fates.keys().copied().chain(self.renames.iter().map(|rename| &rename.id)).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        let places = iter::zip(changed.iter().copied(), 0..).collect::<BTreeMap<&Id, usize>>();
        let objects = |id: &'schema Id| [self.live.get(id), self.wanted(id)].into_iter().flatten();
        let needed = changed.iter().flat_map(|&id| objects(id).flat_map(|object| object.requirements().chain(object.links())).map(move |need| (id, need)));
        let recomputed = self.recomputed.iter().flat_map(|(&result, routines)| routines.iter().map(move |&routine| (result, routine)));
        let mut sets = UnionFind::<usize>::new(changed.len());
        for (place, needed) in needed.chain(recomputed).filter_map(|(id, need)| places.get(id).zip(places.get(need))) {
            sets.union(*place, *needed);
        }
        let replacing = changed.iter().enumerate().flat_map(|(place, &id)| objects(id).flat_map(move |object| exclusions(id, object)).map(move |exclusion| (exclusion, place)));
        let renaming = self.renames.iter().filter_map(|Rename { former, id, .. }| Some((id, former, *places.get(id)?)));
        let renaming = renaming.flat_map(|(id, former, place)| [id, former].map(|id| (Exclusion::Name(Cow::Borrowed(id.path.as_str())), place)));
        for [(exclusion, place), (next, other)] in replacing.chain(renaming).sorted_unstable().collect::<Vec<_>>().array_windows() {
            if exclusion == next {
                sets.union(*place, *other);
            }
        }
        iter::zip(changed, sets.into_labeling()).collect()
    }
}

fn exclusions<'schema>(id: &'schema Id, object: &'schema Object) -> impl Iterator<Item = Exclusion<'schema>> {
    let name = match &object.detail {
        Detail::Constraint(Constraint { key: Some(IndexedKey { index, .. }), .. }) => Some(Cow::Owned(index.id(&index.name).path)),
        Detail::Sequence(sequence) => Some(Cow::Borrowed(sequence.name.as_str())),
        _ => None,
    };
    let parent = object.parent.as_ref();
    let role = match id.kind {
        Kind::Constraint if object.rule.as_ref().is_some_and(|rule| rule.rejects_null && matches!(rule.class, RuleClass::Key | RuleClass::Exclusion | RuleClass::NotNull)) =>
            parent.map(Exclusion::Sole),
        Kind::Default | Kind::Identity => parent.map(Exclusion::Value),
        Kind::Policy | Kind::RowSecurity | Kind::ForcedRowSecurity => parent.map(Exclusion::Rows),
        Kind::Trigger | Kind::Rule => parent.map(Exclusion::Writes),
        Kind::Partition => object.needs.first().map(Exclusion::Bounds),
        _ => None,
    };
    chain!(id.kind.shares_names().then_some(Exclusion::Name(Cow::Borrowed(id.path.as_str()))), name.map(Exclusion::Name), role)
}
