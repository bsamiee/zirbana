use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};
use serde::{Deserialize, Serialize};

use self::columns::Table;
use self::objects::current_path;
use super::catalog::{Catalog, Column, Detail, Id, Kind, Object, View, Work};
use super::changes::{Mode, Step};
use super::versions::{Conversion, Records, SCHEMA, State};
use crate::hazards::{Renamed, Renames, split_path};
use crate::partitions::Refusal;
use crate::{errors::PostgresError, installation::QualifiedName, server::literal};

// --- [MODULES] -------------------------------------------------------------------------

mod columns;
mod objects;
mod steps;
mod triggers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Due {
    pub before: Vec<Step>,
    pub after: Vec<Step>,
    pub judgements: BTreeMap<Id, Vec<String>>,
    pub limitations: Vec<Limitation>,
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
    #[display("table {table} {refusal}")]
    Partitions { table: QualifiedName, refusal: Refusal },
}

#[derive(Clone, Copy)]
struct Transition<'schema> {
    live: &'schema Catalog,
    records: &'schema Records,
    declared: &'schema Catalog,
    renames: &'schema Renames,
    needed: &'schema BTreeSet<String>,
}

struct Entry<'schema> {
    path: &'schema str,
    conversion: Option<Conversion>,
    id: &'schema Id,
    object: &'schema Object,
}

#[derive(Clone, Copy)]
struct FormerView<'schema> {
    id: &'schema Id,
    view: &'schema View,
    base: &'schema Id,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn column_id(table: &str, name: &str) -> Id { Id { kind: Kind::Column, path: format!("{table}.{name}") } }

fn definitions(statements: Vec<String>) -> Option<Step> { (!statements.is_empty()).then_some(Step { mode: Mode::Transaction(Work::Definition), statements, .. }) }

fn copied_privileges(source: &str, target: &str, columns: &[(&str, &str)]) -> String {
    let columns = serde_json::json!(columns.iter().copied().collect::<BTreeMap<_, _>>()).to_string();
    format!("CALL {}.copy_privileges({}::regclass, {}::regclass, {})", SCHEMA.name, literal(source), literal(target), literal(&columns))
}

fn refusal(entry: &str, reason: String) -> PostgresError { PostgresError::refused(format_args!("rename of `{entry}`"), reason) }

impl Catalog {
    fn held(&self, kind: Kind, path: &str) -> Option<(&Id, &Object)> { self.objects.get_key_value(&Id { kind, path: path.to_owned() }) }

    fn held_column(&self, table: &str, name: &str) -> Option<(&Id, &Column)> { self.held(Kind::Column, &format!("{table}.{name}")).and_then(|(id, object)| Some((id, object.column()?))) }

    fn renameable(&self, path: &str) -> Option<(&Id, &Object)> {
        let kinds = [Kind::Table, Kind::Column, Kind::View, Kind::MaterializedView, Kind::Sequence, Kind::Type, Kind::Domain, Kind::Routine, Kind::Aggregate];
        kinds.into_iter().find_map(|kind| self.held(kind, path))
    }
}

impl Renames {
    pub(crate) fn formers(&self, target: &str) -> impl Iterator<Item = &str> { self.pairs().filter(move |(former, renamed)| renamed.path(former).as_deref() == Some(target)).map(|(former, _)| former) }

    fn extended(&self, others: Vec<(String, String)>) -> Self { Self(others.into_iter().map(|(former, to)| (former, Renamed::Same(to))).chain(self.0.clone()).collect()) }
}

impl Renamed {
    fn conversion(&self) -> Option<Conversion> { if let Self::Converted { up, down, .. } = self { Some(Conversion { up: up.clone(), down: down.clone() }) } else { None } }
}

impl State {
    pub fn due(&self, declared: &Catalog, renames: &Renames, needed: &BTreeSet<String>) -> Result<Due, PostgresError> {
        let transition = Transition { live: &self.catalog, records: &self.records, declared, renames, needed };
        Transition { renames: &renames.extended(transition.returning()), ..transition }.due()
    }
}

impl<'schema> Transition<'schema> {
    fn due(&self) -> Result<Due, PostgresError> {
        let (led, misled): (Vec<_>, Vec<_>) = self.renames.pairs().map(|(entry, renamed)| self.led(entry, renamed).map_err(|reason| refusal(entry, reason))).partition_result();
        let led = led.into_iter().into_group_map().into_iter().sorted_unstable_by_key(|(current, _)| *current);
        let led = led.map(|(current, entries)| (current, entries.into_iter().partition_result::<Vec<_>, Vec<_>, _, _>())).collect_vec();
        let (columns, objects): (Vec<_>, Vec<_>) = led.iter().map(|(current, (entries, _))| (*current, entries.as_slice())).partition(|(current, _)| current.kind == Kind::Column);
        let (moves, unmoved): (Vec<_>, Vec<_>) = objects.into_iter().filter_map(|(current, entries)| self.moved(current, entries).transpose()).partition_result();

        let columns = columns.into_iter().filter_map(|(current, entries)| Some((entries.first()?.object.parent.as_ref()?, (current, entries)))).into_group_map();
        let recorded = self.records.renames.keys().filter_map(|path| self.live.held(Kind::Table, path)).map(|(id, _)| id);
        let tables = recorded.chain(columns.keys().copied()).collect::<BTreeSet<_>>();
        let tables = tables.into_iter().map(|id| self.table(id, current_path(&moves, id), columns.get(id).map_or_default(Vec::as_slice)));
        let (tables, unlinked): (Vec<_>, Vec<_>) = tables.partition_result();
        PostgresError::all(chain!(misled, unmoved, unlinked))?;

        let is_absent = |current: &Id| !self.live.is_empty() && self.located(&current.path, false).is_none_or(|(id, _)| id.kind != current.kind);
        let absent = led.iter().filter(|(current, (entries, _))| entries.is_empty() && is_absent(current));
        let absent = absent.flat_map(|(current, (_, absent))| absent.iter().map(|&entry| Limitation::Absent { former: entry.to_owned(), current: current.path.clone() }));
        let (relaxed, judging): (Vec<_>, Vec<_>) = tables.iter().map(|table| self.constraints(table)).unzip();
        let (steps, closing): (Vec<_>, Vec<_>) = iter::zip(&tables, relaxed).map(|(table, relaxed)| self.steps(table, relaxed)).unzip();
        let named = iter::zip(&tables, judging).flat_map(|(table, judging)| self.limitations(table).chain(judging));
        Ok(Due {
            before: chain!(self.opening(&moves, &tables)?, steps.concat()).collect(),
            after: closing.into_iter().flatten().collect(),
            judgements: tables.iter().flat_map(Table::judgements).collect(),
            limitations: chain!(absent, self.lost_by_views(&moves), named).collect(),
        })
    }

    // --- [ENTRIES]

    fn led(&self, entry: &'schema str, renamed: &Renamed) -> Result<(&'schema Id, Result<Entry<'schema>, &'schema str>), String> {
        let table = split_path(entry).map_or_default(|[parent, ..]| parent);
        let is_column = split_path(table).is_some();
        let target = renamed.path(entry).unwrap_or_default();
        let [former, target] = [entry, &target].map(|path| match (self.renames.target(table), split_path(path)) {
            (Some(table), Some([_, name, _])) if is_column => format!("{table}.{name}"),
            (..) => path.to_owned(),
        });
        let declared = |path: &str| self.declared.renameable(path).filter(|(id, _)| (id.kind == Kind::Column) == is_column);
        let (current, _) = declared(&target).ok_or_else(|| format!("leads to `{target}`, which the folder does not declare"))?;
        declared(&former).is_none().ok_or_else(|| "names what the folder still declares".to_owned())?;
        let conversion = renamed.conversion();
        (is_column || conversion.is_none()).ok_or_else(|| "has `up` and `down`, which compute a column".to_owned())?;
        let held = self.located(entry, conversion.is_some());
        Ok((current, held.map(|(id, object)| Entry { path: entry, conversion, id, object }).ok_or(entry)))
    }

    fn located(&self, path: &str, is_converted: bool) -> Option<(&'schema Id, &'schema Object)> {
        let [table, name, _] = split_path(path)?;
        if split_path(table).is_none() {
            return self.live.renameable(path);
        }
        let declared = self.renames.target(table).unwrap_or_else(|| table.to_owned());
        let (source, _) = chain!([declared.as_str()], self.renames.formers(&declared)).find_map(|path| self.live.held(Kind::Table, path))?;
        let held = match self.former_views().find(|former| former.base == source && former.id.path == table) {
            Some(FormerView { view, .. }) => view.columns.iter().find(|column| column.name == name)?.base.as_deref().filter(|held| !is_converted || *held == name)?,
            None => name,
        };
        self.live.held(Kind::Column, &format!("{}.{held}", source.path))
    }

    // --- [QUESTIONS]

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
            let is_former = self.records.versions.values().any(|version| version.interface.holds(&Id { kind: base.kind, path: id.path.clone() }));
            is_former.then_some(FormerView { id, view, base })
        })
    }
}
