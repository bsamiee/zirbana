use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;

use super::Objects;
use crate::hazards::split_path;
use crate::schema::catalog::{Detail, Id, Kind, Object, Origin, Sequence};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(in crate::schema) struct Rename {
    former: Id,
    id: Id,
    pub(in crate::schema) statement: String,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Object {
    fn part(&self, kind: Kind) -> Option<(Kind, Id, String, bool)> {
        let (holder, definition) = match &self.detail {
            Detail::Sequence(Sequence { owner, .. }) if kind == Kind::Sequence => (owner, String::new()),
            _ => (&self.parent, self.definition.clone()),
        };
        Some((kind, holder.clone()?, definition, self.is_unfinished))
    }
}

pub(in crate::schema) fn renames(live: &Objects, declared: &Objects, is_part: impl Fn(&Object) -> bool) -> Vec<Rename> {
    let is_changed = |id: &Id, object: &Object| live.get(id).is_none_or(|held| held.definition != object.definition);
    let places = declared.iter().filter_map(|(id, object)| Some((&object.beside.as_ref()?.place, (id, object)))).collect::<BTreeMap<_, _>>();
    let leaving = live.iter().filter(|(id, held)| is_part(held) && !places.contains_key(id) && declared.get(*id).is_none_or(|object| object.definition != held.definition));
    let leaving = leaving.filter_map(|(id, held)| Some((held.part(id.kind)?, (id, &held.rename.as_ref()?.statement)))).into_group_map();
    let adopted = places.iter().filter(|(place, (id, object))| place.kind == Kind::Index && !live.contains_key(**place) && is_changed(id, object)).filter_map(|(&place, (_, object))| {
        let [_, name, _] = split_path(&place.path)?;
        Some(((Kind::Index, object.parent.clone()?, object.beside.as_ref()?.definition.clone(), false), (place, name)))
    });
    let own = declared.iter().filter(|(id, object)| is_part(object) && !live.contains_key(*id));
    let own = own.filter_map(|(id, object)| Some((object.part(id.kind)?, (id, object.rename.as_ref()?.name.as_str()))));
    let pairs = adopted.chain(own).into_group_map().into_iter().filter_map(|(part, arriving)| Some(iter::zip(leaving.get(&part)?.clone(), arriving))).flatten();
    let renames = pairs.map(|((former, statement), (id, name))| Rename { former: former.clone(), id: id.clone(), statement: format!("{statement}{name}") });
    renames.sorted_unstable_by(|one, other| one.id.cmp(&other.id)).collect()
}

pub(super) fn with_declared_names<'schema>(live: &'schema Objects, declared: &Objects) -> Cow<'schema, Objects> {
    iter::successors(Some(Cow::Borrowed(live)), |live| renamed_parts(live, declared).map(Cow::Owned)).last().unwrap_or(Cow::Borrowed(live))
}

fn renamed_parts(live: &Objects, declared: &Objects) -> Option<Objects> {
    let renames = renames(live, declared, |object| object.origin == Origin::Declared).into_iter().map(|rename| (rename.former.clone(), rename)).collect::<BTreeMap<_, _>>();
    (!renames.is_empty()).then_some(())?;
    let named = |id: &Id| {
        let carried = || {
            let parent = live.get(id)?.parent.as_ref()?;
            Some(Id { kind: id.kind, path: id.path.replacen(&parent.path, &renames.get(parent)?.id.path, 1) })
        };
        renames.get(id).map(|rename| rename.id.clone()).or_else(carried).unwrap_or_else(|| id.clone())
    };
    let objects = live.iter().map(|(id, held)| {
        let renaming = renames.get(id).map(|rename| rename.statement.clone()).or_else(|| held.renaming.clone());
        (named(id), Object { parent: held.parent.as_ref().map(named), needs: held.needs.iter().map(named).collect(), renaming, ..held.clone() })
    });
    Some(objects.collect())
}
