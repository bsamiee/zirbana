use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;

use super::Objects;
use crate::schema::catalog::{Constraint, Detail, Id, Kind, Object, Origin};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(in crate::schema) struct Rename {
    pub(super) former: Id,
    pub(super) id: Id,
    pub(in crate::schema) statement: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn with_declared_names<'schema>(live: &'schema Objects, declared: &'schema Objects) -> (Cow<'schema, Objects>, Vec<Rename>) {
    let named = iter::successors(renamed_parts(live, declared), |(live, _)| renamed_parts(live, declared));
    let (objects, renames): (Vec<_>, Vec<_>) = named.unzip();
    (objects.into_iter().next_back().map_or(Cow::Borrowed(live), Cow::Owned), renames.concat())
}

pub(in crate::schema) fn renames(live: &Objects, declared: &Objects, is_part: impl Fn(&Object) -> bool) -> Vec<Rename> {
    let parts = |objects: &'_ Objects, is_free: &dyn Fn(&Id, &Object) -> bool| {
        let parts = objects.iter().filter(|(id, object)| is_part(object) && object.rename.is_some() && is_free(id, object));
        parts.filter_map(|(id, object)| Some((object.part(id.kind).map(|(kind, holder, definition)| (kind, holder.clone(), definition.to_owned()))?, id.clone()))).into_group_map()
    };
    let leaving = parts(live, &|id, held| (!held.is_unfinished || id.kind == Kind::Constraint) && declared.get(id).is_none_or(|object| object.definition != held.definition));
    let arriving = parts(declared, &|id, _| !live.contains_key(id));
    let pairs = arriving.into_iter().filter_map(|(part, ids)| Some(iter::zip(leaving.get(&part)?.clone(), ids))).flatten();
    let renames = pairs.filter_map(|(former, id)| {
        let statement = format!("{}{}", live[&former].rename.as_ref()?.statement, declared[&id].rename.as_ref()?.name);
        Some(Rename { former, id, statement })
    });
    renames.sorted_unstable_by(|one, other| one.id.cmp(&other.id)).collect()
}

fn renamed_parts(live: &Objects, declared: &Objects) -> Option<(Objects, Vec<Rename>)> {
    let renames = renames(live, declared, |object| object.origin == Origin::Declared);
    (!renames.is_empty()).then_some(())?;
    let index = |object: &Object| if let Detail::Constraint(Constraint { key: Some(key), .. }) = &object.detail { Some(key.index.id(&key.index.name)) } else { None };
    let named = renames.iter().flat_map(|Rename { former, id, .. }| iter::once((former.clone(), id.clone())).chain(index(&live[former]).zip(index(&declared[id]))));
    let stems = named.flat_map(|(former, id)| [(former.to_string(), id.to_string()), (former.path, id.path)]);
    let (stems, ids) = (stems.collect::<Vec<_>>(), renames.iter().map(|rename| (&rename.former, &rename.id)).collect::<BTreeMap<_, _>>());
    let named = |id: &Id| match (ids.get(id), id.kind) {
        (Some(id), _) => (*id).clone(),
        (None, Kind::Comment | Kind::SecurityLabel | Kind::Property | Kind::SequenceOwner) => {
            let path = stems.iter().find_map(|(former, name)| id.path.strip_prefix(former.as_str()).filter(|rest| rest.is_empty() || rest.starts_with(' ')).map(|rest| format!("{name}{rest}")));
            path.map_or_else(|| id.clone(), |path| Id { kind: id.kind, path })
        }
        (None, _) => id.clone(),
    };
    let objects = live.iter().map(|(id, held)| {
        let (parent, needs) = (held.parent.as_ref().map(named), held.needs.iter().map(named).collect());
        let object = match ids.get(id) {
            Some(id) => Object {
                parent,
                needs,
                origin: held.origin.clone(),
                is_unfinished: held.is_unfinished,
                definition: held.definition.clone(),
                alter: held.alter.clone(),
                detail: held.detail.clone(),
                ..declared[*id].clone()
            },
            None => Object { parent, needs, ..held.clone() },
        };
        (named(id), object)
    });
    let objects = objects.collect();
    Some((objects, renames))
}
