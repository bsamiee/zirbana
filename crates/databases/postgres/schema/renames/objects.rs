use core::slice;
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Itertools, chain};

use super::columns::Renaming;
use super::pairs::Arrival;
use super::tables::Table;
use super::{Due, FormerView, Limitation, Located, Lookup, Transition, definitions};
use crate::hazards::{Renamed, split_path};
use crate::schema::catalog::{Catalog, Detail, Id, Kind, Object, Rights};
use crate::schema::versions::SCHEMA;
use crate::{errors::PostgresError, server::literal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct ObjectEntry<'schema> {
    pub(super) entry: &'schema str,
    former: &'schema Id,
    object: &'schema Object,
    current: &'schema Id,
}

#[derive(Clone, Copy)]
pub(super) struct Move<'schema> {
    pub(super) former: &'schema Id,
    object: &'schema Object,
    pub(super) current: &'schema Id,
    replaced: Option<&'schema Id>,
    is_named: bool,
}

impl Move<'_> {
    const fn is_routine(&self) -> bool { matches!(self.former.kind, Kind::Routine | Kind::Aggregate) }

    const fn is_copied(&self) -> bool { self.is_routine() || matches!(self.former.kind, Kind::View) }

    fn depth(&self, moves: &[Self]) -> usize {
        let needed = moves.iter().filter(|other| other.former != self.former && self.object.needs.contains(other.former));
        needed.map(|other| other.depth(moves) + 1).max().unwrap_or_default()
    }

    fn statements(&self, copy: impl FnOnce() -> [String; 2]) -> Vec<String> {
        let (Id { kind, path: former }, Id { path: current, .. }) = (self.former, self.current);
        let ([schema, name, arguments], [next_schema, next_name, _]) = (split_path(former).unwrap_or_default(), split_path(current).unwrap_or_default());
        let keyword = if self.is_routine() { "ROUTINE".to_owned() } else { kind.to_string().replace('-', " ").to_uppercase() };
        chain!(
            self.replaced.map(|view| format!("DROP VIEW {}", view.path)),
            (name != next_name).then(|| format!("ALTER {keyword} {former} RENAME TO {next_name}")),
            (schema != next_schema).then(|| format!("ALTER {keyword} {schema}.{next_name}{arguments} SET SCHEMA {next_schema}")),
            self.is_named.then(copy).into_iter().flatten(),
        )
        .collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn current_path<'schema>(moves: &[Move<'schema>], id: &'schema Id) -> &'schema str { moves.iter().find(|moved| moved.former == id).map_or(id, |moved| moved.current).path.as_str() }

impl<'schema> Transition<'schema> {
    pub(super) fn object(&self, entry: &'schema str, renamed: &Renamed) -> Located<'schema, ObjectEntry<'schema>> {
        let target = renamed.path(entry).unwrap_or_default();
        let is_renameable = |kind: Kind| matches!(kind, Kind::Table | Kind::View | Kind::MaterializedView | Kind::Sequence | Kind::Type | Kind::Domain | Kind::Routine | Kind::Aggregate);
        let renameable = |catalog: &'schema Catalog, path: &str| catalog.objects.iter().find(|(id, _)| id.path == path && is_renameable(id.kind));
        let (current, _) = renameable(self.declared, &target).ok_or_else(|| format!("leads to `{target}`, which the folder does not declare"))?;
        if renameable(self.declared, entry).is_some() {
            return Err("names an object that the folder still declares".to_owned());
        }
        if renamed.conversion().is_some() {
            return Err("has `up` and `down`, which compute a column".to_owned());
        }
        let has_rows = matches!(current.kind, Kind::Table | Kind::MaterializedView | Kind::Sequence);
        let lookup = match (renameable(self.live, entry), self.live.get(current)) {
            (Some((former, _)), Some(_)) if has_rows && former.kind == current.kind => return Err(format!("leads to `{target}`, and the database holds both, each with rows of its own")),
            (_, Some(_)) => Lookup::Settled,
            (None, None) if self.live.is_empty() => Lookup::Settled,
            (None, None) => Lookup::Absent(Limitation::Absent { former: entry.to_owned(), current: target }),
            (Some((former, object)), None) => Lookup::Held(ObjectEntry { entry, former, object, current }),
        };
        Ok((current, lookup))
    }

    pub(super) fn moved(&self, entry: &ObjectEntry<'schema>, entries: &[ObjectEntry<'schema>]) -> Result<Option<Move<'schema>>, String> {
        let ObjectEntry { former, object, current, .. } = *entry;
        let rivals = entries.iter().filter(|other| other.current == current && other.former != former).map(|other| other.former).collect_vec();
        let rival = rivals.iter().find(|rival| rival.kind == former.kind);
        let versions = self.versions_naming(slice::from_ref(former));
        match former.kind {
            kind if kind != current.kind => match self.former_views().find(|view| view.id == former) {
                Some(view) if rivals.contains(&view.base) => Ok(None),
                Some(view) => Err(format!("is a former name of {} already, which is what has to lead to `{}`", view.base, current.path)),
                None => Err(format!("names a {kind} and leads to a {}", current.kind)),
            },
            Kind::View | Kind::Routine | Kind::Aggregate => {
                let dependents = |id: &Id| self.live.objects.values().filter(|object| object.needs.contains(id)).count();
                let followed = rivals.iter().copied().filter(|rival| rival.kind == former.kind).chain([former]).max_by_key(|&id| (dependents(id), id));
                Ok((followed == Some(former)).then(|| self.moving(former, object, current)))
            }
            _ if let Some(&rival) = rival => {
                let other = Some(rival).filter(|rival| former < *rival);
                other.map_or(Ok(None), |other| Err(format!("leads to `{}`, as `{}` does, and the database holds both as objects of their own", current.path, other.path)))
            }
            Kind::Type | Kind::Domain | Kind::Sequence if !versions.is_empty() => Err(format!("has to wait, as a {} has one name and {} still use it", former.kind, versions.iter().format(", "))),
            _ => Ok(Some(self.moving(former, object, current))),
        }
    }

    fn moving(&self, former: &'schema Id, object: &'schema Object, current: &'schema Id) -> Move<'schema> {
        let replaced = self.former_views().find(|view| view.base == former && view.id.path == current.path).map(|view| view.id);
        Move { former, object, current, replaced, is_named: !self.versions_naming(slice::from_ref(former)).is_empty() }
    }

    pub(super) fn returning(&self) -> impl Iterator<Item = Move<'schema>> {
        let unstated = self.returning_views().filter(|(view, _)| self.renames.target(&view.base.path).is_none());
        unstated.filter_map(|(FormerView { base, .. }, current)| Some(self.moving(base, self.live.get(base)?, current)))
    }

    pub(super) fn returning_columns(&self) -> impl Iterator<Item = (&'schema Id, Renaming<'schema>)> {
        self.returning_views().flat_map(|(FormerView { view, base, .. }, table)| {
            let shown = view.columns.iter().filter_map(|column| Some((column.base.as_deref()?, column.name.as_str())));
            let returning = shown.filter(|(held, shown)| {
                let is_free = self.renames.target(&format!("{}.{held}", base.path)).is_none() && !self.records.columns(base).iter().any(|rename| rename.former == *held || rename.current == *held);
                is_free && self.declared.held_column(&table.path, shown).is_some() && self.declared.held_column(&table.path, held).is_none()
            });
            returning.map(|(former, current)| (base, Renaming::InPlace { former, current })).collect_vec()
        })
    }

    pub(super) fn opening(&self, moves: &[Move<'schema>], tables: &BTreeMap<&'schema Id, Table<'schema>>) -> Result<Due, PostgresError> {
        let schemas = moves.iter().filter_map(|moved| split_path(&moved.current.path)).map(|[path, ..]| Id { kind: Kind::Schema, path: path.to_owned() }).collect::<BTreeSet<_>>();
        let schemas = schemas.iter().filter(|schema| self.live.get(schema).is_none()).filter_map(|schema| self.declared.get(schema)).map(|schema| schema.create.clone());
        let columns = tables.values().flat_map(|table| table.in_place.iter().map(|(former, current)| format!("ALTER TABLE {} RENAME COLUMN {former} TO {current}", table.id.path)));
        let statements = |moved: &Move<'schema>| moved.statements(|| self.copied(moved, tables.get(moved.former)));
        let (copied, viewed): (Vec<_>, Vec<_>) = moves.iter().sorted_by_cached_key(|moved| moved.depth(moves)).partition(|moved| moved.is_copied());
        let added = tables.values().flat_map(|table| {
            let added = table.pairs.iter().filter(|pair| pair.arrival.is_some_and(Arrival::is_added));
            added.filter_map(move |pair| self.declared.held_column(table.path, pair.current.name())).map(|(id, _)| id)
        });
        let is_present = |id: &Id| self.live.get(id).is_some() || moves.iter().any(|moved| moved.current == id);
        let required = self.declared.prerequisites(added, is_present).map_err(|conflict| PostgresError::Conflict { subject: "the declared schema".to_owned(), conflict: Box::new(conflict) })?;
        let has_own_rights = |view: &FormerView<'_>| self.live.get(view.id).is_some_and(|object| object.rights == Some(Rights::Owner));
        let kept = self.former_views().filter(|view| !moves.iter().any(|moved| moved.replaced == Some(view.id)) && has_own_rights(view));
        let protected = kept.map(|view| (view.id, current_path(moves, view.base), view.base)).filter(|(_, path, base)| self.is_protected(base, path)).collect_vec();
        let invokers = protected.iter().map(|(view, ..)| format!("ALTER VIEW {} SET (security_invoker = true)", view.path));
        let lost = moves.iter().filter(|moved| moved.is_named).flat_map(|moved| self.lost_by_view(moved));
        let secured = protected.iter().map(|(view, path, _)| Limitation::RowSecurity { former: (*view).clone(), current: (*path).to_owned() });
        Ok(Due {
            before: definitions(chain!(schemas, copied.into_iter().flat_map(statements), columns, viewed.into_iter().flat_map(statements), required, invokers).unique().collect())
                .into_iter()
                .collect(),
            limitations: chain!(lost, secured).collect(),
            ..Due::default()
        })
    }

    fn lost_by_view(&self, moved: &Move<'_>) -> Vec<Limitation> {
        let (former, current) = (moved.former.clone(), moved.current.path.clone());
        match moved.former.kind {
            Kind::Table if self.is_protected(moved.former, &moved.current.path) =>
                vec![Limitation::View { former: former.clone(), current: current.clone() }, Limitation::RowSecurity { former, current }],
            Kind::Table => vec![Limitation::View { former, current }],
            Kind::MaterializedView => vec![Limitation::Materialized { former, current }],
            _ => Vec::new(),
        }
    }

    fn copied(&self, moved: &Move<'schema>, table: Option<&Table<'schema>>) -> [String; 2] {
        let Move { former, object, current, .. } = *moved;
        let [source, target] = [&current.path, &former.path].map(|path| literal(path));
        let copying = |columns: &[(&str, &str)]| {
            let names = columns.iter().map(|(held, _)| literal(held)).join(", ");
            format!("CALL {}.copy_privileges({source}::regclass, {target}::regclass, ARRAY[{names}]::text[])", SCHEMA.name)
        };
        match (former.kind, &object.detail) {
            (Kind::Routine | Kind::Aggregate, _) => [object.create.clone(), format!("CALL {}.copy_privileges({source}::regprocedure, {target}::regprocedure)", SCHEMA.name)],
            (Kind::View, Detail::View(view)) => [object.create.clone(), copying(&view.columns.iter().map(|column| (column.name.as_str(), column.name.as_str())).collect_vec())],
            (_, detail) => {
                let columns = self.shown_columns(former, detail, table);
                let shown = columns.iter().format_with(", ", |(held, shown), out| if held == shown { out(held) } else { out(&format_args!("{held} AS {shown}")) });
                let rights = if self.is_protected(former, &current.path) { " WITH (security_invoker = true)" } else { "" };
                [format!("CREATE VIEW {}{rights} AS SELECT {shown} FROM {}", former.path, current.path), copying(&columns)]
            }
        }
    }

    fn shown_columns(&self, former: &'schema Id, detail: &'schema Detail, table: Option<&Table<'schema>>) -> Vec<(&'schema str, &'schema str)> {
        let paired = table.map_or_default(|table| table.names().collect::<BTreeSet<_>>());
        let in_place = table.map_or_default(|table| table.in_place.iter().copied().collect::<BTreeMap<_, _>>());
        let columns = match detail {
            Detail::View(view) => view.columns.iter().map(|column| column.name.as_str()).collect_vec(),
            _ => {
                let columns = self.live.columns(former).filter(|(id, column)| !paired.contains(column.name.as_str()) || !self.versions_naming(slice::from_ref(*id)).is_empty());
                columns.map(|(_, column)| column.name.as_str()).collect()
            }
        };
        columns.into_iter().map(|shown| (in_place.get(shown).copied().unwrap_or(shown), shown)).collect()
    }
}
