use core::{convert::identity, iter};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, EitherOrBoth, Itertools, chain};

use super::{Entry, Transition, refusal};
use crate::errors::PostgresError;
use crate::schema::catalog::{Column, ColumnValue, Detail, Id, Key};
use crate::schema::changes::reach;
use crate::schema::versions::{ColumnRename, Conversion, RenamedColumns};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Clone)]
pub(super) struct Name<'schema> {
    pub(super) columns: EitherOrBoth<&'schema Column>,
    users: Vec<&'schema str>,
}

impl<'schema> Name<'schema> {
    pub(super) fn column(&self) -> &'schema Column { self.columns.into_left() }
    pub(super) fn settled(&self) -> &'schema Column { self.columns.into_right() }
    pub(super) fn as_str(&self) -> &'schema str { self.column().name.as_str() }
    pub(super) fn is_declared(&self) -> bool { self.columns.has_right() }

    fn is_used(&self) -> bool { self.is_declared() || !self.users.is_empty() }
}

impl<'schema> ColumnRename<Name<'schema>> {
    pub(super) const fn ends(&self) -> [&Name<'schema>; 2] { [&self.former, &self.current] }
    pub(super) fn up(&self) -> Option<&str> { self.conversion.as_ref().map(|conversion| conversion.up.as_str()) }
    pub(super) fn down(&self) -> Option<&str> { self.conversion.as_ref().map(|conversion| conversion.down.as_str()) }
    pub(super) fn is_computed(&self) -> bool { self.current.column().is_computed() }

    pub(super) fn recorded(&self) -> ColumnRename {
        let [former, current] = self.ends().map(|name| name.as_str().to_owned());
        ColumnRename { former, current, conversion: self.conversion.clone(), is_filled: self.is_filled }
    }

    fn opposite(&self, name: &str) -> Option<&'schema str> {
        let [former, current] = self.ends().map(Name::as_str);
        [(former, current), (current, former)].into_iter().find_map(|(end, other)| (end == name).then_some(other))
    }
}

pub(super) struct Table<'schema> {
    pub(super) id: &'schema Id,
    pub(super) current: &'schema Id,
    pub(super) recorded: RenamedColumns,
    pub(super) links: Vec<ColumnRename<Name<'schema>>>,
    pub(super) in_place: BTreeMap<&'schema str, &'schema str>,
}

impl<'schema> Table<'schema> {
    pub(super) fn added(&self) -> impl Iterator<Item = &ColumnRename<Name<'schema>>> { self.links.iter().filter(|link| !link.current.columns.has_left() && !link.is_computed()) }
    pub(super) fn names(&self) -> impl Iterator<Item = &Name<'schema>> { self.links.iter().flat_map(ColumnRename::ends).unique_by(|name| name.as_str()) }

    pub(super) fn is_shared(&self, link: &ColumnRename<Name<'schema>>) -> bool {
        let [former, current] = link.ends();
        let on_both = |is: &dyn Fn(&Name<'schema>) -> bool| [(former, current), (current, former)].into_iter().all(|(name, other)| side(&self.links, name.as_str(), Some(other.as_str())).any(is));
        on_both(&Name::is_used) && (!on_both(&Name::is_declared) || link.ends().into_iter().any(|name| name.is_used() && !name.is_declared()))
    }

    pub(super) fn leaves(&self, name: &Name<'schema>) -> bool {
        let links = || self.links.iter().filter(|link| link.opposite(name.as_str()).is_some());
        let is_last = || !side(&self.links, name.as_str(), None).any(Name::is_used) && !links().any(|link| link.former.as_str() == name.as_str());
        !name.is_used() && !is_last() && !links().any(|link| self.is_shared(link))
    }

    pub(super) fn declared_names(&self) -> BTreeMap<&'schema str, &'schema str> {
        let undeclared = self.names().filter(|name| !name.is_declared() && !self.leaves(name));
        undeclared.filter_map(|name| Some((name.as_str(), side(&self.links, name.as_str(), None).find(|name| name.is_declared())?.as_str()))).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn depth<'name>(links: &'name [ColumnRename<Name<'name>>], name: &'name str) -> usize {
    iter::successors(Some(name), |name| links.iter().find(|link| link.current.as_str() == *name).map(|link| link.former.as_str())).count()
}

pub(super) fn joined<'name>(links: &'name [ColumnRename<Name<'name>>], name: &'name str, beyond: Option<&'name str>) -> BTreeSet<&'name str> {
    reach([name], |name| links.iter().filter_map(move |link| link.opposite(name)).filter(move |other| Some(*other) != beyond))
}

pub(super) fn side<'name, 'schema>(links: &'name [ColumnRename<Name<'schema>>], name: &'name str, beyond: Option<&'name str>) -> impl Iterator<Item = &'name Name<'schema>> {
    let names = joined(links, name, beyond);
    links.iter().flat_map(ColumnRename::ends).filter(move |name| names.contains(name.as_str()))
}

fn unless(entry: &Entry<'_>, reason: Option<String>) -> Result<(), PostgresError> { reason.map_or(Ok(()), |reason| Err(refusal(entry.path, reason))) }

impl Column {
    const fn is_identity(&self) -> bool { matches!(self.value, ColumnValue::IdentityAlways | ColumnValue::IdentityByDefault) }
}

impl<'schema> Transition<'schema> {
    pub(super) fn table(&self, id: &'schema Id, current: &'schema Id, led: &[(&'schema Id, &[Entry<'schema>])]) -> Result<Table<'schema>, PostgresError> {
        let recorded = self.records.renames.get(&id.path).cloned().unwrap_or_default();
        let links = recorded.columns.iter().filter_map(|rename| {
            let [former, current] = [self.name(id, current, &rename.former)?, self.name(id, current, &rename.current)?];
            let is_written = || self.records.versions.values().any(|version| self.ids(id, &rename.current).iter().any(|id| version.interface.names(id)));
            let is_filled = rename.is_filled && (recorded.body.is_some() || current.column().is_computed() || is_written());
            Some(ColumnRename { former, current, conversion: rename.conversion.clone(), is_filled })
        });
        let links = links.collect_vec();
        let opened = led.iter().filter_map(|&(column, entries)| self.opened(id, current, &links, self.declared.get(column)?.column()?, entries).transpose());
        let (opened, refused): (Vec<_>, Vec<_>) = opened.partition_result();
        PostgresError::all(refused)?;
        let (in_place, opened): (BTreeMap<_, _>, Vec<_>) = opened.into_iter().partition_map(identity);
        let standing = links.into_iter().filter(|link| !opened.iter().any(|other: &ColumnRename<Name<'_>>| other.current.as_str() == link.current.as_str())).collect_vec();
        let links = standing.into_iter().chain(opened).collect_vec();
        let stays = self.declared.get(current).is_some() || links.iter().flat_map(ColumnRename::ends).any(Name::is_used);
        let table = Table { id, current, recorded, links: links.into_iter().filter(|_| stays).collect(), in_place };
        PostgresError::all(table.links.iter().filter_map(|link| Some(refusal(&format!("{}.{}", current.path, link.former.as_str()), table.differing(link)?))))?;
        Ok(table)
    }

    fn ids(&self, table: &Id, name: &str) -> Vec<Id> {
        let views = self.undeclared_views().filter(|(.., view)| view.base.as_ref() == Some(table) && view.columns.iter().any(|column| column.base.as_deref() == Some(name)));
        views.map(|(id, ..)| id.clone()).chain([table.column(name)]).collect()
    }

    fn name(&self, table: &Id, current: &Id, name: &str) -> Option<Name<'schema>> {
        let (_, column) = self.live.held_column(table, name)?;
        let columns = self.declared.held_column(current, name).map_or(EitherOrBoth::Left(column), |(_, declared)| EitherOrBoth::Both(column, declared));
        Some(Name { columns, users: self.versions_naming(&self.ids(table, name)) })
    }

    fn opened(
        &self,
        id: &Id,
        table: &Id,
        links: &[ColumnRename<Name<'schema>>],
        declared: &'schema Column,
        entries: &[Entry<'schema>],
    ) -> Result<Option<Either<(&'schema str, &'schema str), ColumnRename<Name<'schema>>>>, PostgresError> {
        let target = declared.name.as_str();
        let candidates = entries.iter().filter_map(|entry| Some((entry, self.name(id, table, &entry.object.column()?.name)?)));
        let candidates = candidates.filter(|(_, former)| former.as_str() != target).collect_vec();
        let is_filled = |name: &Name<'_>| !links.iter().any(|link| link.current.as_str() == name.as_str() && !link.is_filled);
        let leading = candidates.iter().max_by_key(|(_, former)| (is_filled(former), former.is_used(), depth(links, former.as_str())));
        let Some((leading, former)) = leading else { return Ok(None) };
        let (held, names) = (self.name(id, table, target), joined(links, former.as_str(), None));

        let is_lost = declared.is_computed() && (leading.conversion.is_some() || !former.column().is_computed());
        let lost = is_lost.then(|| format!("leads to `{target}`, which PostgreSQL computes, so it takes neither the values of `{}` nor `up` and `down`", former.as_str()));
        let differing = candidates.iter().find(|(entry, name)| name.as_str() == former.as_str() && entry.conversion != leading.conversion);
        let differing = differing.map(|(other, _)| format!("leads to `{target}` with other expressions than `{}`, which names the same column in this database", other.path));
        let apart = chain!(candidates.iter().map(|(_, name)| name), &held).map(Name::as_str).find(|name| !names.contains(name));
        let apart = apart.map(|other| format!("leads to `{target}`, and the table holds `{other}` beside it, each with values of its own"));
        unless(leading, lost.or(differing).or(apart))?;
        let is_beside = table == id && !self.versions_naming(&[table.column(former.as_str())]).is_empty();
        if names.len() == 1 && leading.conversion.is_none() && !is_beside {
            return Ok(Some(Either::Left((former.as_str(), target))));
        }

        let added = Name { columns: EitherOrBoth::Right(declared), users: Vec::new() };
        let linked = candidates.iter().find_map(|(entry, former)| Some((entry, former, links.iter().find(|link| link.opposite(former.as_str()) == Some(target))?)));
        let (entry, former, current) = match (held, linked) {
            (None, _) => {
                unless(leading, (!is_filled(former)).then(|| format!("is not filled yet, so the column it was renamed from has to lead to `{target}`")))?;
                (leading, former, added)
            }
            (Some(_), None) => return Ok(None),
            (Some(held), Some((entry, former, link))) => {
                let is_forward = link.current.as_str() == target;
                let conversion = if is_forward { link.conversion.clone() } else { link.conversion.clone().map(|Conversion { up, down }| Conversion { up: down, down: up }) };
                let keeps_type = declared.is_computed() || held.column().data_type == declared.data_type;
                if keeps_type && conversion == entry.conversion {
                    return Ok(None);
                }
                let writing = side(links, target, Some(former.as_str())).flat_map(|name| name.users.iter().copied()).unique().collect_vec();
                let end = || if writing.is_empty() { "that rename is finished".to_owned() } else { format!("{} no longer write `{target}`", writing.iter().format(", ")) };
                unless(entry, (!is_forward || !writing.is_empty()).then(|| format!("is open with other expressions or another type, and has to wait until {}", end())))?;
                (entry, former, if keeps_type { held } else { added })
            }
        };

        let column = former.column();
        let has_heirs = matches!(self.live.get(id).map(|object| &object.detail), Some(Detail::Table { has_children: true }));
        let obstacles = [
            (column.is_computed(), "PostgreSQL computes it, so no write can give it a value"),
            (column.is_identity() || declared.is_identity(), "an identity cannot stand in two columns"),
            (column.keys.contains(&Key::Primary), "a table has one primary key"),
            (column.keys.contains(&Key::Partition), "a table has one partition key"),
            (column.keys.contains(&Key::Referenced), "foreign keys refer to it"),
            (has_heirs, "a trigger does not reach the tables that inherit from this one"),
        ];
        let waiting = obstacles.into_iter().find_map(|(stands, reason)| stands.then_some(reason)).map(|reason| match former.users.as_slice() {
            [] => format!("cannot fill a column beside this one, as {reason}"),
            versions => format!("has to wait until {} no longer use the column, as {reason}", versions.iter().format(", ")),
        });
        let retyped = || format!("changes the type from {} to {}, which takes `up` and `down`", column.data_type, declared.data_type);
        let refused = waiting.or_else(|| (entry.conversion.is_none() && column.data_type != declared.data_type).then(retyped));
        unless(entry, refused.filter(|_| !declared.is_computed()))?;
        Ok(Some(Either::Right(ColumnRename { former: former.clone(), current, conversion: entry.conversion.clone(), is_filled: declared.is_computed() })))
    }
}
