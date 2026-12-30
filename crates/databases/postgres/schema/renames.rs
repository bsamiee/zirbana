use core::convert::identity;
use std::collections::BTreeSet;

use itertools::{Either, Itertools, chain};
use serde::{Deserialize, Serialize};

use self::columns::ColumnEntry;
use super::catalog::{Catalog, Column, ColumnValue, Detail, Id, Kind, Object, Rule, RuleClass, View, Work};
use super::changes::Step;
use super::versions::{ColumnRename, Records};
use crate::errors::PostgresError;
use crate::hazards::{Renames, split_path};
use crate::{installation::QualifiedName, server::literal};

// --- [MODULES] -------------------------------------------------------------------------

mod columns;
mod objects;
mod pairs;
mod tables;

// --- [VALUES] --------------------------------------------------------------------------

const TRIGGER: &str = "\"~ renamed columns\"";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Transition<'schema> {
    pub live: &'schema Catalog,
    pub declared: &'schema Catalog,
    pub renames: &'schema Renames,
    pub records: &'schema Records,
    pub needed: &'schema BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Due {
    pub before: Vec<Step>,
    pub after: Vec<Step>,
    pub renamed: BTreeSet<Id>,
    pub judgements: Vec<Judgement>,
    pub limitations: Vec<Limitation>,
}

impl Due {
    fn joined(self, next: Self) -> Self {
        Self {
            before: chain!(self.before, next.before).collect(),
            after: chain!(self.after, next.after).collect(),
            renamed: chain!(self.renamed, next.renamed).collect(),
            judgements: chain!(self.judgements, next.judgements).collect(),
            limitations: chain!(self.limitations, next.limitations).collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgement {
    pub column: Id,
    pub statements: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
pub enum Limitation {
    #[display("the database holds no {former} and no {current}, so the new one is created")]
    Absent { former: String, current: String },
    #[display("{former} is a view of {current}, which takes no COPY, TRUNCATE, TABLESAMPLE, WHERE CURRENT OF or ON CONFLICT ON CONSTRAINT and has no system columns, sequences or former row type")]
    View { former: Id, current: String },
    #[display("{former} applies the row security of {current} to whoever reads it, which takes rights on every column and on the schema")]
    RowSecurity { former: Id, current: String },
    #[display("{former} is a view of {current}, which REFRESH MATERIALIZED VIEW does not take")]
    Materialized { former: Id, current: String },
    #[display("{trigger} fires for writes that name {column}, and for none that name {other}")]
    Trigger { trigger: Id, column: String, other: String },
    #[display("{constraint} also judges what a write of {column} becomes")]
    Constraint { constraint: Id, column: String },
    #[display("{former} and {current} hold the same values, so an INSERT whose ON CONFLICT names one of them can fail at the other when two sessions insert a new value at once")]
    Uniqueness { former: Id, current: Id },
    #[display("{table} had lost the trigger that keeps {former} and {current} equal, so rows written without it can differ")]
    Diverged { table: Id, former: String, current: String },
    #[display("queries over all partitions of {table} take {needed} locks, where the server has room for {available}. State longer spans, or raise `max_locks_per_transaction`")]
    Locks { table: QualifiedName, needed: u64, available: u64 },
}

#[derive(Clone, Copy)]
struct FormerView<'schema> {
    id: &'schema Id,
    view: &'schema View,
    base: &'schema Id,
}

enum Lookup<T> {
    Settled,
    Absent(Limitation),
    Held(T),
}

type Located<'schema, T> = Result<(&'schema Id, Lookup<T>), String>;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn column_id(table: &str, name: &str) -> Id { Id { kind: Kind::Column, path: format!("{table}.{name}") } }

fn renamed_objects<'name>(table: &str, columns: impl Iterator<Item = &'name str>) -> BTreeSet<Id> {
    let columns = columns.map(|name| column_id(table, name)).collect::<BTreeSet<_>>();
    let trigger = (!columns.is_empty()).then(|| Id { kind: Kind::Trigger, path: format!("{table}.{TRIGGER}") });
    columns.into_iter().chain(trigger).collect()
}

fn trigger_function(name: &str, body: &str) -> String { format!("CREATE OR REPLACE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS {}", literal(body)) }

fn definitions(statements: Vec<String>) -> Option<Step> { (!statements.is_empty()).then_some(Step::Transaction { statements, work: Work::Definition }) }

impl Catalog {
    fn held(&self, kind: Kind, path: &str) -> Option<(&Id, &Object)> { self.objects.get_key_value(&Id { kind, path: path.to_owned() }) }

    fn held_column(&self, table: &str, name: &str) -> Option<(&Id, &Column)> { self.held(Kind::Column, &format!("{table}.{name}")).and_then(|(id, object)| Some((id, object.column()?))) }

    fn own_default(&self, id: &Id) -> Option<&str> {
        self.held(Kind::Default, &id.path)?;
        if let Some(ColumnValue::Default { expression, .. }) = &self.get(id)?.column()?.value { Some(expression) } else { None }
    }

    fn rules(&self, table: &str) -> impl Iterator<Item = (&Id, &Rule, &Object)> {
        let is_part = move |parent: &Id| parent.kind == Kind::Table && parent.path == table || parent.kind == Kind::Column && split_path(&parent.path).is_some_and(|[path, ..]| path == table);
        let parts = self.objects.iter().filter(move |(_, object)| object.parent.as_ref().is_some_and(is_part));
        parts.filter_map(|(id, object)| Some((id, object.rule.as_ref()?, object))).filter(|(_, rule, _)| rule.is_enforced())
    }

    fn constraints(&self, table: &str) -> impl Iterator<Item = (&Id, &Rule, &Object)> {
        self.rules(table).filter(|(_, rule, _)| matches!(rule.class, RuleClass::NotNull | RuleClass::Check | RuleClass::Key | RuleClass::Exclusion | RuleClass::ForeignKey))
    }
}

impl Records {
    pub fn functions(&self) -> impl Iterator<Item = String> { self.renames.values().filter_map(|renamed| renamed.trigger.as_ref()).map(|trigger| trigger_function(&trigger.function, &trigger.body)) }

    #[must_use]
    pub fn renamed(&self) -> BTreeSet<Id> {
        self.renames.iter().flat_map(|(table, renamed)| renamed_objects(table, renamed.columns.iter().flat_map(|column| [column.former.as_str(), column.current.as_str()]))).collect()
    }

    fn columns(&self, table: &Id) -> &[ColumnRename] { self.renames.get(&table.path).map_or_default(|renamed| renamed.columns.as_slice()) }
}

// --- [DUE]

fn held_entries<T>(entries: Vec<(&Id, Lookup<T>)>) -> (Vec<Limitation>, Vec<T>) {
    let found = entries.iter().filter(|(_, lookup)| !matches!(lookup, Lookup::Absent(_))).map(|(target, _)| *target).collect::<BTreeSet<_>>();
    let told = entries.into_iter().filter_map(|(target, lookup)| match lookup {
        Lookup::Settled => None,
        Lookup::Absent(limitation) => (!found.contains(target)).then_some(Either::Left(limitation)),
        Lookup::Held(entry) => Some(Either::Right(entry)),
    });
    told.partition_map(identity)
}

impl<'schema> Transition<'schema> {
    pub fn due(&self) -> Result<Due, PostgresError> {
        let refused = |entry: &str, reason: String| PostgresError::refused(format_args!("rename of `{entry}`"), reason);
        let is_column = |entry: &str| split_path(entry).is_some_and(|[parent, ..]| split_path(parent).is_some());
        let (columns, objects): (Vec<_>, Vec<_>) = self.renames.pairs().partition(|(entry, _)| is_column(entry));
        let (objects, misled): (Vec<_>, Vec<_>) = objects.into_iter().map(|(entry, renamed)| self.object(entry, renamed).map_err(|reason| refused(entry, reason))).partition_result();
        let (columns, misplaced): (Vec<_>, Vec<_>) = columns.into_iter().map(|(entry, renamed)| self.column(entry, renamed).map_err(|reason| refused(entry, reason))).partition_result();
        let ((absent, objects), (unknown, columns)) = (held_entries(objects), held_entries(columns));
        let (moves, unmoved): (Vec<_>, Vec<_>) = objects.iter().map(|object| self.moved(object, &objects).map_err(|reason| refused(object.entry, reason))).partition_result();
        let renaming = |column: &ColumnEntry<'schema>| self.renaming(column, &columns).map(|renaming| Some((column.table, renaming?))).map_err(|reason| refused(column.entry, reason));
        let (renamings, unopened): (Vec<_>, Vec<_>) = columns.iter().map(renaming).partition_result();
        PostgresError::all(chain!(misled, misplaced, unmoved, unopened))?;
        let moves = moves.into_iter().flatten().chain(self.returning()).collect_vec();
        let tables = self.tables(&moves, renamings.into_iter().flatten().chain(self.returning_columns()).into_group_map());

        let differing = tables.values().flat_map(|table| table.pairs.iter().filter_map(|pair| Some(refused(&format!("{}.{}", table.path, pair.former.name), pair.differing_defaults()?))));
        PostgresError::all(differing)?;
        let opening = self.opening(&moves, &tables)?;
        let opening = Due { limitations: chain!(absent, unknown, opening.limitations).collect(), ..opening };
        Ok(tables.values().map(|table| self.changes(table)).fold(opening, Due::joined))
    }

    fn versions_naming(&self, names: &[Id]) -> Vec<&'schema str> {
        let is_naming = |needed: &&String| self.records.interface(needed).is_none_or(|interface| names.iter().any(|id| interface.names(id)));
        self.needed.iter().filter(is_naming).map(String::as_str).collect()
    }

    fn undeclared_views(&self) -> impl Iterator<Item = (&'schema Id, &'schema Object, &'schema View)> {
        let views = self.live.objects.iter().filter_map(|(id, object)| if let Detail::View(view) = &object.detail { Some((id, object, view)) } else { None });
        views.filter(|(id, ..)| id.kind == Kind::View && self.declared.get(id).is_none())
    }

    fn former_views(&self) -> impl Iterator<Item = FormerView<'schema>> {
        self.undeclared_views().filter_map(|(id, object, view)| {
            let base = view.base.as_ref().or_else(|| object.needs.iter().find(|need| need.kind == Kind::MaterializedView))?;
            let is_former = self.records.versions.values().any(|version| version.interface.relation_kind(&id.path) == Some(base.kind));
            is_former.then_some(FormerView { id, view, base })
        })
    }

    fn returning_views(&self) -> impl Iterator<Item = (FormerView<'schema>, &'schema Id)> {
        let returning = self.former_views().filter(|view| self.declared.get(view.base).is_none());
        returning.filter_map(|view| Some((view, self.declared.held(view.base.kind, &view.id.path)?.0)))
    }

    fn is_protected(&self, table: &Id, path: &str) -> bool { self.live.held(Kind::RowSecurity, &table.path).is_some() || self.declared.held(Kind::RowSecurity, path).is_some() }
}
