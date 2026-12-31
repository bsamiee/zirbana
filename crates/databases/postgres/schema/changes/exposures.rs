use std::collections::{BTreeMap, BTreeSet, HashMap};

use itertools::chain;

use super::comparison::Comparison;
use super::{dependents, reach};
use crate::hazards::{Hazard, HazardKind};
use crate::schema::catalog::{Detail, Id, Kind, Object, Rights, Routine};

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'schema> Comparison<'schema> {
    pub(super) fn exposures(&self) -> Vec<Hazard> {
        let (live, desired) = (self.live.objects.iter().collect::<BTreeMap<_, _>>(), self.desired);
        let readers = dependents(desired.iter().map(|(&id, &object)| (id, object)));
        let holder = |id: &'schema Id, object: &'schema Object| object.parent.as_ref().unwrap_or(id);
        let shown = live.iter().flat_map(|(&id, &held)| held.opens.iter().map(move |rows| (holder(id, held), rows))).collect::<BTreeSet<_>>();
        let hidden = desired.iter().flat_map(|(&id, &object)| object.hides.iter().map(move |rows| (holder(id, object), rows))).collect::<BTreeSet<_>>();
        let is_guarded = |object: &Object| object.parent.as_ref().is_none_or(|table| live.contains_key(&Id { kind: Kind::RowSecurity, path: table.path.clone() }));
        let is_answering = |id: &&'schema Id| matches!(id.kind, Kind::Routine | Kind::Aggregate | Kind::View | Kind::MaterializedView);
        let asked = reach(self.changes.keys().copied().filter(is_answering), |id| readers.get(id).into_iter().flatten().copied());

        let revealed = live
            .iter()
            .map(|(&id, &held)| (id, held))
            .filter(|&(id, held)| is_guarded(held) && desired.contains_key(holder(id, held)) && held.hides.iter().any(|rows| !hidden.contains(&(holder(id, held), rows))));
        let opened = desired.iter().map(|(&id, &object)| (id, object)).filter(|&(id, object)| {
            let is_recalled = || id.kind == Kind::Policy && live.contains_key(id) && !(object.opens.is_empty() && object.hides.is_empty()) && asked.contains(id);
            is_guarded(object) && (object.opens.iter().any(|rows| !shown.contains(&(holder(id, object), rows))) || is_recalled())
        });
        let before = showing(&live, &self.live.dependents);
        let bypassed = showing(desired, &readers).into_iter().filter(|id| !before.contains(id) || self.changes.contains_key(id));
        chain!(chain!(revealed, opened).map(|(id, _)| id), bypassed).map(|id| Hazard { kind: HazardKind::ExposeRows, path: id.path.clone() }).collect()
    }
}

fn showing<'schema>(objects: &BTreeMap<&'schema Id, &'schema Object>, dependents: &HashMap<&'schema Id, Vec<&'schema Id>>) -> BTreeSet<&'schema Id> {
    let protected = objects.iter().filter(|(id, _)| id.kind == Kind::RowSecurity).filter_map(|(_, object)| object.parent.as_ref()).collect::<Vec<_>>();
    let is_read_by_owner = |id: &Id| objects.get(id).is_some_and(|object| object.rights != Some(Rights::Caller) && !matches!(object.detail, Detail::Routine(_)));
    let readers = reach(protected.iter().copied(), |id| dependents.get(id).filter(|_| is_read_by_owner(id)).into_iter().flatten().copied());
    let is_opaque = |object: &Object| !protected.is_empty() && matches!(object.detail, Detail::Routine(Routine { is_opaque: true, .. }));
    objects.iter().filter(|(id, object)| object.rights == Some(Rights::Owner) && (is_opaque(object) || readers.contains(*id))).map(|(&id, _)| id).collect()
}
