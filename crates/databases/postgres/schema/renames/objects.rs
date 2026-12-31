use core::slice;
use std::collections::BTreeSet;

use itertools::{Itertools, chain};

use super::columns::Table;
use super::{Entry, FormerView, Limitation, Transition, copied_privileges, definitions, refusal};
use crate::hazards::split_path;
use crate::schema::catalog::{Catalog, Detail, Id, Kind, Object, Rights};
use crate::schema::changes::{Conflict, Step};
use crate::schema::versions::SCHEMA;
use crate::{errors::PostgresError, server::literal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct Move<'schema> {
    former: &'schema Id,
    object: &'schema Object,
    current: &'schema Id,
    replaced: Option<&'schema Id>,
    is_named: bool,
}

impl Move<'_> {
    fn copied(&self) -> String {
        let [source, target] = [&self.current.path, &self.former.path];
        if let Detail::View(view) = &self.object.detail {
            copied_privileges(source, target, &view.columns.iter().map(|column| (column.name.as_str(), column.name.as_str())).collect_vec())
        } else {
            format!("CALL {}.copy_privileges({}::regprocedure, {}::regprocedure)", SCHEMA.name, literal(source), literal(target))
        }
    }

    const fn is_copied(&self) -> bool { matches!(self.former.kind, Kind::Routine | Kind::Aggregate | Kind::View) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn current_path<'schema>(moves: &[Move<'schema>], id: &'schema Id) -> &'schema str { moves.iter().find(|moved| moved.former == id).map_or(id, |moved| moved.current).path.as_str() }

impl<'schema> Transition<'schema> {
    // --- [NAMES]

    pub(super) fn returning(&self) -> Vec<(String, String)> {
        let returning = self.former_views().filter(|FormerView { id, base, .. }| {
            let is_led = self.renames.target(&base.path).is_none_or(|target| target == id.path);
            is_led && self.declared.get(base).is_none() && self.declared.held(base.kind, &id.path).is_some()
        });
        let entries = returning.flat_map(|FormerView { id, view, base }| {
            let is_declared = |name: &str| self.declared.held_column(&id.path, name).is_some();
            let shown = view.columns.iter().filter_map(|column| Some((column.base.as_deref()?, column.name.as_str())));
            let columns = shown.filter(move |(held, shown)| is_declared(shown) && !is_declared(held)).map(|(held, shown)| (format!("{}.{held}", base.path), shown.to_owned()));
            columns.chain([(base.path.clone(), id.path.clone())]).collect_vec()
        });
        entries.collect()
    }

    pub(super) fn moved(&self, current: &'schema Id, entries: &[Entry<'schema>]) -> Result<Option<Move<'schema>>, PostgresError> {
        let (named, others): (Vec<_>, Vec<_>) = entries.iter().partition(|entry| entry.id.kind == current.kind);
        let dependents = |id: &Id| self.live.objects.values().filter(|object| object.needs.contains(id)).count();
        let leading = named.iter().copied().max_by_key(|entry| (dependents(entry.id), entry.id));
        let is_copied = matches!(current.kind, Kind::View | Kind::Routine | Kind::Aggregate);
        let has_one_name = matches!(current.kind, Kind::Type | Kind::Domain | Kind::Sequence);
        if self.live.get(current).is_some() {
            let rows = leading.filter(|_| matches!(current.kind, Kind::Table | Kind::MaterializedView | Kind::Sequence));
            return rows.map_or(Ok(None), |entry| Err(refusal(entry.path, format!("leads to `{}`, and the database holds both, each with rows of its own", current.path))));
        }
        let misled = others.into_iter().find_map(|entry| match self.former_views().find(|view| view.id == entry.id).map(|view| view.base) {
            Some(base) if named.iter().any(|other| other.id == base) => None,
            Some(base) => Some(refusal(entry.path, format!("is a former name of {base} already, which is what has to lead to `{}`", current.path))),
            None => Some(refusal(entry.path, format!("names a {} and leads to a {}", entry.id.kind, current.kind))),
        });
        misled.map_or(Ok(()), Err)?;
        let Some(&Entry { path, id: former, object, .. }) = leading else { return Ok(None) };
        let rival = named.iter().find(|entry| entry.id != former && !is_copied);
        let rival = rival.map(|rival| format!("leads to `{}`, as `{}` does, and the database holds both as objects of their own", current.path, rival.path));
        let versions = self.versions_naming(slice::from_ref(former));
        let awaited = || format!("has to wait, as a {} has one name and {} still use it", former.kind, versions.iter().format(", "));
        rival.or_else(|| (has_one_name && !versions.is_empty()).then(awaited)).map_or(Ok(()), |reason| Err(refusal(path, reason)))?;
        let replaced = self.former_views().find(|view| view.base == former && view.id.path == current.path).map(|view| view.id);
        Ok(Some(Move { former, object, current, replaced, is_named: !versions.is_empty() }))
    }

    // --- [STEPS]

    pub(super) fn opening(&self, moves: &[Move<'schema>], tables: &[Table<'schema>]) -> Result<Option<Step>, PostgresError> {
        let conflicting = |conflict: Conflict| PostgresError::Conflict { subject: "the declared schema".to_owned(), conflict: Box::new(conflict) };
        let schemas = moves.iter().filter_map(|moved| split_path(&moved.current.path)).map(|[path, ..]| Id { kind: Kind::Schema, path: path.to_owned() }).collect::<BTreeSet<_>>();
        let schemas = schemas.iter().filter(|schema| self.live.get(schema).is_none()).filter_map(|schema| self.declared.get(schema)?.create.clone());

        let (copied, shown): (Vec<&Move<'schema>>, Vec<&Move<'schema>>) = moves.iter().partition(|moved| moved.is_copied());
        let copies = copied.iter().filter(|moved| moved.is_named).map(|moved| (moved.former.clone(), moved.object.clone())).collect();
        let copies = Catalog { objects: copies, ..Catalog::default() }.creation().map_err(conflicting)?;
        let granted = copied.iter().filter(|moved| moved.is_named).map(|moved| moved.copied());
        let columns = tables.iter().flat_map(|table| table.in_place.iter().map(|(former, current)| format!("ALTER TABLE {} RENAME COLUMN {former} TO {current}", table.id.path)));
        let shown = shown.into_iter().flat_map(|moved| {
            let view = moved.is_named.then(|| self.former_view(moved, tables.iter().find(|table| table.id == moved.former)));
            self.renaming(moved).chain(view.into_iter().flatten())
        });

        let added = tables.iter().flat_map(|table| {
            let added = table.links.iter().filter(|link| !link.current.columns.has_left() && !link.is_computed());
            added.filter_map(|link| self.declared.held_column(table.path, link.current.as_str())).map(|(id, _)| id)
        });
        let is_present = |id: &Id| self.live.get(id).is_some() || moves.iter().any(|moved| moved.current == id);
        let required = self.declared.prerequisites(added, is_present).map_err(conflicting)?;
        let invokers = self.exposed(moves).map(|(view, _)| format!("ALTER VIEW {} SET (security_invoker = true)", view.id.path));
        Ok(definitions(chain!(schemas, copied.iter().flat_map(|moved| self.renaming(moved)), copies, granted, columns, shown, required, invokers).unique().collect()))
    }

    fn renaming(&self, moved: &Move<'schema>) -> impl Iterator<Item = String> {
        let (Id { kind, path: former }, Id { path: current, .. }) = (moved.former, moved.current);
        let ([schema, name, arguments], [next_schema, next_name, _]) = (split_path(former).unwrap_or_default(), split_path(current).unwrap_or_default());
        let keyword = if arguments.is_empty() { kind.to_string().replace('-', " ").to_uppercase() } else { "ROUTINE".to_owned() };
        let renamed = |schema: &str| (name != next_name).then(|| format!("ALTER {keyword} {schema}.{name}{arguments} RENAME TO {next_name}"));
        let placed = |name: &str| (schema != next_schema).then(|| format!("ALTER {keyword} {schema}.{name}{arguments} SET SCHEMA {next_schema}"));
        let is_taken = self.live.renameable(&format!("{schema}.{next_name}{arguments}")).is_some();
        let steps = if is_taken { [placed(name), renamed(next_schema)] } else { [renamed(schema), placed(next_name)] };
        chain!(moved.replaced.map(|view| format!("DROP VIEW {}", view.path)), steps.into_iter().flatten())
    }

    fn former_view(&self, moved: &Move<'schema>, table: Option<&Table<'schema>>) -> [String; 2] {
        let Move { former, object, current, .. } = *moved;
        let is_named = |id: &Id| !self.versions_naming(slice::from_ref(id)).is_empty();
        let is_linked = |name: &str| table.is_some_and(|table| table.names().any(|linked| linked.as_str() == name));
        let held = self.live.columns(former).filter(|(id, column)| !is_linked(&column.name) || is_named(id)).map(|(_, column)| column.name.as_str());
        let columns = chain!(object.view_columns().iter().map(|column| column.name.as_str()), held);
        let columns = columns.map(|name| (name, table.and_then(|table| table.in_place.get(name).copied()).unwrap_or(name))).collect_vec();
        let shown = columns.iter().format_with(", ", |(name, held), out| if held == name { out(held) } else { out(&format_args!("{held} AS {name}")) });
        let rights = if self.is_protected(former, &current.path) { " WITH (security_invoker = true)" } else { "" };
        [format!("CREATE VIEW {}{rights} AS SELECT {shown} FROM {}", former.path, current.path), copied_privileges(&current.path, &former.path, &columns)]
    }

    // --- [LIMITATIONS]

    pub(super) fn lost_by_views(&self, moves: &[Move<'schema>]) -> impl Iterator<Item = Limitation> {
        let lost = moves.iter().filter(|moved| moved.is_named).flat_map(move |moved| {
            let former = || moved.former.clone();
            let current = || moved.current.path.clone();
            chain!(
                (moved.former.kind == Kind::Table).then(|| Limitation::View { former: former(), current: current() }),
                (moved.former.kind == Kind::MaterializedView).then(|| Limitation::Materialized { former: former(), current: current() }),
                self.is_protected(moved.former, &moved.current.path).then(|| Limitation::RowSecurity { former: former(), current: current() }),
            )
        });
        lost.chain(self.exposed(moves).map(|(view, path)| Limitation::RowSecurity { former: view.id.clone(), current: path.to_owned() }))
    }

    fn exposed(&self, moves: &[Move<'schema>]) -> impl Iterator<Item = (FormerView<'schema>, &'schema str)> {
        let has_own_rights = move |view: &FormerView<'_>| self.live.get(view.id).is_some_and(|object| object.rights == Some(Rights::Owner));
        let kept = self.former_views().filter(move |view| !moves.iter().any(|moved| moved.replaced == Some(view.id)) && has_own_rights(view));
        kept.map(move |view| (view, current_path(moves, view.base))).filter(move |(view, path)| self.is_protected(view.base, path))
    }

    fn is_protected(&self, table: &Id, path: &str) -> bool { self.live.held(Kind::RowSecurity, &table.path).is_some() || self.declared.held(Kind::RowSecurity, path).is_some() }
}
