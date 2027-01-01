use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;

use crate::hazards::split_path;
use crate::schema::catalog::{Detail, Id, Kind, Object, Origin, Sequence};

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

pub(crate) fn renames(live: &BTreeMap<Id, Object>, declared: &BTreeMap<Id, Object>, is_part: impl Fn(&Object) -> bool) -> BTreeMap<Id, (Id, String)> {
    let is_changed = |id: &Id, object: &Object| live.get(id).is_none_or(|held| held.definition != object.definition);
    let places = declared.iter().filter_map(|(id, object)| Some((&object.beside.as_ref()?.place, (id, object)))).collect::<BTreeMap<_, _>>();
    let leaving = live.iter().filter(|(id, held)| is_part(held) && !places.contains_key(id) && declared.get(*id).is_none_or(|object| object.definition != held.definition));
    let leaving = leaving.filter_map(|(id, held)| Some((held.part(id.kind)?, (id, held.rename.as_ref()?)))).into_group_map();
    let adopted = places.iter().filter(|(place, (id, object))| place.kind == Kind::Index && !live.contains_key(**place) && is_changed(id, object)).filter_map(|(&place, (_, object))| {
        let [_, name, _] = split_path(&place.path)?;
        Some(((Kind::Index, object.parent.clone()?, object.beside.as_ref()?.definition.clone(), false), (place, name)))
    });
    let own = declared.iter().filter(|(id, object)| is_part(object) && !live.contains_key(*id));
    let own = own.filter_map(|(id, object)| {
        let [_, name, _] = split_path(&id.path).filter(|_| object.rename.is_some())?;
        Some((object.part(id.kind)?, (id, name)))
    });
    let pairs = adopted.chain(own).into_group_map().into_iter().filter_map(|(part, arriving)| Some(iter::zip(leaving.get(&part)?.clone(), arriving))).flatten();
    pairs.map(|((former, statement), (id, name))| (former.clone(), (id.clone(), format!("{statement}{name}")))).collect()
}

pub(super) fn with_declared_names<'schema>(live: &'schema BTreeMap<Id, Object>, declared: &BTreeMap<Id, Object>) -> Cow<'schema, BTreeMap<Id, Object>> {
    iter::successors(Some(Cow::Borrowed(live)), |live| renamed_parts(live, declared).map(Cow::Owned)).last().unwrap_or(Cow::Borrowed(live))
}

fn renamed_parts(live: &BTreeMap<Id, Object>, declared: &BTreeMap<Id, Object>) -> Option<BTreeMap<Id, Object>> {
    let renames = renames(live, declared, |object| object.origin == Origin::Declared);
    (!renames.is_empty()).then_some(())?;
    let named = |id: &Id| {
        let carried = || {
            let parent = live.get(id)?.parent.as_ref()?;
            Some(Id { kind: id.kind, path: id.path.replacen(&parent.path, &renames.get(parent)?.0.path, 1) })
        };
        renames.get(id).map(|(current, _)| current.clone()).or_else(carried).unwrap_or_else(|| id.clone())
    };
    let objects = live.iter().map(|(id, held)| {
        let renaming = renames.get(id).map(|(_, statement)| statement.clone()).or_else(|| held.renaming.clone());
        (named(id), Object { parent: held.parent.as_ref().map(named), needs: held.needs.iter().map(named).collect(), renaming, ..held.clone() })
    });
    Some(objects.collect())
}
