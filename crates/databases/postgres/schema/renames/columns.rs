use core::{iter, slice};

use itertools::{Itertools, chain};

use super::pairs::{Arrival, Conversion, Leaving, Opening, Pair, Source};
use super::{FormerView, Limitation, Located, Lookup, Transition, column_id};
use crate::hazards::{Renamed, split_path};
use crate::schema::catalog::{Column, ColumnValue, Detail, Id, Key, Kind, Object};
use crate::schema::versions::{ColumnRename, State};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
pub(super) struct ColumnEntry<'schema> {
    pub(super) entry: &'schema str,
    pub(super) table: &'schema Id,
    object: &'schema Object,
    path: &'schema str,
    name: &'schema str,
    target: (&'schema Id, &'schema Column),
    conversion: Option<Conversion<'schema>>,
}

pub(super) struct Held<'schema> {
    pub(super) source: Source<'schema>,
    pub(super) names: Vec<Id>,
    pub(super) users: Vec<&'schema str>,
    pub(super) is_named: bool,
}

impl<'schema> Held<'schema> {
    pub(super) const fn name(&self) -> &'schema str { self.source.column.name.as_str() }

    pub(super) const fn is_used(&self) -> bool { self.source.declared.is_some() || !self.users.is_empty() }

    fn holders(&self) -> String { chain!(self.source.declared.map(|_| "the folder"), self.users.iter().copied()).join(", ") }
}

pub(super) enum Renaming<'schema> {
    InPlace { former: &'schema str, current: &'schema str },
    Opened(Pair<'schema>),
    Computed { former: &'schema str, is_used: bool },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Column {
    const fn is_computed(&self) -> bool { matches!(self.value, Some(ColumnValue::Stored { .. } | ColumnValue::Virtual)) }

    const fn is_identity(&self) -> bool { matches!(self.value, Some(ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault)) }
}

impl Renamed {
    pub(super) fn conversion(&self) -> Option<Conversion<'_>> { if let Self::Converted { up, down, .. } = self { Some(Conversion { up, down }) } else { None } }
}

impl ColumnRename {
    pub(super) fn conversion(&self) -> Option<Conversion<'_>> { self.up.as_deref().zip(self.down.as_deref()).map(|(up, down)| Conversion { up, down }) }

    fn conversion_from(&self, name: &str) -> Option<Conversion<'_>> { if self.former == name { self.conversion() } else { self.conversion().map(Conversion::inverted) } }

    fn joins(&self, one: &str, other: &str) -> bool { [(one, other), (other, one)].contains(&(&*self.former, &*self.current)) }
}

impl<'schema> Transition<'schema> {
    pub(super) fn held(&self, table: &'schema Id, path: &str, name: &str) -> Option<Held<'schema>> {
        let (id, column) = self.live.held_column(&table.path, name)?;
        let views = self.undeclared_views().filter(|(.., view)| view.base.as_ref() == Some(table));
        let shown = views.flat_map(|(id, _, view)| view.columns.iter().filter(|column| column.base.as_deref() == Some(name)).map(|column| column_id(&id.path, &column.name)));
        let names = iter::once(id.clone()).chain(shown).collect_vec();
        let declared = self.declared.held_column(path, name).map(|(_, column)| column);
        let users = self.versions_naming(&names);
        Some(Held { source: Source { column, declared }, names, users, is_named: !self.versions_naming(slice::from_ref(id)).is_empty() })
    }

    pub(super) fn column(&self, entry: &'schema str, renamed: &'schema Renamed) -> Located<'schema, ColumnEntry<'schema>> {
        let [table, name, _] = split_path(entry).unwrap_or_default();
        let path = self.renames.target(table).unwrap_or_else(|| table.to_owned());
        let target = renamed.path(entry).unwrap_or_default();
        let [_, current, _] = split_path(&target).unwrap_or_default();
        let declared = self.declared.held(Kind::Table, &path).zip(self.declared.held_column(&path, current));
        let ((Id { path, .. }, _), target) = declared.ok_or_else(|| format!("leads to `{path}.{current}`, which the folder does not declare"))?;
        if self.declared.held_column(path, name).is_some() {
            return Err("names a column that the folder still declares".to_owned());
        }
        let conversion = renamed.conversion();
        let direct = [path.as_str(), table].into_iter().find_map(|path| self.live.held(Kind::Table, path)).map(|(table, object)| (table, object, name));
        let shown = || {
            let mut views = self.former_views().filter(|view| view.id.path == table);
            views.find_map(|FormerView { view, base, .. }| {
                let held = view.columns.iter().find(|column| column.name == name)?.base.as_deref()?;
                (conversion.is_none() || held == name).then_some((base, self.live.get(base)?, held))
            })
        };
        let lookup = match direct.or_else(shown) {
            _ if self.live.is_empty() => Lookup::Settled,
            Some((table, object, name)) if self.live.held_column(&table.path, name).is_some() => Lookup::Held(ColumnEntry { entry, table, object, path, name, target, conversion }),
            Some((table, ..)) if self.live.held_column(&table.path, current).is_some() => Lookup::Settled,
            _ => Lookup::Absent(Limitation::Absent { former: entry.to_owned(), current: format!("{path}.{current}") }),
        };
        Ok((target.0, lookup))
    }

    fn leads(&self, entry: &ColumnEntry<'schema>, former: &Held<'schema>, entries: &[ColumnEntry<'schema>]) -> Result<bool, String> {
        let ColumnEntry { table, path, name, target: (id, Column { name: current, .. }), conversion, .. } = *entry;
        let records = self.records.columns(table);
        let (same, rivals): (Vec<_>, Vec<_>) = entries.iter().copied().filter(|other| other.table == table && other.target.0 == id).partition(|other| other.name == name);
        if same.first().is_some_and(|first| first.entry != entry.entry) {
            return Ok(false);
        }
        let other = same.iter().find(|other| other.conversion != conversion);
        other.map_or(Ok(()), |other| Err(format!("leads to `{current}` with other expressions than `{}`, which names the same column in this database", other.entry)))?;

        let is_rival = |held: &Held<'schema>| rivals.iter().any(|other| other.name == held.name());
        let older = records.iter().filter(|rename| rename.current == name && rename.former != *current).find_map(|rename| {
            let is_unfinished = rename.state == State::Filling;
            self.held(table, path, &rename.former).filter(|older| older.is_used() || is_unfinished)
        });
        let newer = records.iter().filter(|rename| rename.former == name && rename.current != *current).find_map(|rename| {
            let is_finished = rename.state == State::Synchronized && !former.is_used();
            self.held(table, path, &rename.current).filter(|newer| newer.is_used() || is_finished && is_rival(newer))
        });
        match (older, newer) {
            (Some(older), _) if is_rival(&older) && !former.is_used() => return Ok(false),
            (_, Some(newer)) if is_rival(&newer) => return Ok(false),
            (Some(older), _) if older.is_used() => return Err(format!("has to wait until {} no longer use `{}`, as this column is its new name", older.holders(), older.name())),
            (Some(older), _) => return Err(format!("still lacks values of `{}`, which is what has to lead to `{current}`", older.name())),
            (None, Some(newer)) => return Err(format!("has to wait until {} no longer use `{}`, which is a new name of this column too", newer.holders(), newer.name())),
            (None, None) => (),
        }

        let is_apart = |other: &&ColumnEntry<'schema>| !former.source.column.is_computed() && !records.iter().any(|rename| rename.joins(name, other.name));
        match rivals.iter().find(is_apart) {
            Some(other) if name < other.name => Err(format!("leads to `{current}`, as `{}` does, and the table holds both, each with values of its own", other.name)),
            Some(_) => Ok(false),
            None => Ok(true),
        }
    }

    pub(super) fn renaming(&self, entry: &ColumnEntry<'schema>, entries: &[ColumnEntry<'schema>]) -> Result<Option<Renaming<'schema>>, String> {
        let ColumnEntry { table, object, path, name, target: (id, declared), conversion, .. } = *entry;
        let (current_name, records) = (declared.name.as_str(), self.records.columns(table));
        let [Some(former), current] = [name, current_name].map(|name| self.held(table, path, name)) else { return Ok(None) };
        if !self.leads(entry, &former, entries)? {
            return Ok(None);
        }
        let is_shared = entries.iter().any(|other| other.table == table && other.target.0 == id && other.name != name);
        let is_beside = former.is_named && (conversion.is_some() || table.path == path);
        let waiting = |reason: &str| match former.users.as_slice() {
            [] => format!("cannot fill a column beside this one, as {reason}"),
            versions => format!("has to wait until {} no longer use the column, as {reason}", versions.iter().format(", ")),
        };
        match (former.source.column.is_computed(), declared.is_computed()) {
            (_, true) if conversion.is_some() => return Err("has `up` and `down`, and PostgreSQL computes the new column".to_owned()),
            (false, true) => return Err(format!("leads to `{current_name}`, which PostgreSQL computes, so the values of `{name}` would be lost")),
            (true, true) if is_beside || is_shared || current.is_some() => return Ok(Some(Renaming::Computed { former: name, is_used: !former.users.is_empty() })),
            (true, false) if is_beside || conversion.is_some() => return Err(waiting("PostgreSQL computes it, so no write can give it a value")),
            (true, _) | (false, false) => (),
        }

        let arrival = match &current {
            None => Arrival::Added,
            Some(current) if current.source.column.data_type == declared.data_type => Arrival::Refilled,
            Some(_) => Arrival::Retyped,
        };
        match (records.iter().find(|rename| rename.joins(name, current_name)), &current) {
            (Some(rename), Some(_)) if arrival == Arrival::Refilled && rename.conversion_from(name) == conversion => return Ok(None),
            (Some(rename), Some(_)) if rename.former != name =>
                return Err(format!("leads back to `{current_name}` with other expressions or another type, and has to wait until that rename is finished")),
            (Some(_), Some(current)) if !current.users.is_empty() => {
                return Err(format!("is open with other expressions or another type, and {} already write `{current_name}`", current.users.iter().format(", ")));
            }
            (None, Some(_)) => return Err(format!("leads to `{current_name}`, and the table holds both, each with values of its own")),
            (Some(_), Some(_)) | (_, None) => (),
        }
        let is_recorded = records.iter().any(|rename| rename.former == name || rename.current == name);
        if conversion.is_none() && !is_recorded && !is_beside {
            return Ok(Some(Renaming::InPlace { former: name, current: current_name }));
        }
        let keys = &former.source.column.keys;
        let refusals = [
            (former.source.column.is_identity() || declared.is_identity()).then(|| waiting("an identity cannot stand in two columns")),
            keys.contains(&Key::Primary).then(|| waiting("a table has one primary key")),
            keys.contains(&Key::Partition).then(|| waiting("a table has one partition key")),
            keys.contains(&Key::Referenced).then(|| waiting("foreign keys refer to it")),
            matches!(object.detail, Detail::Table(table) if table.has_children && !table.is_partitioned).then(|| waiting("a trigger does not reach the tables that inherit from this one")),
            (conversion.is_none() && former.source.column.data_type != declared.data_type)
                .then(|| format!("changes the type from {} to {}, which takes `up` and `down`", former.source.column.data_type, declared.data_type)),
        ];
        refusals.into_iter().flatten().next().map_or(Ok(()), Err)?;
        let leaving = if former.users.is_empty() { Leaving::Former } else { Leaving::Nothing };
        let pair = Pair::new([former.source, Source { column: declared, declared: Some(declared) }], conversion, State::Filling, leaving);
        Ok(Some(Renaming::Opened(Pair { opening: Some(Opening { id, column: declared, arrival }), ..pair })))
    }
}
